//! Exercise the actor's deferred parking guards, not just its local predicate.
use super::*;
use crate::daemon::test_support::{daemon, record};
use crate::registry::DeliveryState;
use demi_adapters::driver::EncodedCommand;
use demi_protocol::delivery::{TurnStatus, WaitParams};
use demi_protocol::ids::RequestId;
use demi_protocol::interaction::InteractionRequest;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

/// A normalized driver with independently controlled idle confirmation. It
/// never starts a harness or interprets Pi wire data.
struct IdleDriver {
    idle: Idle,
    probes: Arc<Mutex<Vec<AgentCommand>>>,
}

impl Driver for IdleDriver {
    fn encode(&mut self, command: &AgentCommand) -> Result<EncodedCommand> {
        assert_eq!(*command, AgentCommand::GetState);
        self.probes.lock().unwrap().push(command.clone());
        Ok(EncodedCommand {
            lines: vec!["idle-probe".into()],
            response_ids: vec![],
        })
    }

    fn decode(&mut self, _: &[u8], _: Timestamp) -> Vec<Output> {
        unreachable!("parking checks do not decode harness records")
    }

    fn decode_oversized(&mut self, _: &[u8], _: u64, _: Timestamp) -> Vec<Output> {
        unreachable!("parking checks do not decode harness records")
    }

    fn decode_input(&mut self, _: &[u8], _: Timestamp) -> Vec<AgentEvent> {
        unreachable!("parking checks do not decode harness records")
    }

    fn expire(&mut self, _: Timestamp) -> Vec<AgentEvent> {
        unreachable!("parking checks do not expire requests")
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        None
    }

    fn finish(&mut self) -> Vec<AgentEvent> {
        unreachable!("parking checks do not finish the driver")
    }

    fn is_busy(&self) -> bool {
        false
    }

    fn has_open_requests(&self) -> bool {
        false
    }

    fn idle(&self) -> Idle {
        self.idle
    }
}

struct World {
    actor: Actor,
    tx: mpsc::UnboundedSender<Cmd>,
    commands: mpsc::UnboundedReceiver<Cmd>,
    probes: Arc<Mutex<Vec<AgentCommand>>>,
    peer: BufReader<UnixStream>,
    _temp: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        let mut parent = record(AgentId("parent".into()));
        parent.lifecycle = Lifecycle::Running;
        d.reg.insert_agent(&parent).unwrap();
        let socket = temp.path().join(demi_shim::paths::SHIM_SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let conn = ShimConn::connect(&socket).await.unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        let (tx, commands) = mpsc::unbounded_channel();
        let probes = Arc::new(Mutex::new(vec![]));
        let actor = Actor {
            d,
            id: parent.id,
            launch: 1,
            codec: Some(Box::new(IdleDriver {
                idle: Idle::Confirmed,
                probes: probes.clone(),
            })),
            conn: Some(conn),
            notification_busy: Arc::new(AtomicBool::new(true)),
            notification_restored: Arc::new(AtomicBool::new(true)),
            notification_prompts: HashSet::new(),
            transcript: Transcript::default(),
            cursor: None,
            last_seq: 0,
            last_at: None,
            replay_until: 0,
            ring: Arc::default(),
            status: RunStatus::Idle,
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
        };
        Self {
            actor,
            tx,
            commands,
            probes,
            peer: BufReader::new(peer),
            _temp: temp,
        }
    }

    fn elapsed(&mut self) {
        self.actor.idle_since =
            Some(Instant::now() - self.actor.d.cfg.idle_park_after() - Duration::from_secs(1));
    }

    fn idle(&mut self, idle: Idle) {
        self.actor.codec = Some(Box::new(IdleDriver {
            idle,
            probes: self.probes.clone(),
        }));
    }

    async fn check(&mut self) {
        self.actor.auto_park_check(&self.commands).await;
    }

    fn assert_blocked(&self) {
        assert!(self.actor.idle_since.is_none());
        self.assert_not_stopping();
    }

    fn assert_not_stopping(&self) {
        assert!(self.actor.stopping.is_none());
        assert!(self.actor.record().unwrap().stop_intent.is_none());
    }

