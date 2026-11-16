//! Normalized driver events exercise the record and synthetic-close callsites.
use super::super::*;
use super::*;
use crate::daemon::test_support::{FakeDriver, daemon, record, scratch_daemon};
use crate::registry::RequestState;
use demi_protocol::acp::{
    SessionUpdate, ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
};
use demi_protocol::ids::RequestId;
use demi_protocol::interaction::InteractionRequest;
use serde_json::json;
use tokio::sync::broadcast;

fn actor(d: Arc<Daemon>, events: Vec<AgentEvent>) -> Actor {
    let id = AgentId("worker".into());
    let mut rec = record(id.clone());
    rec.lifecycle = Lifecycle::Running;
    rec.run_status = RunStatus::Thinking;
    d.reg.insert_agent(&rec).unwrap();
    d.reg.insert_launch(&id, 1).unwrap();
    let mut actor = Actor::new(d, id, Arc::default());
    actor.launch = 1;
    actor.codec = Some(Box::new(FakeDriver {
        events,
        ..FakeDriver::default()
    }));
    actor.status = RunStatus::Thinking;
    actor.notification_restored.store(true, Ordering::Relaxed);
    *actor.ring.lock().unwrap() = Ring::starting_after(Some(RING_START));
    actor
}

const RING_START: Cursor = Cursor {
    launch: 0,
    seq: 0,
    idx: 0,
};

/// What the actor published to its ring for subscribers.
fn published_events(a: &Actor) -> Vec<EventEnvelope> {
    a.ring.lock().unwrap().after(RING_START).unwrap_or_default()
}

#[test]
fn readiness_policies_differ_on_driver_input_and_pending_prompts() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(daemon(temp.path()), vec![]);
    // A busy driver blocks only a new turn, not post-record actions.
    for (busy, expected) in [(false, (true, true)), (true, (false, true))] {
        a.status = RunStatus::Idle;
        a.codec = Some(Box::new(FakeDriver {
            busy,
            ..FakeDriver::default()
        }) as Box<dyn Driver>);
        assert_eq!(a.ready_for_new_turn(), expected.0, "busy={busy}");
        assert_eq!(a.ready_for_post_record_actions(), expected.1, "busy={busy}");
    }
}

#[tokio::test]
async fn post_record_diffstat_and_park_keep_their_distinct_readiness_policy() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(daemon(temp.path()), vec![]);
    a.status = RunStatus::Idle;
    a.awaiting_input = true;
    a.receipts.controls.insert(
        "prompt".into(),
        PendingControl::Prompt {
            reply: None,
            disposition: Disposition::Sent,
        },
    );
    a.want_diffstat = true;
    a.stopping = Some(Stopping {
        mode: StopMode::Park,
        replies: vec![],
        deadline: Instant::now(),
        escalated: false,
        terminal_lifecycle: None,
    });

    // Missing drivers and open dialogs block both post-record side actions.
    for driver in [None, Some((false, true))] {
        a.codec = driver.map(|(busy, open_requests)| {
            Box::new(FakeDriver {
                busy,
                open_requests,
                ..FakeDriver::default()
            }) as Box<dyn Driver>
        });
        a.after_record().await;
        assert!(a.want_diffstat);
        assert!(!a.stopping.as_ref().unwrap().escalated);
    }

    // An accepted record can finish the old turn while a new prompt/input
    // and driver activity still prevent the new-turn workspace preparation.
    a.codec = Some(Box::new(FakeDriver {
        busy: true,
        open_requests: false,
        ..FakeDriver::default()
    }));
    assert!(!a.ready_for_new_turn());
    let before = Instant::now();
    a.after_record().await;
    assert!(!a.want_diffstat);
    let stopping = a.stopping.as_ref().unwrap();
    assert!(stopping.escalated);
    assert!(stopping.deadline >= before + PARK_GRACE);
    assert!(stopping.deadline <= Instant::now() + PARK_GRACE);
    assert!(a.awaiting_input);
    assert!(a.receipts.controls.contains_key("prompt"));
}

