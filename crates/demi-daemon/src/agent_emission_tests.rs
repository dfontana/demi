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
        false
    }

    fn has_open_requests(&self) -> bool {
        false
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
        codec: Some(Box::new(EventsDriver { events })),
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
        answer_receipts: HashMap::new(),
        want_stats: false,
        stats_at: None,
        pending: VecDeque::new(),
        tick_for: None,
        lease: None,
        attach_replies: vec![],
        attach_closed: false,
        awaiting_input: false,
        awaiting_hydrate: false,
        checking_idle: false,
        probe_state: false,
        idle_since: None,
        removed: false,
        want_diffstat: false,
        stale_note: None,
        clearing: VecDeque::new(),
        delivery_receipts: HashMap::new(),
        pending_controls: HashMap::new(),
        commands: None,
    }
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
