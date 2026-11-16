//! Focused coverage for send receipts and shared relaunch admission.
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

fn fill_capacity(actor: &Actor) {
    for index in 0..8 {
        let mut blocker = record(AgentId(format!("blocker-{index}")));
        blocker.lifecycle = Lifecycle::Starting;
        actor.d.reg.insert_agent(&blocker).unwrap();
    }
}

#[tokio::test]
async fn send_and_relaunch_keep_distinct_never_launched_checks() {
    for launch in [0, 1] {
        for persisted_launch in [false, true] {
            for send in [false, true] {
                let mut world = World::new().await;
                let actor = &mut world.actor;
                actor.conn = None;
                actor.launch = launch;
                if persisted_launch {
                    actor.d.reg.insert_launch(&actor.id, 1).unwrap();
                }
                fill_capacity(actor);
                if send {
                    let (tx, rx) = oneshot::channel();
                    actor
                        .send("caller".into(), SendMode::Steer, Origin::Human, tx)
                        .await;
                    assert_eq!(rx.await.unwrap().unwrap(), Disposition::Queued);
                } else {
                    assert!(!actor.relaunch(None).await.unwrap());
                }
                let queue = actor.d.reg.queue().unwrap();
                assert_eq!(queue.len(), 1);
                assert_eq!(queue[0].0, actor.id);
                assert_eq!(
                    queue[0].2.prepare,
                    if send { launch == 0 } else { !persisted_launch }
                );
            }
        }
    }
}

#[tokio::test]
async fn submit_launch_queues_all_prompts_before_applying_immediate_receipt_policy() {
    for prompts in [
        launch::LaunchPrompts::All,
        launch::LaunchPrompts::RetainLast,
    ] {
        let mut world = World::new().await;
        let actor = &mut world.actor;
        fill_capacity(actor);
        let prompt = |text: &str, mode, origin| Prompt {
            text: text.into(),
            mode,
            origin,
        };
        actor
            .d
            .reg
            .set_held_prompts(&actor.id, &[prompt("held", SendMode::Steer, Origin::Agent)])
            .unwrap();
        let intent = LaunchIntent {
            prepare: true,
            prompt: Some(prompt("task", SendMode::Auto, Origin::Demi)),
            followups: vec![prompt("caller", SendMode::FollowUp, Origin::Human)],
        };
        let mut expected = intent.clone();
        expected.merge_held(actor.d.reg.held_prompts(&actor.id).unwrap());
        assert!(!actor.submit_launch(None, intent, prompts).await.unwrap());
        let queue = actor.d.reg.queue().unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(
            serde_json::to_value(&queue[0].2).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
        assert!(actor.d.reg.held_prompts(&actor.id).unwrap().is_empty());
        assert!(world.encoded.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn submit_launch_execution_error_marks_failed_and_returns_the_original_error() {
    for prompts in [
        launch::LaunchPrompts::All,
        launch::LaunchPrompts::RetainLast,
    ] {
        let mut world = World::new().await;
        let actor = &mut world.actor;
        actor
            .d
            .reg
            .set_cwd(
                &actor.id,
                &PathBuf::from("/unused"),
                Some(&WorkspaceId("missing".into())),
            )
            .unwrap();
        let error = actor
            .submit_launch(
                None,
                LaunchIntent {
                    prepare: false,
                    prompt: None,
                    followups: vec![],
                },
                prompts,
            )
            .await
            .unwrap_err();
        assert_eq!(error, "unknown workspace missing");
        assert_eq!(
            actor.record().unwrap().lifecycle,
            Lifecycle::Failed { message: error }
        );
        assert_eq!(actor.status, RunStatus::Idle);
        assert!(actor.d.reg.queue().unwrap().is_empty());
        assert!(world.encoded.lock().unwrap().is_empty());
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
        world.actor.receipts.pending_controls.get("request-0"),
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
        world.actor.receipts.pending_controls.get("request-1"),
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
    assert!(world.actor.receipts.pending_controls.is_empty());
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

    assert!(world.actor.receipts.pending_controls.is_empty());
    assert_eq!(*world.encoded.lock().unwrap(), [AgentCommand::GetCommands]);
}
