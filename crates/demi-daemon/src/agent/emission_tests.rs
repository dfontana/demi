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
        tree_park_reply: None,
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

fn with_pipe_ends(a: &mut Actor) -> std::path::PathBuf {
    let dir = a.d.cfg.paths.agent_dir(&a.id);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(crate::paths::events_log(a.launch));
    a.conn = Some(Stdio::new(
        crate::journal::Journal::create(&path).unwrap(),
        tokio::io::sink(),
        tokio::io::empty(),
        tokio::io::empty(),
    ));
    a.rpc_live.store(true, Ordering::Relaxed);
    path
}

async fn drain_empty_pipes(a: &mut Actor) {
    for _ in 0..2 {
        let event = next_pipe(&mut a.conn).await;
        a.pipe_event(event).await;
    }
}

#[tokio::test]
async fn eof_does_not_complete_a_stop_or_substitute_for_guard_proof() {
    for proved in [false, true] {
        let (_temp, d) = scratch_daemon();
        let mut a = actor(d, vec![]);
        with_pipe_ends(&mut a);
        let dir = a.d.cfg.paths.agent_dir(&a.id);
        let lock = writer::acquire(&dir).unwrap();
        writer::arm(&lock, &dir, "headless-1").unwrap();
        let (reply, mut rx) = oneshot::channel();
        a.stop(StopMode::Kill, None, Some(reply), false).await;
        drain_empty_pipes(&mut a).await;
        assert!(a.conn.is_some());
        assert!(a.record().unwrap().stop_intent.is_some());
        assert!(matches!(
            rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));

        if proved {
            writer::resolve(&lock, &dir, "headless-1", Proof::Reaped).unwrap();
        }
        drop(lock);
        let status = std::process::ExitStatus::from_raw(0);
        a.pipe_event(PipeEvent::Reaped(Ok(status))).await;
        assert_eq!(rx.try_recv().unwrap().is_ok(), proved);
        let row = a.record().unwrap();
        assert_eq!(row.stop_intent.is_none(), proved);
        assert_eq!(dir.join(exit_json(1)).is_file(), proved);
        assert_eq!(matches!(row.lifecycle, Lifecycle::Stopped(_)), proved);
        assert_eq!(a.d.writer_busy(&a.id).unwrap(), !proved);
    }
}

#[tokio::test]
async fn shutdown_journals_final_stdout_without_overwriting_stop_intent_or_status() {
    let (_temp, d) = scratch_daemon();
    let mut a = actor(d.clone(), vec![status(RunStatus::Idle)]);
    let journal = with_pipe_ends(&mut a);
    a.persist_stop(Some(StopMode::Park));
    d.begin_shutdown();
    a.record_frame(Dir::Out, b"final".to_vec()).await;
    drain_empty_pipes(&mut a).await;
    let dir = a.d.cfg.paths.agent_dir(&a.id);
    let lock = writer::acquire(&dir).unwrap();
    writer::arm(&lock, &dir, "headless-1").unwrap();
    writer::resolve(&lock, &dir, "headless-1", Proof::Reaped).unwrap();
    drop(lock);
    a.pipe_event(PipeEvent::Reaped(Ok(std::process::ExitStatus::from_raw(0))))
        .await;
    assert!(a.conn.is_none());
    assert!(!dir.join(exit_json(1)).exists());
    let row = a.record().unwrap();
    assert_eq!(row.lifecycle, Lifecycle::Running);
    assert_eq!(row.run_status, RunStatus::Thinking);
    assert_eq!(row.stop_intent.unwrap().mode, StopMode::Park);
    let retained = crate::journal::read_log(&journal, 0).unwrap();
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].body, b"final");
}