fn status(status: RunStatus) -> AgentEvent {
    AgentEvent::Status {
        status,
        detail: None,
    }
}

fn tool() -> AgentEvent {
    AgentEvent::Update(SessionUpdate::ToolCall(ToolCall::new("tool", "command")))
}

fn record_events() -> Vec<AgentEvent> {
    // Settle, then start the next queued turn in the same record. The final
    // busy status keeps the requested diffstat pending for inspection.
    vec![tool(), status(RunStatus::Idle), status(RunStatus::Thinking)]
}

async fn read_record(actor: &mut Actor) {
    actor
        .on_record(Record {
            seq: 8,
            dir: Dir::Out,
            at: Timestamp(1234),
            body: vec![],
        })
        .await;
}

fn notifications(rx: &mut broadcast::Receiver<Notification>) -> Vec<Notification> {
    let mut out = vec![];
    loop {
        match rx.try_recv() {
            Ok(n) => out.push(n),
            Err(broadcast::error::TryRecvError::Empty) => return out,
            Err(e) => panic!("unexpected broadcast error: {e}"),
        }
    }
}

#[tokio::test]
async fn live_record_publishes_in_order_checkpoints_and_requests_settlement_work() {
    let (_temp, d) = scratch_daemon();
    let events = record_events();
    let mut a = actor(d.clone(), events.clone());
    let mut rx = d.bus.subscribe();
    read_record(&mut a).await;

    let notes = notifications(&mut rx);
    assert!(matches!(
        notes.as_slice(),
        [
            Notification::Event(_),
            Notification::Event(_),
            Notification::Row(_),
            Notification::Event(_),
            Notification::Row(_),
        ]
    ));
    let published: Vec<_> = notes
        .into_iter()
        .filter_map(|n| match n {
            Notification::Event(e) => Some(e),
            _ => None,
        })
        .collect();
    for (idx, (env, expected)) in published.iter().zip(events).enumerate() {
        assert_eq!(env.event, expected);
        assert_eq!(env.agent_id, a.id);
        assert_eq!(
            env.cursor,
            Cursor {
                launch: 1,
                seq: 8,
                idx: idx as u32
            }
        );
        assert_eq!(env.at, Timestamp(1234));
    }
    assert_eq!(published_events(&a), published);
    assert_eq!(a.cursor, published.last().map(|e| e.cursor));
    assert_eq!(a.last_seq, 8);
    assert_eq!(a.last_at, Some(Timestamp(1234)));
    assert_eq!(d.reg.latest_launch(&a.id).unwrap().unwrap().last_seq, 8);
    assert!(a.stats_at.is_some(), "live settlement requested stats");
    assert!(
        a.want_diffstat,
        "diffstat waits for the next settled record"
    );
    assert_eq!(a.transcript.entries().len(), 1);
}

#[tokio::test]
async fn replay_record_rebuilds_state_and_rows_without_republishing_or_checkpointing() {
    let (_temp, d) = scratch_daemon();
    let mut a = actor(d.clone(), record_events());
    a.replay_until = 8; // The boundary record is still replay, not live.
    // A replay must not write its record sequence into the registry.
    d.reg.set_last_seq(&a.id, 1, 6).unwrap();
    let mut rx = d.bus.subscribe();
    read_record(&mut a).await;

    let notes = notifications(&mut rx);
    assert!(
        matches!(notes.as_slice(), [Notification::Row(idle), Notification::Row(thinking)]
        if idle.status == RunStatus::Idle && thinking.status == RunStatus::Thinking)
    );
    assert!(published_events(&a).is_empty());
    assert_eq!(
        a.cursor,
        Some(Cursor {
            launch: 1,
            seq: 8,
            idx: 2
        })
    );
    assert_eq!(a.last_seq, 8);
    assert_eq!(a.last_at, Some(Timestamp(1234)));
    assert_eq!(
        d.reg.agent(&a.id).unwrap().unwrap().run_status,
        RunStatus::Thinking
    );
    assert_eq!(a.transcript.entries().len(), 1);
    assert_eq!(d.reg.latest_launch(&a.id).unwrap().unwrap().last_seq, 6);
    assert!(a.stats_at.is_none());
    assert!(!a.want_stats);
    assert!(!a.want_diffstat);
}

