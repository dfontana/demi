//! Shared disposable daemon fixtures. No harness launches or history replay.
use super::*;
use demi_adapters::driver::{Driver, Launch};
use demi_protocol::agent::SessionRef;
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
            shim: vec![],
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
            desktop_notify_command: vec![],
            pi_agent_dir: dir.join("pi-agent"),
            defaults: crate::config::Defaults::default(),
            launch_env: crate::config::LaunchEnv::default(),
            director: crate::config::Director::default(),
            idle_park_minutes: 20,
        },
        bus: broadcast::channel(16).0,
        notifications: crate::notifications::NotificationService::new(
            demi_protocol::daemon::NotificationSettings::default(),
            vec![],
        ),
        push: Arc::default(),
        agents: Mutex::new(HashMap::new()),
        admission: Mutex::new(()),
        director_lock: AsyncMutex::new(()),
        repo_locks: Mutex::default(),
        started: Instant::now(),
        deliveries: crate::delivery::Router::default(),
    })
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

pub(super) fn director_record(id: AgentId) -> AgentRecord {
    let mut director = record(id);
    director.role = Role::Director;
    director.spec.role = Role::Director;
    director.depth = 0;
    director
}
