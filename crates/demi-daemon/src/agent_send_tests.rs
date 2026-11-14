//! Focused coverage for reply-free sends issued internally during launches.
use super::*;
use crate::daemon::test_support::{daemon, record};
use demi_adapters::driver::{ControlResponse, EncodedCommand, PromptDisposition};
use demi_protocol::control::AgentCommand as CommandInfo;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

struct RecordingDriver {
    commands: Arc<Mutex<Vec<AgentCommand>>>,
    next_id: usize,
}

impl Driver for RecordingDriver {
    fn encode(&mut self, command: &AgentCommand) -> std::result::Result<EncodedCommand, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.commands.lock().unwrap().push(command.clone());
        Ok(EncodedCommand {
            lines: vec![format!("line-{id}")],
            response_ids: vec![format!("request-{id}")],
        })
    }

    fn decode(&mut self, _: &[u8], _: Timestamp) -> Vec<Output> {
        unreachable!("the test supplies normalized control responses")
    }

    fn decode_oversized(&mut self, _: &[u8], _: u64, _: Timestamp) -> Vec<Output> {
        unreachable!("the test does not decode oversized records")
    }

    fn decode_input(&mut self, _: &[u8], _: Timestamp) -> Vec<AgentEvent> {
        unreachable!("the test does not decode harness input")
    }

    fn expire(&mut self, _: Timestamp) -> Vec<AgentEvent> {
        unreachable!("the test does not expire harness requests")
    }

    fn next_deadline(&self) -> Option<Timestamp> {
        None
    }

    fn finish(&mut self) -> Vec<AgentEvent> {
        unreachable!("the test does not finish the driver")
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

struct World {
    actor: Actor,
    encoded: Arc<Mutex<Vec<AgentCommand>>>,
    peer: BufReader<UnixStream>,
    _temp: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        let id = AgentId("send-test".into());
        let mut agent = record(id.clone());
        agent.lifecycle = Lifecycle::Running;
        d.reg.insert_agent(&agent).unwrap();

        let socket = temp.path().join(demi_shim::paths::SHIM_SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let conn = ShimConn::connect(&socket).await.unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        let encoded = Arc::new(Mutex::new(Vec::new()));
        let actor = Actor {
            d,
            id,
            launch: 1,
            codec: Some(Box::new(RecordingDriver {
                commands: encoded.clone(),
                next_id: 0,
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
            encoded,
            peer: BufReader::new(peer),
            _temp: temp,
        }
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

fn prompt_command(name: &str, action: CommandAction) -> CommandInfo {
    CommandInfo {
        name: name.into(),
        description: None,
        source: CommandSource::Extension,
        action,
    }
}

#[tokio::test]
async fn no_reply_send_preflight_validates_then_writes_follow_up() {
    let mut world = World::new().await;
    world
        .actor
        .send_running(
            "/custom continue".into(),
            SendMode::FollowUp,
            Origin::Demi,
            Disposition::Sent,
            None,
        )
        .await;

    assert_eq!(
        world.shim_request().await,
        json!({"op":"write", "line":"line-0"})
    );
    assert!(matches!(
        world.actor.pending_controls.get("request-0"),
        Some(PendingControl::SendPreflight { reply: None, .. })
    ));

    world
        .actor
        .control_response(
            "request-0".into(),
            Ok(ControlResponse::Commands(vec![prompt_command(
                "custom",
                CommandAction::Prompt,
            )])),
        )
        .await;
    assert_eq!(
        world.shim_request().await,
        json!({"op":"write", "line":"line-1"})
    );
    assert!(matches!(
        world.actor.pending_controls.get("request-1"),
        Some(PendingControl::Prompt {
            reply: None,
            disposition: Disposition::Sent,
        })
    ));
    assert_eq!(
        *world.encoded.lock().unwrap(),
        [
            AgentCommand::GetCommands,
            AgentCommand::Send {
                text: "/custom continue".into(),
                mode: SendMode::FollowUp,
                origin: Origin::Demi,
            },
        ]
    );

    world
        .actor
        .control_response(
            "request-1".into(),
            Ok(ControlResponse::Prompt(PromptDisposition::Queued)),
        )
        .await;
    assert!(world.actor.pending_controls.is_empty());
}

#[tokio::test]
async fn no_reply_send_preflight_refuses_attach_only_without_prompt() {
    let mut world = World::new().await;
    world
        .actor
        .send_running(
            "/interactive".into(),
            SendMode::FollowUp,
            Origin::Demi,
            Disposition::Sent,
            None,
        )
        .await;
    assert_eq!(
        world.shim_request().await,
        json!({"op":"write", "line":"line-0"})
    );

    world
        .actor
        .control_response(
            "request-0".into(),
            Ok(ControlResponse::Commands(vec![prompt_command(
                "interactive",
                CommandAction::AttachOnly,
            )])),
        )
        .await;

    assert!(world.actor.pending_controls.is_empty());
    assert_eq!(*world.encoded.lock().unwrap(), [AgentCommand::GetCommands]);
}
