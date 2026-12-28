//! Shared disposable daemon fixtures. No harness launches or history replay.
use super::*;
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Settlement;
use demi_adapters::driver::{Driver, EncodedCommand, Idle, Launch, Output};
use demi_protocol::agent::SessionRef;
use demi_protocol::delivery::TurnStatus;
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::Timestamp;
use demi_protocol::interaction::InteractionRequest;
use serde_json::json;

/// Any attempted historical replay is a deterministic failure, independent
/// of timing/RSS and even if log opening would otherwise silently fail.
#[derive(Debug)]
struct NoReplay;
impl Harness for NoReplay {
    fn id(&self) -> HarnessId {
        HarnessId::Pi
    }
    fn new_session(&self, _: &AgentId) -> SessionRef {
        SessionRef::Pi {
            session_file: "/unused".into(),
        }
    }
    fn argv(&self, _: &Launch) -> Result<Vec<String>> {
        panic!("unexpected launch")
    }
    fn driver(&self, _: AgentId, _: u32, _: PathBuf) -> Box<dyn Driver> {
        panic!("finished history replayed")
    }
    fn entry_tail(&self, _: &SessionRef) -> Option<String> {
        panic!("unexpected entry tail")
    }
    // It stands in for Pi, so it keeps Pi's launch validation.
    fn validate_thinking(&self, level: &str) -> Result<()> {
        demi_adapters::pi::validate_thinking(level)
    }
    fn validate_tools(&self, tools: &str) -> Result<()> {
        demi_adapters::pi::validate_tools(tools)
    }
}

pub(crate) fn daemon(dir: &Path) -> Arc<Daemon> {
    let paths = Paths {
        runtime: dir.join("runtime"),
        state: dir.join("state"),
        data: dir.join("data"),
        cache: dir.join("cache"),
    };
    Arc::new(Daemon {
        reg: Registry::open(&paths.db()).unwrap(),
        cfg: Config {
            paths,
            exec: vec![],
            harness: Arc::new(NoReplay),
            zmx: vec![],
            jj: Jj::default(),
            logs: crate::config::Logs::default(),
            limits: Arc::new(crate::config::LiveLimits::fixed(crate::config::Limits {
                max_running: std::num::NonZeroU32::new(8).unwrap(),
                writers_per_repo: std::num::NonZeroU32::new(3).unwrap(),
                ..crate::config::Limits::default()
            })),
            rate_limit: crate::config::RateLimit::default(),
            notify: demi_protocol::daemon::NotificationSettings::default(),
            ntfy: None,
            pi_agent_dir: dir.join("pi-agent"),
            defaults: crate::config::Defaults::default(),
            launch_env: crate::config::LaunchEnv::default(),
            director: crate::config::Director::default(),
            idle_park_minutes: 20,
            #[cfg(feature = "integration-test-support")]
            idle_park_after_override: None,
            #[cfg(feature = "integration-test-support")]
            test_checks: None,
            artifacts: None,
        },
        bus: broadcast::channel(16).0,
        notifications: crate::notifications::NotificationService::new(
            demi_protocol::daemon::NotificationSettings::default(),
        ),
        push: Arc::default(),
        agents: Mutex::new(HashMap::new()),
        admission: Mutex::new(()),
        cache_gate: AsyncMutex::new(()),
        shutdown: tokio::sync::watch::channel(false).0,
        director_lock: AsyncMutex::new(()),
        repo_locks: Mutex::default(),
        started: Instant::now(),
        deliveries: crate::delivery::Router::default(),
        panels: Default::default(),
        artifacts: Default::default(),
        attachments: Default::default(),
    })
}

pub(crate) fn scratch_daemon() -> (tempfile::TempDir, Arc<Daemon>) {
    let temp = tempfile::tempdir().unwrap();
    let d = daemon(temp.path());
    (temp, d)
}

pub(crate) fn temp_registry() -> (tempfile::TempDir, Registry) {
    let dir = tempfile::tempdir().unwrap();
    let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
    (dir, reg)
}

pub(crate) fn install_handle(d: &Daemon, id: AgentId, handle: Handle) {
    d.agents.lock().unwrap().insert(id, handle);
}

pub(crate) fn record(id: AgentId) -> AgentRecord {
    let spec: SpawnSpec = serde_json::from_value(json!({"role":"worker","cwd":"/unused"})).unwrap();
    AgentRecord {
        name: id.0.clone(),
        id,
        role: Role::Worker,
        parent_id: None,
        depth: 1,
        harness: HarnessId::Pi,
        model: None,
        cwd: spec.cwd.clone(),
        workspace_id: None,
        session_ref: SessionRef::Pi {
            session_file: "/unused".into(),
        },
        lifecycle: Lifecycle::Parked { auto: None },
        run_status: RunStatus::Idle,
        last_status_before_interrupt: None,
        usage: None,
        stop_intent: None,
        spec,
        created_at: now(),
    }
}

