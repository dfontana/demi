//! Normalized driver events exercise the record and synthetic-close callsites.
use super::*;
use crate::daemon::test_support::{daemon, record};
use crate::registry::RequestState;
use demi_adapters::driver::EncodedCommand;
use demi_protocol::acp::{
    SessionUpdate, ToolCall, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
};
use demi_protocol::ids::RequestId;
use demi_protocol::interaction::InteractionRequest;
use tokio::sync::broadcast;

struct EventsDriver {
    events: Vec<AgentEvent>,
    busy: bool,
    open_requests: bool,
}

impl Driver for EventsDriver {
    fn encode(&mut self, _: &AgentCommand) -> Result<EncodedCommand> {
        unreachable!("no shim connection in emission tests")
    }

    fn decode(&mut self, _: &[u8], _: Timestamp) -> Vec<Output> {
        std::mem::take(&mut self.events)
            .into_iter()
            .map(Output::Event)
            .collect()
    }

    fn decode_oversized(&mut self, _: &[u8], _: u64, _: Timestamp) -> Vec<Output> {
        unreachable!()
    }

    fn decode_input(&mut self, _: &[u8], _: Timestamp) -> Vec<AgentEvent> {
        unreachable!()
    }

    fn expire(&mut self, _: Timestamp) -> Vec<AgentEvent> {
        unreachable!()
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        None
    }

    fn finish(&mut self) -> Vec<AgentEvent> {
        std::mem::take(&mut self.events)
    }

    fn is_busy(&self) -> bool {
        self.busy
    }

    fn has_open_requests(&self) -> bool {
        self.open_requests
    }

    fn idle(&self) -> Idle {
        Idle::Confirmed
    }
}

fn actor(d: Arc<Daemon>, events: Vec<AgentEvent>) -> Actor {
    let id = AgentId("worker".into());
    let mut rec = record(id.clone());
    rec.lifecycle = Lifecycle::Running;
    rec.run_status = RunStatus::Thinking;
    d.reg.insert_agent(&rec).unwrap();
    d.reg.insert_launch(&id, 1).unwrap();
    Actor {
        d,
        id,
        launch: 1,
        codec: Some(Box::new(EventsDriver {
            events,
            busy: false,
            open_requests: false,
        })),
        conn: None,
        notification_busy: Arc::new(AtomicBool::new(true)),
        notification_restored: Arc::new(AtomicBool::new(true)),
        notification_prompts: HashSet::new(),
        transcript: Transcript::default(),
        cursor: None,
        last_seq: 0,
        last_at: None,
        replay_until: 0,
        ring: Arc::default(),
        status: RunStatus::Thinking,
        stopping: None,
        receipts: Receipts::default(),
        want_stats: false,
        stats_at: None,
        tick_for: None,
        attach: AttachState::default(),
        awaiting_input: false,
        checking_idle: false,
        probe_state: false,
        idle_since: None,
        removed: false,
        want_diffstat: false,
        stale_note: None,
        commands: None,
    }
}

fn refuse_status_writes(a: &Actor) {
    rusqlite::Connection::open(a.d.cfg.paths.db())
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_status BEFORE UPDATE OF run_status ON agents
             BEGIN SELECT RAISE(ABORT, 'status write refused'); END;",
        )
        .unwrap();
}

#[test]
fn run_status_helper_persists_every_status_without_publishing_or_side_actions() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(daemon(temp.path()), vec![]);
    let mut rx = a.d.bus.subscribe();
    a.notification_prompts.insert("pending-prompt".into());
    for status in [
        RunStatus::Starting,
        RunStatus::Idle,
        RunStatus::Thinking,
        RunStatus::Tool,
        RunStatus::WaitingInput,
        RunStatus::Compacting,
        RunStatus::Retrying,
        RunStatus::RateLimited,
        RunStatus::Error,
    ] {
        a.set_run_status(status).unwrap();
        assert_eq!(a.status, status);
        assert_eq!(a.record().unwrap().run_status, status);
        assert_eq!(a.record().unwrap().lifecycle, Lifecycle::Running);
        assert!(notifications(&mut rx).is_empty());
        assert!(a.ring.lock().unwrap().events.is_empty());
        assert!(a.cursor.is_none());
        assert!(!a.want_stats);
        assert!(!a.want_diffstat);
        assert!(a.notification_prompts.contains("pending-prompt"));
    }
}