#[test]
fn synthetic_closes_publish_after_the_last_record_and_update_requests_and_transcript() {
    let (_temp, d) = scratch_daemon();
    let close = AgentEvent::Update(SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
        "tool",
        ToolCallUpdateFields::new().status(ToolCallStatus::Failed),
    )));
    let expired = AgentEvent::InteractionClose {
        request_id: RequestId("request".into()),
        outcome: demi_protocol::interaction::CloseOutcome::Expired,
    };
    let mut a = actor(d.clone(), vec![close.clone(), expired.clone()]);
    let AgentEvent::Update(open) = tool() else {
        unreachable!()
    };
    a.transcript.apply(Timestamp(1000), &open);
    let request: InteractionRequest = serde_json::from_value(json!({
        "id":"request", "agentId":a.id, "createdAt":1000, "nativeId":"ui",
        "body":{"kind":"elicitation", "request":{
            "mode":"form", "sessionId":"session", "message":"Which?",
            "requestedSchema":{"type":"object", "properties":{}}
        }}
    }))
    .unwrap();
    d.reg.open_request(&request, 1).unwrap();
    a.last_seq = 8;
    a.last_at = Some(Timestamp(1234));
    a.cursor = Some(Cursor {
        launch: 1,
        seq: 8,
        idx: 2,
    });
    let mut rx = d.bus.subscribe();
    a.finish_launch();

    let notes = notifications(&mut rx);
    assert!(matches!(
        notes.as_slice(),
        [
            Notification::Event(_),
            Notification::Event(_),
            Notification::Row(_)
        ]
    ));
    let ring = published_events(&a);
    assert_eq!(ring.len(), 2);
    for (idx, (env, expected)) in ring.iter().zip([close, expired]).enumerate() {
        assert_eq!(env.event, expected);
        assert_eq!(
            env.cursor,
            Cursor {
                launch: 1,
                seq: 8,
                idx: idx as u32 + 3
            }
        );
        assert_eq!(env.at, Timestamp(1234));
    }
    assert_eq!(a.cursor, ring.last().map(|e| e.cursor));
    assert_eq!(a.next_cursor().idx, 5);
    assert_eq!(
        d.reg.request(&request.id).unwrap().unwrap().1,
        RequestState::Expired
    );
    assert!(
        matches!(&a.transcript.entries()[0].update, SessionUpdate::ToolCall(call)
        if call.status == ToolCallStatus::Failed)
    );
    assert!(a.codec.is_none());
    assert!(!a.want_stats);
    assert!(!a.want_diffstat);
    assert!(a.stats_at.is_none());
    assert_eq!(a.last_seq, 8);
    assert_eq!(a.last_at, Some(Timestamp(1234)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_lost_shim_with_an_undecodable_receipt_still_finishes_the_stop() {
    // Like reconcile: the receipt's existence, not its decoding, says the
    // harness exited, so a park under way ends parked, not interrupted.
    let (_temp, d) = scratch_daemon();
    let mut a = actor(d.clone(), vec![]);
    let dir = d.cfg.paths.agent_dir(&a.id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(demi_shim::paths::exit_json(1)), "{torn").unwrap();
    a.stopping = Some(Stopping {
        mode: StopMode::Park,
        replies: Vec::new(),
        deadline: Instant::now(),
        escalated: true,
        terminal_lifecycle: None,
    });
    a.lost().await;
    assert_eq!(
        a.record().unwrap().lifecycle,
        Lifecycle::Parked { auto: None }
    );
}
