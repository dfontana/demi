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
        assert_eq!(a.runtime().ready_for_new_turn(), expected.0, "busy={busy}");
        assert_eq!(
            a.runtime().ready_for_post_record_actions(),
            expected.1,
            "busy={busy}"
        );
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
    assert!(!a.runtime().ready_for_new_turn());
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
async fn report_survives_pending_stats_probe_but_not_staged_input() {
    use crate::daemon::test_support::{director_record, install_handle};
    use demi_adapters::driver::{ReportWitness, Settlement};
    use demi_protocol::{agent::ReportOutcome, delivery::TurnStatus};

    for staged in [false, true] {
        let root = director_record("director".into());
        let mut lead = record("lead".into());
        lead.parent_id = Some(root.id.clone());
        let mut connected = connected_actor::ConnectedActor::for_agent(lead);
        let actor = &mut connected.actor;
        actor.d.reg.insert_agent(&root).unwrap();
        let (handle, _rx) = Handle::stub_live_writer();
        install_handle(&actor.d, actor.id.clone(), handle);
        let authority = actor.d.reg.authority(&actor.id).unwrap().unwrap();
        actor.codec = Some(Box::new(FakeDriver {
            outputs: vec![Output::Settled(Settlement {
                source_message_id: Some("final".into()),
                text: "Outcome: complete\nThe report.".into(),
                status: TurnStatus::Done,
                usage: None,
                error: None,
                report: Some(ReportWitness {
                    authority,
                    outcome: ReportOutcome::Complete,
                }),
            })],
            ..Default::default()
        }));
        actor.write_cmd(HarnessCommand::GetStats).await.unwrap();
        if staged {
            actor
                .queue_lines(
                    vec!["next".into()],
                    None,
                    Some("next"),
                    send::InputPolicy::Staged,
                    None,
                )
                .unwrap();
        }
        assert!(actor.runtime().pipe_pending);
        read_record(actor).await;
        let turn = actor.d.reg.last_settled_turn(&actor.id).unwrap().unwrap();
        assert_eq!(turn.status, TurnStatus::Done);
        assert_eq!(
            turn.report_outcome,
            (!staged).then_some(ReportOutcome::Complete)
        );
        assert_eq!(actor.d.reg.pending_deliveries().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn newer_non_success_settlement_publishes_without_a_status_edge() {
    use demi_protocol::{agent::SettledTurnSummary, delivery::TurnStatus};

    let (_temp, d) = scratch_daemon();
    let mut a = actor(d.clone(), vec![]);
    let rec = a.record().unwrap();
    crate::daemon::test_support::settle(&d.reg, &rec, 1, TurnStatus::Done, "earlier reply");
    assert_eq!(
        d.owner_row(&rec).unwrap().last_settled_turn,
        Some(SettledTurnSummary {
            report_outcome: None,
            turn: 1,
            status: TurnStatus::Done,
        })
    );
    a.codec = Some(Box::new(FakeDriver {
        outputs: vec![Output::Settled(demi_adapters::driver::Settlement {
            report: None,
            source_message_id: None,
            status: TurnStatus::Aborted,
            text: String::new(),
            error: None,
            usage: None,
        })],
        ..FakeDriver::default()
    }));
    let mut rx = d.bus.subscribe();
    read_record(&mut a).await;
    let notes = notifications(&mut rx);
    let [Notification::Row(row)] = notes.as_slice() else {
        panic!("expected a settlement row, got {notes:?}");
    };
    assert_eq!(row.id, rec.id);
    assert_eq!(row.status, RunStatus::Thinking);
    assert_eq!(
        row.last_settled_turn,
        Some(SettledTurnSummary {
            report_outcome: None,
            turn: 2,
            status: TurnStatus::Aborted,
        })
    );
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

#[tokio::test]
async fn replay_and_live_share_record_order_without_replaying_effects() {
    use demi_adapters::driver::Harness;
    use demi_adapters::pi::PiHarness;
    use demi_protocol::interaction::CloseOutcome;

    // In Pi's decoded order, the timed dialog expires *before* the snapshot.
    // In the published order, hydration is first and neither reply takes a
    // cursor slot. The last logged record may or may not have its own event.
    let log = concat!(
        "1\to\t1\t{\"type\":\"extension_ui_request\",\"id\":\"answer\",\"method\":\"select\",\"title\":\"Pick\",\"options\":[\"a\"]}\n",
        "2\ti\t2\t{\"type\":\"extension_ui_response\",\"id\":\"answer\",\"value\":\"a\"}\n",
        "3\to\t3\t{\"type\":\"extension_ui_request\",\"id\":\"tick\",\"method\":\"select\",\"title\":\"Pick\",\"options\":[\"a\"],\"timeout\":1}\n",
        "4\tt\t4\t\n",
        "5\to\t5\t{\"type\":\"extension_ui_request\",\"id\":\"hydrate\",\"method\":\"select\",\"title\":\"Pick\",\"options\":[\"a\"],\"timeout\":2}\n",
        "6\ti\t6\t{\"type\":\"get_entries\",\"id\":\"d1\"}\n",
        "7\to\t7\t{\"type\":\"response\",\"id\":\"d1\",\"command\":\"get_entries\",\"success\":true,\"data\":{\"entries\":[{\"type\":\"message\",\"id\":\"e1\",\"parentId\":null,\"message\":{\"role\":\"user\",\"content\":\"attached text\"}}],\"leafId\":\"e1\"}}\n",
        "8\tx\t8\t9000000\t{\"type\":\"other\"\n",
        "9\ti\t9\t{\"type\":\"prompt\",\"id\":\"d2\",\"message\":\"go\"}\n",
        "10\to\t10\t{\"type\":\"response\",\"id\":\"d2\",\"command\":\"prompt\",\"success\":true,\"data\":{\"disposition\":\"handled\"}}\n",
        "11\to\t11\t{\"type\":\"agent_settled\",\"aborted\":false}\n",
        "12\to\t12\t{\"type\":\"tool_execution_start\",\"toolCallId\":\"tool\",\"toolName\":\"bash\",\"args\":{}}\n",
    );
    for silent_last in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let mut d = daemon(temp.path());
        let harness = Arc::new(PiHarness {
            data: temp.path().into(),
            command: vec![],
        });
        Arc::get_mut(&mut d).unwrap().cfg.harness = harness.clone();
        let mut a = actor(d.clone(), vec![]);
        let rec = a.record().unwrap();
        a.codec = Some(harness.driver(a.id.clone(), 1, rec.cwd.clone()));
        let dir = d.cfg.paths.agent_dir(&a.id);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(crate::paths::events_log(1));
        let tail = if silent_last {
            "13\ti\t13\t{\"type\":\"get_state\",\"id\":\"d3\"}\n"
        } else {
            ""
        };
        std::fs::write(&path, format!("{log}{tail}")).unwrap();
        let request_id = RequestId(format!("{}/L1/answer", a.id));
        let (delivery, mut receipt) = oneshot::channel();
        a.receipts.delivery.insert("d2".into(), delivery.into());
        let mut notes = d.bus.subscribe();

        let mut replayed = Vec::new();
        assert!(
            crate::history::events_after(&d, &rec, RING_START, |e| {
                replayed.push(e);
                true
            })
            .unwrap()
        );
        let page = crate::history::page(&d, rec, None, 20, None).unwrap();
        assert!(page.unavailable_launches.is_empty());
        assert!(notifications(&mut notes).is_empty());
        assert!(d.reg.result(&a.id, false).unwrap().is_none());
        assert!(d.reg.request(&request_id).unwrap().is_none());
        assert_eq!(d.reg.latest_launch(&a.id).unwrap().unwrap().last_seq, 0);
        assert!(matches!(
            receipt.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));

        for record in crate::journal::records(&path).unwrap() {
            let record = record.unwrap();
            if record.seq == 2 {
                assert!(d.reg.claim_request_answer(&request_id).unwrap());
                a.reduce_input(&record, Some(&request_id));
                assert_eq!(
                    d.reg.request(&request_id).unwrap().unwrap().1,
                    RequestState::Answering
                );
                d.reg.finish_request_answer(&request_id, true).unwrap();
            } else if record.dir == Dir::In {
                a.reduce_input(&record, None);
            } else {
                a.on_record(record).await;
            }
        }
        a.finish_launch();
        assert_eq!(receipt.try_recv().unwrap(), Ok(()));
        assert!(d.reg.result(&a.id, false).unwrap().is_some());
        let live = published_events(&a);
        assert_eq!(live, replayed);
        assert_eq!(a.transcript.entries(), page.transcript.entries);
        assert_eq!(a.cursor, page.transcript.cursor);

        let events_at = |seq| {
            live.iter()
                .filter(move |e| e.cursor.seq == seq)
                .map(|e| &e.event)
                .collect::<Vec<_>>()
        };
        assert!(matches!(
            events_at(2).as_slice(),
            [AgentEvent::InteractionClose {
                outcome: CloseOutcome::Answered,
                ..
            }]
        ));
        assert!(matches!(
            events_at(4).as_slice(),
            [AgentEvent::InteractionClose {
                outcome: CloseOutcome::Expired,
                ..
            }]
        ));
        assert!(matches!(
            events_at(7).as_slice(),
            [
                AgentEvent::Hydrated,
                AgentEvent::InteractionClose {
                    outcome: CloseOutcome::Expired,
                    ..
                }
            ]
        ));
        assert!(matches!(
            events_at(8).as_slice(),
            [AgentEvent::Update(SessionUpdate::Notice(_))]
        ));
        assert!(events_at(10).is_empty());
        let end = live.last().unwrap();
        assert_eq!(
            end.cursor,
            Cursor {
                launch: 1,
                seq: if silent_last { 13 } else { 12 },
                idx: if silent_last { 0 } else { 2 }
            }
        );
        assert_eq!(end.at, Timestamp(end.cursor.seq));
        assert!(matches!(
            end.event,
            AgentEvent::Update(SessionUpdate::ToolCallUpdate(_))
        ));
    }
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