#[test]
fn run_status_helper_returns_the_registry_error_after_updating_local_state() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(daemon(temp.path()), vec![]);
    refuse_status_writes(&a);
    let mut rx = a.d.bus.subscribe();
    assert_eq!(
        a.set_run_status(RunStatus::Tool),
        Err("registry: status write refused".into())
    );
    assert_eq!(a.status, RunStatus::Tool);
    assert_eq!(a.record().unwrap().run_status, RunStatus::Thinking);
    assert!(notifications(&mut rx).is_empty());
}

#[test]
fn run_status_failure_path_keeps_lifecycle_publication_even_if_status_write_fails() {
    for refused in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let mut a = actor(daemon(temp.path()), vec![]);
        if refused {
            refuse_status_writes(&a);
        }
        let mut rx = a.d.bus.subscribe();
        a.fail("launch failed".into());
        let lifecycle = Lifecycle::Failed {
            message: "launch failed".into(),
        };
        let stored_status = if refused {
            RunStatus::Thinking
        } else {
            RunStatus::Idle
        };
        assert_eq!(a.status, RunStatus::Idle);
        assert_eq!(a.record().unwrap().run_status, stored_status);
        assert_eq!(a.record().unwrap().lifecycle, lifecycle);
        assert!(
            matches!(notifications(&mut rx).as_slice(), [Notification::Row(row)]
            if row.status == stored_status && row.lifecycle == lifecycle)
        );
    }
}

#[test]
fn run_status_hydration_keeps_its_guard_and_silent_persistence_policy() {
    for refused in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let mut a = actor(daemon(temp.path()), vec![]);
        a.set_run_status(RunStatus::Starting).unwrap();
        if refused {
            refuse_status_writes(&a);
        }
        let mut rx = a.d.bus.subscribe();
        a.awaiting_input = true;
        a.idle_after_hydrate();
        assert_eq!(a.status, RunStatus::Starting);
        assert_eq!(a.record().unwrap().run_status, RunStatus::Starting);
        a.awaiting_input = false;
        a.idle_after_hydrate();
        assert_eq!(a.status, RunStatus::Idle);
        assert_eq!(
            a.record().unwrap().run_status,
            if refused {
                RunStatus::Starting
            } else {
                RunStatus::Idle
            }
        );
        assert!(notifications(&mut rx).is_empty());
    }
}

#[tokio::test]
async fn run_status_emit_keeps_event_before_row_and_replay_policy_on_write_failure() {
    for mode in [EmitMode::Live, EmitMode::Replay, EmitMode::SyntheticClose] {
        let temp = tempfile::tempdir().unwrap();
        let mut a = actor(daemon(temp.path()), vec![]);
        refuse_status_writes(&a);
        let mut rx = a.d.bus.subscribe();
        let event = AgentEvent::Status {
            status: RunStatus::Idle,
            detail: None,
        };
        a.emit(
            Cursor {
                launch: 1,
                seq: 1,
                idx: 0,
            },
            Timestamp(1234),
            event.clone(),
            mode,
        );
        assert_eq!(a.status, RunStatus::Idle);
        assert_eq!(a.record().unwrap().run_status, RunStatus::Thinking);
        let notes = notifications(&mut rx);
        let published = !matches!(mode, EmitMode::Replay);
        if published {
            assert!(matches!(&notes[0], Notification::Event(env) if env.event == event));
        }
        assert!(
            matches!(&notes[usize::from(published)], Notification::Row(row)
            if row.status == RunStatus::Thinking)
        );
        assert_eq!(notes.len(), usize::from(published) + 1);
        assert_eq!(a.ring.lock().unwrap().events.len(), usize::from(published));
        assert_eq!(a.want_stats, matches!(mode, EmitMode::Live));
        assert_eq!(a.want_diffstat, matches!(mode, EmitMode::Live));
    }
}

#[tokio::test]
async fn run_status_exit_keeps_ignored_write_errors_and_lifecycle_publication() {
    for refused in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let mut a = actor(daemon(temp.path()), vec![]);
        if refused {
            refuse_status_writes(&a);
        }
        let mut rx = a.d.bus.subscribe();
        a.exited(json!({"code":0, "signal":null})).await;
        let stored_status = if refused {
            RunStatus::Thinking
        } else {
            RunStatus::Idle
        };
        assert_eq!(a.status, RunStatus::Idle);
        assert_eq!(a.record().unwrap().run_status, stored_status);
        assert_eq!(a.record().unwrap().lifecycle, Lifecycle::Exited);
        assert!(
            matches!(notifications(&mut rx).as_slice(), [Notification::Row(row)]
            if row.status == stored_status && row.lifecycle == Lifecycle::Exited)
        );
        assert!(a.codec.is_none());
        assert!(a.conn.is_none());
    }
}

