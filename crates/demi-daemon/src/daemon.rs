//! demid's shared state, startup and reconcile (DESIGN §4, §5).

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use demi_protocol::agent::StopReason;
use demi_protocol::agent::{HarnessId, Lifecycle, Role, RunStatus, SessionRef, SpawnSpec};
use demi_protocol::daemon::{Notification, SpawnResult, StopMode};
use demi_protocol::ids::AgentId;
use nix::fcntl::{Flock, FlockArg};
use tokio::net::UnixListener;
use tokio::sync::broadcast;

use crate::agent::{self, Boot, Handle};
use crate::paths::Paths;
use crate::registry::{AgentRecord, Registry};
use crate::shim;
use crate::util::{Result, ctx, now, ulid};
use crate::workspace::Jj;

/// DESIGN §4 Resume; `{reason}` and `{time}` are filled in.
pub const RESUME_MESSAGE: &str = "Demi: your previous turn was interrupted ({reason}, {time}); \
this was not a rejection of your last action. Re-check the current state (files, workspace, \
running processes) before repeating any side effect, then continue the task.";

#[derive(Debug, Clone)]
pub struct Config {
    pub paths: Paths,
    /// The command that starts a shim; `demi shim` in the product.
    pub shim: Vec<String>,
    /// The Pi command; Demi appends `--mode rpc --session …`.
    pub pi: Vec<String>,
    /// zmx command prefix (DEMI_ZMX_COMMAND, a JSON string array).
    pub zmx: Vec<String>,
    /// Optional explicit hook path; otherwise embedded bridge is installed in state.
    pub bridge: Option<PathBuf>,
    pub jj: Jj,
    pub resume_message: String,
}

impl Config {
    /// Paths from the XDG environment. `DEMI_SHIM_COMMAND` and
    /// `DEMI_PI_COMMAND` (JSON string arrays) override the commands until
    /// the config file lands (ticket 08).
    pub fn from_env() -> Result<Config> {
        let argv = |var: &str, default: Vec<String>| -> Result<Vec<String>> {
            match std::env::var(var) {
                Ok(s) => serde_json::from_str(&s).map_err(ctx(var)),
                Err(_) => Ok(default),
            }
        };
        let exe = std::env::current_exe()
            .map_err(ctx("current exe"))?
            .to_string_lossy()
            .into_owned();
        Ok(Config {
            paths: Paths::from_env()?,
            shim: argv("DEMI_SHIM_COMMAND", vec![exe, "shim".into()])?,
            pi: argv("DEMI_PI_COMMAND", vec!["pi".into()])?,
            zmx: argv("DEMI_ZMX_COMMAND", vec!["zmx".into()])?,
            bridge: std::env::var_os("DEMI_BRIDGE_PATH").map(PathBuf::from),
            jj: Jj::default(),
            resume_message: RESUME_MESSAGE.into(),
        })
    }
}

pub struct Daemon {
    pub cfg: Config,
    pub reg: Registry,
    pub bus: broadcast::Sender<Notification>,
    agents: Mutex<HashMap<AgentId, Handle>>,
    pub started: Instant,
}

/// Creates `dir` and its parents; the Demi-owned levels are 0700.
pub fn private_dirs(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(ctx("mkdir"))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(ctx("chmod"))
}