    async fn shim_request(&mut self) -> serde_json::Value {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(1), self.peer.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

fn question(agent: &AgentId) -> InteractionRequest {
    serde_json::from_value(json!({
        "id":"question", "agentId":agent, "createdAt":1, "nativeId":"ui-1",
        "body":{"kind":"elicitation", "request":{
            "mode":"form", "sessionId":"test", "message":"Which?",
            "requestedSchema":{"type":"object", "properties":{}}
        }}
    }))
    .unwrap()
}

#[tokio::test]
async fn actor_waits_for_reserved_results_and_pending_request_routes_before_parking() {
    let mut w = World::new().await;
    let mut child = record(AgentId("child".into()));
    child.parent_id = Some(w.actor.id.clone());
    w.actor.d.reg.insert_agent(&child).unwrap();
    w.actor
        .d
        .reg
        .settle(
            &child,
            1,
            1,
            now(),
            demi_adapters::driver::Settlement {
                status: TurnStatus::Done,
                text: "result".into(),
                error: None,
                usage: None,
            },
        )
        .unwrap();
    let claim = crate::delivery::wait(
        w.actor.d.clone(),
        None,
        WaitParams {
            ids: Some(vec![child.id.clone()]),
            timeout_ms: Some(0),
        },
    )
    .await
    .unwrap();
    assert_eq!(claim.deliveries.len(), 1);
    for idle in [Idle::Confirmed, Idle::Unconfirmed] {
        w.idle(idle);
        w.elapsed();
        w.check().await;
        w.assert_blocked();
        assert!(w.probes.lock().unwrap().is_empty());
    }
    claim.commit(DeliveryState::Claimed).unwrap();
    drop(claim);

    let request = question(&child.id);
    w.actor.d.reg.open_request(&request, 1).unwrap();
    for idle in [Idle::Confirmed, Idle::Unconfirmed] {
        w.idle(idle);
        w.elapsed();
        w.check().await;
        w.assert_blocked();
        assert!(w.probes.lock().unwrap().is_empty());
    }
    w.actor
        .d
        .reg
        .mark_request_routes_delivered(&[request.id])
        .unwrap();

    // Clearing either blocker cannot inherit the elapsed baseline. Only a
    // fresh continuous interval can persist intent and close the harness.
    w.idle(Idle::Confirmed);
    w.check().await;
    assert!(w.actor.idle_since.is_some());
    w.assert_not_stopping();
    w.elapsed();
    w.check().await;
    let intent = w.actor.record().unwrap().stop_intent.unwrap();
    assert_eq!(intent.mode, StopMode::Park);
    assert_eq!(intent.auto_park.unwrap().idle_minutes, 20);
    let stopping = w.actor.stopping.as_ref().unwrap();
    assert!(stopping.replies.is_empty());
    assert_eq!(w.shim_request().await, json!({"op":"close_stdin"}));
}

#[tokio::test]
async fn actor_requires_confirmed_idle_and_only_probes_when_receipts_allow_it() {
    let mut w = World::new().await;
    w.idle(Idle::AwaitingReceipts);
    w.elapsed();
    w.check().await;
    w.assert_blocked();
    assert!(!w.actor.checking_idle);
    assert!(w.probes.lock().unwrap().is_empty());

    w.idle(Idle::Unconfirmed);
    w.elapsed();
    w.check().await;
    w.assert_blocked();
    assert!(w.actor.checking_idle);
    assert_eq!(*w.probes.lock().unwrap(), [AgentCommand::GetState]);
    assert_eq!(
        w.shim_request().await,
        json!({"op":"write", "line":"idle-probe"})
    );
    w.actor.shim_msg(ShimMsg::Reply(json!({"ok":true}))).await;
    w.check().await;
    w.assert_blocked();
    assert_eq!(w.probes.lock().unwrap().len(), 1);

    // The normalized probe response makes confirmation fresh, but starts
    // a new interval rather than preserving the baseline from before it.
    w.actor.checking_idle = false;
    w.idle(Idle::Confirmed);
    w.check().await;
    assert!(w.actor.idle_since.is_some());
    w.assert_not_stopping();
}

#[tokio::test]
async fn actor_fails_closed_when_parking_registry_checks_fail() {
    for table in ["attach_leases", "requests", "deliveries", "request_routes"] {
        let mut w = World::new().await;
        // A corrupt/unavailable store must not turn an old baseline into a
        // park. The separate connection touches only this temporary registry.
        rusqlite::Connection::open(w.actor.d.cfg.paths.db())
            .unwrap()
            .execute(&format!("DROP TABLE {table}"), [])
            .unwrap();
        for idle in [Idle::Confirmed, Idle::Unconfirmed] {
            w.idle(idle);
            w.elapsed();
            w.check().await;
            w.assert_blocked();
            assert!(w.probes.lock().unwrap().is_empty(), "{table}");
            assert!(!w.actor.checking_idle, "{table}");
        }
    }
}

#[tokio::test]
async fn actor_receipts_requests_leases_and_queued_commands_reset_confirmed_idle() {
    for blocker in [
        "input",
        "shim",
        "delivery",
        "answer",
        "control",
        "command",
        "request",
        "cached-lease",
        "stored-lease",
    ] {
        let mut w = World::new().await;
        match blocker {
            "input" => w.actor.awaiting_input = true,
            "shim" => w.actor.pending.push_back(None),
            "delivery" => {
                w.actor
                    .delivery_receipts
                    .insert("delivery".into(), oneshot::channel().0);
            }
            "answer" => {
                w.actor.answer_receipts.insert(
                    "answer".into(),
                    AnswerReceipt {
                        request_id: RequestId("request".into()),
                        reply: oneshot::channel().0,
                    },
                );
            }
            "control" => {
                w.actor.pending_controls.insert(
                    "control".into(),
                    PendingControl::Prompt {
                        reply: None,
                        disposition: Disposition::Sent,
                    },
                );
            }
            "command" => {
                w.tx.send(Cmd::Models {
                    reply: oneshot::channel().0,
                })
                .unwrap()
            }
            "request" => {
                let request = question(&w.actor.id);
                w.actor.d.reg.open_request(&request, 1).unwrap();
            }
            "cached-lease" | "stored-lease" => {
                let lease = Lease::new(&w.actor.d.cfg, &w.actor.record().unwrap(), false).unwrap();
                if blocker == "cached-lease" {
                    w.actor.lease = Some(lease);
                } else {
                    w.actor.d.reg.save_lease(&w.actor.id, &lease).unwrap();
                }
            }
            _ => unreachable!(),
        }
        w.elapsed();
        w.check().await;
        w.assert_blocked();
        assert!(w.probes.lock().unwrap().is_empty(), "{blocker}");
    }
}