#[test]
fn readiness_policies_preserve_each_status_driver_input_and_prompt_guard() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(daemon(temp.path()), vec![]);
    for status in [
        RunStatus::Starting,
        RunStatus::Idle,
        RunStatus::Thinking,
        RunStatus::Tool,
        RunStatus::WaitingInput,
        RunStatus::Compacting,
        RunStatus::Retrying,
        RunStatus::RateLimited,
        RunStatus::Error,
    ] {
        for driver in [
            None,
            Some((false, false)),
            Some((false, true)),
            Some((true, false)),
            Some((true, true)),
        ] {
            for awaiting_input in [false, true] {
                for pending in ["none", "prompt", "preflight", "commands"] {
                    a.status = status;
                    a.codec = driver.map(|(busy, open_requests)| {
                        Box::new(EventsDriver {
                            events: vec![],
                            busy,
                            open_requests,
                        }) as Box<dyn Driver>
                    });
                    a.awaiting_input = awaiting_input;
                    a.receipts.pending_controls.clear();
                    let control = match pending {
                        "none" => None,
                        "prompt" => Some(PendingControl::Prompt {
                            reply: None,
                            disposition: Disposition::Sent,
                        }),
                        "preflight" => Some(PendingControl::SendPreflight {
                            text: "/custom".into(),
                            mode: SendMode::Auto,
                            origin: Origin::Human,
                            disposition: Disposition::Sent,
                            reply: None,
                        }),
                        "commands" => Some(PendingControl::Commands(oneshot::channel().0)),
                        _ => unreachable!(),
                    };
                    if let Some(control) = control {
                        a.receipts
                            .pending_controls
                            .insert("pending".into(), control);
                    }

                    let settled_status = matches!(status, RunStatus::Idle | RunStatus::RateLimited);
                    let new_turn = settled_status
                        && !awaiting_input
                        && matches!(driver, None | Some((false, false)))
                        && matches!(pending, "none" | "commands");
                    let post_record = settled_status && matches!(driver, Some((_, false)));
                    assert_eq!(
                        a.ready_for_new_turn(),
                        new_turn,
                        "new turn: {status:?}, {driver:?}, input={awaiting_input}, {pending}"
                    );
                    assert_eq!(
                        a.ready_for_post_record_actions(),
                        post_record,
                        "post record: {status:?}, {driver:?}, input={awaiting_input}, {pending}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn post_record_diffstat_and_park_keep_their_distinct_readiness_policy() {
    let temp = tempfile::tempdir().unwrap();
    let mut a = actor(daemon(temp.path()), vec![]);
    a.status = RunStatus::Idle;
    a.awaiting_input = true;
    a.receipts.pending_controls.insert(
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
            Box::new(EventsDriver {
                events: vec![],
                busy,
                open_requests,
            }) as Box<dyn Driver>
        });
        a.after_record().await;
        assert!(a.want_diffstat);
        assert!(!a.stopping.as_ref().unwrap().escalated);
    }

    // An accepted record can finish the old turn while a new prompt/input
    // and driver activity still prevent the new-turn workspace preparation.
    a.codec = Some(Box::new(EventsDriver {
        events: vec![],
        busy: true,
        open_requests: false,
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
    assert!(a.receipts.pending_controls.contains_key("prompt"));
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
    let temp = tempfile::tempdir().unwrap();
    let d = daemon(temp.path());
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
    assert_eq!(
        a.ring
            .lock()
            .unwrap()
            .events
            .iter()
            .cloned()
            .collect::<Vec<_>>(),
        published
    );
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
    let temp = tempfile::tempdir().unwrap();
    let d = daemon(temp.path());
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
    assert!(a.ring.lock().unwrap().events.is_empty());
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
    let temp = tempfile::tempdir().unwrap();
    let d = daemon(temp.path());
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
    let ring = a.ring.lock().unwrap();
    assert_eq!(ring.events.len(), 2);
    for (idx, (env, expected)) in ring.events.iter().zip([close, expired]).enumerate() {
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
    assert_eq!(a.cursor, ring.events.back().map(|e| e.cursor));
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