pub(crate) fn lightweight_opening(d: &Daemon, id: &str, text: &str) -> (AgentRecord, LaunchIntent) {
    let director = director_record("test root".into());
    d.reg.insert_agent(&director).unwrap();
    let mut lead = record(id.into());
    lead.parent_id = Some(director.id.clone());
    lead.spec.parent_id.clone_from(&lead.parent_id);
    lead.lifecycle = Lifecycle::Queued;
    lead.run_status = RunStatus::Starting;
    let intent = LaunchIntent {
        prompt: Some(Prompt {
            files: None,
            text: text.into(),
            origin: Origin::Human,
            mode: demi_protocol::daemon::SendMode::Auto,
        }),
        followups: vec![],
    };
    d.reg
        .insert_lightweight_project(
            &demi_protocol::project::ProjectCreateParams {
                files: None,
                director_id: director.id,
                operation_id: ulid(),
                text: text.into(),
                model: None,
                thinking: None,
                repository: None,
                mcp: None,
            },
            &mut lead,
            &intent,
            None,
            None,
        )
        .unwrap();
    (lead, intent)
}

pub(crate) fn question(id: &str, agent: &AgentId, at: u64) -> InteractionRequest {
    serde_json::from_value(json!({
        "id":id, "agentId":agent, "createdAt":at, "nativeId":format!("ui-{id}"),
        "body":{"kind":"elicitation", "request":{
            "mode":"form", "sessionId":"test", "message":"Which?",
            "requestedSchema":{"type":"object", "properties":{}}
        }}
    }))
    .unwrap()
}

pub(crate) fn settle(
    reg: &Registry,
    worker: &AgentRecord,
    seq: u64,
    status: TurnStatus,
    text: &str,
) {
    reg.settle(
        worker,
        1,
        seq,
        Timestamp(seq),
        Settlement {
            report: None,
            source_message_id: None,
            status,
            text: text.into(),
            error: None,
            usage: None,
        },
        None,
    )
    .unwrap();
}

pub(crate) fn director_record(id: AgentId) -> AgentRecord {
    let mut director = record(id);
    director.role = Role::Director;
    director.spec.role = Role::Director;
    director.depth = 0;
    director
}

/// Advance a stub writer across the real registry boundary without starting
/// a harness. The actor fixture controls when its own launch catches up.
pub(crate) fn rotate_stub_director(d: &Daemon, id: &AgentId) {
    let rec = d.reg.require_agent(id).unwrap();
    let expected = d.reg.conversation(id).unwrap();
    d.reg
        .set_launch_exit(id, expected.launch, &json!({}))
        .unwrap();
    d.reg
        .set_lifecycle(id, &Lifecycle::Parked { auto: None })
        .unwrap();
    d.reg
        .rotate_conversation(
            &demi_protocol::conversation::FreshParams {
                id: id.clone(),
                name: rec.name,
                expected,
                operation_id: ulid(),
            },
            &rec.session_ref,
            &SessionRef::Pi {
                session_file: d.cfg.paths.agent_dir(id).join(format!("{}.jsonl", ulid())),
            },
        )
        .unwrap();
    d.reg.insert_launch(id, expected.launch + 1).unwrap();
    d.reg.set_lifecycle(id, &Lifecycle::Running).unwrap();
}

/// A normalized driver for actor tests: it records what it encodes (each
/// command one line, `line-N`, correlated as `request-N`), hands back the
/// events and receipts a test queued, and reports the busy/open/idle state a test sets.
/// It never speaks a harness wire format.
pub(crate) struct FakeDriver {
    pub encoded: Arc<Mutex<Vec<HarnessCommand>>>,
    pub events: Vec<AgentEvent>,
    pub outputs: Vec<Output>,
    pub busy: bool,
    pub open_requests: bool,
    pub idle: Idle,
}

impl Default for FakeDriver {
    fn default() -> Self {
        Self {
            encoded: Default::default(),
            events: Vec::new(),
            outputs: Vec::new(),
            busy: false,
            open_requests: false,
            idle: Idle::Confirmed,
        }
    }
}

impl Driver for FakeDriver {
    fn encode(&mut self, command: &HarnessCommand) -> Result<EncodedCommand> {
        let mut encoded = self.encoded.lock().unwrap();
        let id = encoded.len();
        encoded.push(command.clone());
        Ok(EncodedCommand {
            lines: vec![format!("line-{id}")],
            response_ids: vec![format!("request-{id}")],
        })
    }

    fn decode(&mut self, _: &[u8], _: Timestamp) -> Vec<Output> {
        std::mem::take(&mut self.events)
            .into_iter()
            .map(Output::Event)
            .chain(std::mem::take(&mut self.outputs))
            .collect()
    }

    fn decode_oversized(&mut self, _: &[u8], _: u64, _: Timestamp) -> Vec<Output> {
        Vec::new()
    }

    fn decode_input(&mut self, _: &[u8], _: Timestamp) -> Vec<AgentEvent> {
        Vec::new()
    }

    fn expire(&mut self, _: Timestamp) -> Vec<AgentEvent> {
        Vec::new()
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
        self.idle
    }
}