impl Daemon {
    pub fn handle(&self, id: &AgentId) -> Result<Handle> {
        self.agents
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| format!("unknown agent {id}"))
    }

    pub fn publish_row(&self, id: &AgentId) {
        if let Ok(Some(rec)) = self.reg.agent(id)
            && let Ok(row) = self.reg.row(&rec)
        {
            let _ = self.bus.send(Notification::Row(row));
        }
    }

    /// Writes the agent row, then hands off to its actor, which prepares the
    /// workspace and launches. Returns at once (lifecycle `starting`).
    pub fn spawn(self: &Arc<Self>, spec: SpawnSpec) -> Result<SpawnResult> {
        if !matches!(spec.harness, None | Some(HarnessId::Pi)) {
            return Err("only Pi agents are supported in M1".into());
        }
        if !spec.cwd.is_absolute() || !spec.cwd.is_dir() {
            return Err(format!(
                "cwd {} is not an absolute directory",
                spec.cwd.display()
            ));
        }
        let depth = match &spec.parent_id {
            Some(p) => {
                let parent = self
                    .reg
                    .agent(p)?
                    .ok_or_else(|| format!("unknown parent {p}"))?;
                parent.depth + 1
            }
            None if spec.role == Role::Director => 0,
            None => 1,
        };
        let id = AgentId(ulid());
        let name = match &spec.name {
            Some(n) => n.clone(),
            None => self.reg.next_name()?,
        };
        let session_file = self.cfg.paths.pi_sessions(&id).join(format!("{id}.jsonl"));
        let rec = AgentRecord {
            id: id.clone(),
            name: name.clone(),
            role: spec.role,
            parent_id: spec.parent_id.clone(),
            depth,
            harness: HarnessId::Pi,
            model: spec.model.clone(),
            cwd: spec.cwd.clone(),
            workspace_id: None,
            session_ref: SessionRef::Pi { session_file },
            lifecycle: Lifecycle::Starting,
            run_status: RunStatus::Starting,
            last_status_before_interrupt: None,
            usage: None,
            stop_intent: None,
            spec: spec.clone(),
            created_at: now(),
        };
        self.reg.insert_agent(&rec)?;
        let handle = agent::start(self.clone(), id.clone(), Boot::New { task: spec.task });
        self.agents.lock().unwrap().insert(id.clone(), handle);
        self.publish_row(&id);
        Ok(SpawnResult { id, name })
    }

    /// Startup: live shims are reattached and replayed; dead ones leave
    /// their agent `exited` (an exit file exists) or `interrupted`. Nothing
    /// is resumed.
    fn reconcile(self: &Arc<Self>) -> Result<()> {
        for rec in self.reg.agents()? {
            let dir = self.cfg.paths.agent_dir(&rec.id);
            // Any agent whose shim still runs is reattached, whatever the
            // registry says: a live harness is never left unread.
            let live = shim::alive(&dir);
            let launches = self.reg.launches(&rec.id)?;
            let attached = self.reg.lease(&rec.id)?.is_some_and(|l| l.active());
            if attached {
                // The actor reconciles the persisted lease before accepting writers.
            } else if live {
                if rec.lifecycle != Lifecycle::Running {
                    self.reg.set_lifecycle(&rec.id, &Lifecycle::Running)?;
                }
            } else if matches!(rec.lifecycle, Lifecycle::Starting | Lifecycle::Running) {
                let l = if launches.is_empty() {
                    // demid stopped while preparing the workspace or launch.
                    if let Some(ws) = &rec.workspace_id
                        && self
                            .reg
                            .workspace(ws)?
                            .is_some_and(|w| w.state == "creating")
                    {
                        self.reg.set_workspace_state(ws, "failed")?;
                    }
                    Lifecycle::Failed {
                        message: "demid stopped before the agent started".into(),
                    }
                } else {
                    let n = launches.last().map_or(0, |l| l.n);
                    let exited = dir.join(format!("exit.{n}.json")).exists();
                    match (exited, rec.stop_intent) {
                        (true, Some(StopMode::Park)) => Lifecycle::Parked,
                        (true, Some(StopMode::Kill)) => Lifecycle::Stopped(StopReason::User),
                        (true, None) => Lifecycle::Exited,
                        (false, _) => {
                            self.reg
                                .set_last_status_before_interrupt(&rec.id, Some(rec.run_status))?;
                            Lifecycle::Interrupted
                        }
                    }
                };
                self.reg.set_stop_intent(&rec.id, None)?;
                self.reg.set_lifecycle(&rec.id, &l)?;
            }
            let handle = agent::start(self.clone(), rec.id.clone(), Boot::Restore { live });
            self.agents.lock().unwrap().insert(rec.id, handle);
        }
        Ok(())
    }
}

/// Runs demid until `daemon.shutdown`. One per user: the lock is held for
/// the daemon's whole life, so a second daemon fails at once.
pub fn run(cfg: Config) -> Result<()> {
    // Leave the starting client's session, so closing its terminal doesn't
    // reach the daemon. Fails harmlessly when already a group leader (run
    // by hand from a shell).
    let _ = nix::unistd::setsid();
    demi_shim::private_dir(&cfg.paths.runtime)?;
    private_dirs(&cfg.paths.state)?;
    private_dirs(&cfg.paths.state.join("agents"))?;
    let lockf = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(cfg.paths.lock())
        .map_err(ctx("demid.lock"))?;
    let _lock = Flock::lock(lockf, FlockArg::LockExclusiveNonblock)
        .map_err(|_| "demid is already running".to_owned())?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(ctx("runtime"))?;
    rt.block_on(async move {
        let sock: PathBuf = cfg.paths.socket();
        // A stale socket; safe to remove because we hold the lock.
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).map_err(ctx("bind demid.sock"))?;
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))
            .map_err(ctx("chmod demid.sock"))?;
        let reg = Registry::open(&cfg.paths.db())?;
        let d = Arc::new(Daemon {
            cfg,
            reg,
            bus: broadcast::channel(4096).0,
            agents: Mutex::new(HashMap::new()),
            started: Instant::now(),
        });
        d.reconcile()?;
        eprintln!("demid: ready on {}", sock.display());
        crate::server::serve(d, listener).await;
        Ok(())
    })
}
