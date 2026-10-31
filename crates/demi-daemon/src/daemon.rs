//! demid's shared state, startup and reconcile (DESIGN §4, §5).

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use demi_adapters::driver::Harness;
use demi_protocol::agent::StopReason;
use demi_protocol::agent::{HarnessId, Lifecycle, Role, RunStatus, SpawnSpec, WorkspaceReq};
use demi_protocol::attach::LeaseState;
use demi_protocol::daemon::{Notification, SpawnResult, StopMode};
use demi_protocol::history::{RemoveResult, RemoveWorkspace};
use demi_protocol::ids::AgentId;
use demi_protocol::meta::Origin;
use nix::fcntl::{Flock, FlockArg};
use tokio::net::UnixListener;
use tokio::sync::broadcast;

use crate::admission::{LaunchIntent, Prompt};
use crate::agent::{self, Boot, Handle};
use crate::paths::Paths;
use crate::registry::{AgentRecord, Registry, WorkspaceRecord};
use crate::shim;
use crate::util::{Result, ctx, now, ulid};
use crate::workspace::Jj;

/// DESIGN §4 Resume; `{reason}` and `{time}` are filled in.
pub const RESUME_MESSAGE: &str = "Demi: your previous turn was interrupted ({reason}, {time}); \
this was not a rejection of your last action. Re-check the current state (files, workspace, \
running processes) before repeating any side effect, then continue the task.";

/// M2-05 integration seam: report whether the existing delivery store has
/// any `pending` result whose `parent_id` is `recipient`. Do not add a second
/// delivery table for auto-parking; errors reset the idle baseline (fail closed).
pub trait PendingDeliveryGuard: std::fmt::Debug + Send + Sync {
    fn has_pending(&self, registry: &Registry, recipient: &AgentId) -> Result<bool>;
}

/// Used only while this M2-11 branch has no result-delivery store. When M2-05
/// is integrated, Config must receive a guard backed by its existing rows.
#[derive(Debug, Default)]
pub struct NoPendingDeliveries;

impl PendingDeliveryGuard for NoPendingDeliveries {
    fn has_pending(&self, _registry: &Registry, _recipient: &AgentId) -> Result<bool> {
        Ok(false)
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub paths: Paths,
    /// The command that starts a shim; `demi shim` in the product.
    pub shim: Vec<String>,
    /// The attach helper that runs the interactive harness holding
    /// `shim.lock`: `demi attach-exec`.
    pub exec: Vec<String>,
    /// The harness every agent runs on (only Pi in M1).
    pub harness: Arc<dyn Harness>,
    /// zmx command prefix (DEMI_ZMX_COMMAND, a JSON string array).
    pub zmx: Vec<String>,
    pub jj: Jj,
    pub resume_message: String,
    pub logs: crate::config::Logs,
    pub max_depth: u8,
    pub rate_limit: crate::config::RateLimit,
    pub pi_agent_dir: PathBuf,
    pub profiles: crate::profiles::ProfileStore,
    pub profile_defaults: crate::config::ProfileDefaults,
    pub max_running: u32,
    pub writers_per_repo: u32,
    pub idle_park_minutes: u32,
    pub idle_park_after: Duration,
    pub pending_delivery_guard: Arc<dyn PendingDeliveryGuard>,
}

impl Config {
    /// Paths from the XDG environment. `DEMI_SHIM_COMMAND` and
    /// `DEMI_ZMX_COMMAND` (JSON string arrays) override the commands; the
    /// harness reads its own overrides.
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
        let paths = Paths::from_env()?;
        let harness = demi_adapters::driver::from_env(&HarnessId::Pi, &paths.data)?;
        let settings = crate::config::settings_from_env()?;
        let idle_park_minutes = settings.parking.idle_minutes.get();
        let configured_idle_park_after = Duration::from_secs(u64::from(idle_park_minutes) * 60);
        let idle_park_after = configured_idle_park_after;
        let pi_agent_dir = crate::profiles::agent_dir_from_env()?;
        let profiles = crate::profiles::ProfileStore::new(pi_agent_dir.join("agents"));
        Ok(Config {
            paths,
            shim: argv("DEMI_SHIM_COMMAND", vec![exe.clone(), "shim".into()])?,
            exec: vec![exe, "attach-exec".into()],
            harness,
            zmx: argv("DEMI_ZMX_COMMAND", vec!["zmx".into()])?,
            jj: Jj::default(),
            resume_message: RESUME_MESSAGE.into(),
            logs: settings.logs,
            max_depth: settings.limits.max_depth,
            rate_limit: settings.rate_limit,
            pi_agent_dir,
            profiles,
            profile_defaults: settings.profile_defaults,
            max_running: settings.limits.max_running.get(),
            writers_per_repo: settings.limits.writers_per_repo.get(),
            idle_park_minutes,
            idle_park_after,
            // M2-05 integration must replace this with a guard over its existing delivery rows.
            pending_delivery_guard: Arc::new(NoPendingDeliveries),
        })
    }
}

pub struct Daemon {
    pub cfg: Config,
    pub reg: Registry,
    pub bus: broadcast::Sender<Notification>,
    agents: Mutex<HashMap<AgentId, Handle>>,
    pub(crate) admission: Mutex<()>,
    pub started: Instant,
}

/// Creates `dir` and its parents; the Demi-owned levels are 0700.
pub fn private_dirs(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(ctx("mkdir"))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(ctx("chmod"))
}

impl Daemon {
    pub fn handle(self: &Arc<Self>, id: &AgentId) -> Result<Handle> {
        let mut agents = self.agents.lock().unwrap();
        if let Some(h) = agents.get(id) {
            return Ok(h.clone());
        }
        self.reg
            .agent(id)?
            .ok_or_else(|| format!("unknown agent {id}"))?;
        let h = agent::start(
            self.clone(),
            id.clone(),
            Boot::Restore {
                live: self.rpc_live(id)?,
            },
        );
        agents.insert(id.clone(), h.clone());
        Ok(h)
    }

    /// A live RPC shim holds `shim.lock`; while attached, the interactive
    /// helper holds it instead.
    fn rpc_live(&self, id: &AgentId) -> Result<bool> {
        let attached = self
            .reg
            .lease(id)?
            .is_some_and(|l| l.status.state == LeaseState::Attached);
        Ok(!attached && shim::alive(&self.cfg.paths.agent_dir(id)))
    }

    pub fn existing_handle(&self, id: &AgentId) -> Option<Handle> {
        self.agents.lock().unwrap().get(id).cloned()
    }

    /// Called inside the agent actor, serialized with send/resume/attach.
    pub async fn remove(&self, id: &AgentId, workspace: RemoveWorkspace) -> Result<RemoveResult> {
        let rec = self
            .reg
            .agent(id)?
            .ok_or_else(|| format!("unknown agent {id}"))?;
        if crate::history::protected(self, id)?
            || matches!(
                rec.lifecycle,
                Lifecycle::Starting | Lifecycle::Queued | Lifecycle::Running | Lifecycle::Attached
            )
        {
            return Err("the agent has a live shim or active lease; stop it before removal".into());
        }
        let ws = match &rec.workspace_id {
            Some(ws_id) => self.reg.workspace(ws_id)?,
            None => None,
        };
        // Creation failed before the directory existed: nothing to forget,
        // and nothing to tell the owner to clean up.
        let never_created = ws
            .as_ref()
            .is_some_and(|w| w.state == "failed" && std::fs::symlink_metadata(&w.path).is_err());
        let ws = ws.filter(|_| !never_created);
        if workspace == RemoveWorkspace::Forget && rec.workspace_id.is_some() && !never_created {
            let ws = ws.as_ref().ok_or("workspace metadata missing")?;
            self.forget_workspace(ws, true, Some(id)).await?;
        }
        for launch in self.reg.launches(id)? {
            crate::history::prune_launch(&self.cfg.paths.agent_dir(id), launch.n)?;
        }
        self.reg.remove_agent(id)?;
        self.agents.lock().unwrap().remove(id);
        Ok(RemoveResult {
            workspace_id: rec.workspace_id,
            workspace_path: ws.as_ref().map(|w| w.path.clone()),
            workspace_forgotten: ws
                .as_ref()
                .is_some_and(|w| workspace == RemoveWorkspace::Forget || w.state == "forgotten"),
            jj_workspace: ws.map(|w| w.jj_name),
        })
    }

    /// The one workspace forget (`workspaces.forget`, `agents.remove`).
    /// Refuses while another agent uses the workspace; `Jj::forget`
    /// snapshots first and deletes only a Demi-owned directory under the
    /// workspaces root. A forgotten workspace's leftover directory may still
    /// be deleted.
    pub async fn forget_workspace(
        &self,
        ws: &WorkspaceRecord,
        delete_dir: bool,
        except: Option<&AgentId>,
    ) -> Result<()> {
        let forgotten = ws.state == "forgotten";
        if ws.state != "active" && !(forgotten && delete_dir) {
            return Err(format!("workspace is {}", ws.state));
        }
        let users = self.workspace_users(ws, except)?;
        if !users.is_empty() {
            return Err(format!(
                "workspace is still used by agent(s): {}",
                users.join(", ")
            ));
        }
        let plan = crate::workspace::Plan {
            repo: ws.repo_root.clone(),
            path: ws.path.clone(),
            name: ws.jj_name.clone(),
            base: ws.base.clone(),
        };
        let (jj, root, owned) = (self.cfg.jj.clone(), self.cfg.paths.workspaces(), ws.owned);
        tokio::task::spawn_blocking(move || {
            if forgotten {
                crate::workspace::remove_dir(&root, &plan, owned)
            } else {
                jj.forget(&root, &plan, owned, delete_dir)
            }
        })
        .await
        .map_err(ctx("jj forget task"))?
        .map_err(|e| e.to_string())?;
        self.reg.forget_workspace(&ws.id)
    }

    /// Agents that run in the workspace now or after a restart: members by
    /// id, or by cwd (canonical aliases too). Parked and ended agents don't
    /// block a forget unless a live shim or attach lease remains; a later
    /// resume fails because the workspace is forgotten.
    fn workspace_users(
        &self,
        ws: &WorkspaceRecord,
        except: Option<&AgentId>,
    ) -> Result<Vec<String>> {
        let path = std::fs::canonicalize(&ws.path).ok();
        let mut users = Vec::new();
        for a in self.reg.agents()? {
            if except == Some(&a.id) {
                continue;
            }
            let uses = a.workspace_id.as_ref() == Some(&ws.id)
                || matches!(&a.spec.workspace, Some(demi_protocol::agent::WorkspaceReq::Join { workspace_id }) if workspace_id == &ws.id)
                || a.cwd.starts_with(&ws.path)
                || path.as_ref().is_some_and(|p| {
                    std::fs::canonicalize(&a.cwd).is_ok_and(|cwd| cwd.starts_with(p))
                });
            let ended = matches!(
                a.lifecycle,
                Lifecycle::Parked { .. }
                    | Lifecycle::Exited
                    | Lifecycle::Failed { .. }
                    | Lifecycle::Stopped(_)
            );
            if uses && (!ended || crate::history::protected(self, &a.id)?) {
                users.push(a.name);
            }
        }
        Ok(users)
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
    pub async fn spawn(
        self: &Arc<Self>,
        mut spec: SpawnSpec,
        caller_id: Option<&AgentId>,
    ) -> Result<SpawnResult> {
        // Spawn limits are budgets and remain later scope. MCP selections are
        // parsed and persisted, but M2-09 owns their launch behavior.
        if spec.limits.is_some() {
            return Err("spawn field `limits` is not supported yet (budgets are later)".into());
        }
        // Caller identity is fixed by this connection's successful hello.
        // Never trust parent/origin values supplied in the spawn payload.
        let parent = caller_id
            .map(|id| {
                self.reg
                    .agent(id)?
                    .ok_or_else(|| format!("unknown caller agent {id}"))
            })
            .transpose()?;
        if caller_id.is_some() && spec.role == Role::Director {
            return Err("an agent cannot dispatch another director".into());
        }
        let origin = parent.as_ref().map_or(Origin::Human, |parent| {
            if parent.role == Role::Director {
                Origin::Director
            } else {
                Origin::Agent
            }
        });
        spec.parent_id = caller_id.cloned();
        spec.origin = Some(origin);

        let profile = spec
            .profile
            .as_deref()
            .map(|name| self.cfg.profiles.get(name))
            .transpose()?;
        resolve_profile_fields(
            &mut spec,
            profile.as_ref(),
            parent.as_ref(),
            &self.cfg.profile_defaults,
        )?;
        if let Some(thinking) = spec.thinking.as_deref()
            && !matches!(
                thinking,
                "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
            )
        {
            return Err(format!("unsupported Pi thinking level `{thinking}`"));
        }
        if let Some(tools) = spec.tools.as_deref() {
            crate::profiles::validate_tool_selection(tools)?;
        }

        let harness = self.cfg.harness.id();
        if let Some(h) = spec.harness.as_ref().filter(|h| **h != harness) {
            return Err(format!("harness {h:?} is not supported yet"));
        }
        if !spec.cwd.is_absolute() || !spec.cwd.is_dir() {
            return Err(format!(
                "cwd {} is not an absolute directory",
                spec.cwd.display()
            ));
        }
        let depth = if spec.role == Role::Director {
            0
        } else if let Some(parent_id) = &spec.parent_id {
            self.reg
                .agent(parent_id)?
                .ok_or_else(|| format!("unknown parent {parent_id}"))?
                .depth
                .checked_add(1)
                .ok_or_else(|| "dispatch depth exceeds the supported range".to_owned())?
        } else {
            1
        };
        if depth > self.cfg.max_depth {
            return Err(format!(
                "maximum dispatch depth {} exceeded (requested depth {depth})",
                self.cfg.max_depth
            ));
        }
        let id = AgentId(ulid());
        let name = match &spec.name {
            Some(n) => n.clone(),
            None => self.reg.next_name()?,
        };
        let session_ref = self.cfg.harness.new_session(&id);
        let mut rec = AgentRecord {
            id: id.clone(),
            name: name.clone(),
            role: spec.role,
            parent_id: spec.parent_id.clone(),
            depth,
            harness,
            model: spec.model.clone(),
            cwd: spec.cwd.clone(),
            workspace_id: None,
            session_ref,
            lifecycle: Lifecycle::Queued,
            run_status: RunStatus::Starting,
            last_status_before_interrupt: None,
            usage: None,
            stop_intent: None,
            spec: spec.clone(),
            created_at: now(),
        };
        let repo = self.writer_repo(&rec).await?;
        let intent = LaunchIntent {
            prepare: true,
            prompt: spec.task.map(|text| Prompt {
                text,
                mode: demi_protocol::daemon::SendMode::Auto,
                origin,
            }),
        };
        let _gate = self.admission.lock().unwrap();
        let admitted = self.reg.queue()?.is_empty() && self.capacity(repo.as_deref())?;
        if !admitted && spec.no_queue {
            return Err("capacity limit reached; dispatch refused by no_queue".into());
        }
        if admitted {
            rec.lifecycle = Lifecycle::Starting;
        }
        self.reg
            .insert_scheduled_agent(&rec, repo.as_deref(), (!admitted).then_some(&intent))?;
        if admitted {
            let handle = agent::start(self.clone(), id.clone(), Boot::Launch(intent));
            self.agents.lock().unwrap().insert(id.clone(), handle);
        }
        self.publish_row(&id);
        Ok(SpawnResult { id, name })
    }

    /// Startup: live shims are reattached and replayed; dead ones leave
    /// their agent `exited` (an exit file exists) or `interrupted`. Nothing
    /// is resumed.
    async fn reconcile(self: &Arc<Self>) -> Result<()> {
        for rec in self.reg.agents()? {
            // Seed writer keys for rows from pre-queue versions, without
            // enqueueing or resuming interrupted work.
            if matches!(
                rec.lifecycle,
                Lifecycle::Starting | Lifecycle::Running | Lifecycle::Attached
            ) && self.reg.admission_repo(&rec.id)?.is_none()
                && let Some(repo) = self.writer_repo(&rec).await?
            {
                self.reg.remember_repo(&rec.id, &repo)?;
            }
            let dir = self.cfg.paths.agent_dir(&rec.id);
            // Any agent whose shim still runs is reattached, whatever the
            // registry says: a live harness is never left unread.
            let live = self.rpc_live(&rec.id)?;
            let launch = self.reg.latest_launch(&rec.id)?;
            let attached = self.reg.lease(&rec.id)?.is_some_and(|l| l.active());
            if attached {
                // The actor reconciles the persisted lease before accepting writers.
            } else if live {
                if rec.lifecycle != Lifecycle::Running {
                    self.reg.set_lifecycle(&rec.id, &Lifecycle::Running)?;
                }
            } else if matches!(rec.lifecycle, Lifecycle::Starting | Lifecycle::Running) {
                let l = if launch.is_none() {
                    // demid stopped while preparing the workspace or launch.
                    if let Some(ws) = &rec.workspace_id
                        && self
                            .reg
                            .workspace(ws)?
                            .is_some_and(|w| w.state == "creating")
                    {
                        self.reg.set_workspace_state(ws, "failed")?;
                    }
                    // No harness ever ran, so no turn is starting.
                    self.reg.set_status(&rec.id, RunStatus::Idle)?;
                    Lifecycle::Failed {
                        message: "demid stopped before the agent started".into(),
                    }
                } else {
                    let n = launch.as_ref().map_or(0, |l| l.n);
                    let exit_file = dir.join(format!("exit.{n}.json"));
                    let exited = exit_file.exists();
                    let info = std::fs::read_to_string(&exit_file)
                        .ok()
                        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
                    if let Some(info) = &info {
                        self.reg.set_launch_exit(&rec.id, n, info)?;
                    }
                    match (exited, rec.stop_intent.as_ref()) {
                        (true, Some(intent)) if intent.mode == StopMode::Park => {
                            Lifecycle::Parked {
                                auto: intent.auto_park.clone(),
                            }
                        }
                        (true, Some(intent)) if intent.mode == StopMode::Kill => {
                            Lifecycle::Stopped(StopReason::User)
                        }
                        _ => match crash_reason(&dir, n, info.as_ref()) {
                            None => Lifecycle::Exited,
                            reason => {
                                self.reg.set_last_status_before_interrupt(
                                    &rec.id,
                                    Some(rec.run_status),
                                )?;
                                Lifecycle::Interrupted { reason }
                            }
                        },
                    }
                };
                self.reg.set_stop_intent(&rec.id, None)?;
                self.reg.set_lifecycle(&rec.id, &l)?;
            }
            if live || attached {
                let handle = agent::start(self.clone(), rec.id.clone(), Boot::Restore { live });
                self.agents.lock().unwrap().insert(rec.id, handle);
            } else {
                self.reg.expire_requests(&rec.id)?;
            }
        }
        Ok(())
    }
}

fn resolve_profile_fields(
    spec: &mut SpawnSpec,
    profile: Option<&crate::profiles::LoadedProfile>,
    parent: Option<&AgentRecord>,
    config: &crate::config::ProfileDefaults,
) -> Result<()> {
    let summary = profile.map(|profile| &profile.summary);
    if spec.model.is_none() {
        spec.model = summary
            .and_then(|profile| profile.model.clone())
            .or_else(|| parent.and_then(|record| record.spec.model.clone()))
            .or_else(|| config.model.clone());
    }
    if spec.thinking.is_none() {
        spec.thinking = summary
            .and_then(|profile| profile.thinking.clone())
            .or_else(|| parent.and_then(|record| record.spec.thinking.clone()))
            .or_else(|| config.thinking.clone());
    }
    if spec.tools.is_none() {
        spec.tools = summary
            .and_then(|profile| profile.tools.as_ref().map(|tools| tools.join(",")))
            .or_else(|| parent.and_then(|record| record.spec.tools.clone()))
            .or_else(|| config.tools.as_ref().map(|tools| tools.join(",")));
    }
    if spec.harness.is_none() {
        spec.harness = summary
            .and_then(|profile| profile.harness.clone())
            .or_else(|| {
                parent.map(|record| {
                    record
                        .spec
                        .harness
                        .clone()
                        .unwrap_or_else(|| record.harness.clone())
                })
            })
            .or_else(|| config.harness.clone());
    }
    if spec.workspace.is_none() {
        spec.workspace = summary
            .and_then(|profile| profile.workspace)
            .map(|workspace| workspace_request(workspace, parent))
            .or_else(|| parent.and_then(|record| record.spec.workspace.clone()))
            .or_else(|| {
                config
                    .workspace
                    .map(|workspace| workspace_request(workspace, parent))
            });
    }
    if spec.mcp.is_none() {
        spec.mcp = summary
            .and_then(|profile| profile.mcp.clone())
            .or_else(|| parent.and_then(|record| record.spec.mcp.clone()))
            .or_else(|| config.mcp.clone())
            .or(Some(demi_protocol::agent::McpSel::Inherit));
    }
    Ok(())
}

fn workspace_request(
    workspace: demi_protocol::profile::ProfileWorkspace,
    parent: Option<&AgentRecord>,
) -> WorkspaceReq {
    use demi_protocol::profile::ProfileWorkspace;
    match workspace {
        ProfileWorkspace::Isolated => WorkspaceReq::Isolated { base: None },
        ProfileWorkspace::Shared => WorkspaceReq::Shared,
        ProfileWorkspace::Inherit => parent
            .and_then(|record| record.workspace_id.clone())
            .map_or(WorkspaceReq::Shared, |workspace_id| WorkspaceReq::Join {
                workspace_id,
            }),
    }
}

/// Lines of the harness's stderr kept in an interrupted agent's reason.
const STDERR_TAIL: usize = 20;

/// Why launch `n` ended abnormally: its exit code or signal (or a missing
/// exit record) plus the tail of `stderr.<n>.log`. None for a clean exit.
pub(crate) fn crash_reason(
    agent_dir: &Path,
    n: u32,
    exit: Option<&serde_json::Value>,
) -> Option<String> {
    let head = match exit {
        None => "the shim ended without recording the harness's exit".to_owned(),
        Some(e) => match (e["code"].as_i64(), e["signal"].as_str()) {
            (Some(0), _) => return None,
            (Some(code), _) => format!("exit code {code}"),
            (None, Some(sig)) => format!("killed by {sig}"),
            (None, None) => format!("ended abnormally: {e}"),
        },
    };
    // Read at most 16 KiB, not the whole log (which may be arbitrarily large).
    let stderr = (|| -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(agent_dir.join(format!("stderr.{n}.log")))?;
        let start = file.metadata()?.len().saturating_sub(16 << 10);
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        file.take(16 << 10).read_to_end(&mut tail)?;
        Ok(tail)
    })()
    .unwrap_or_default();
    let stderr = String::from_utf8_lossy(&stderr);
    let lines: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(STDERR_TAIL)..].join("\n");
    Some(if tail.is_empty() {
        head
    } else {
        format!("{head}\n{tail}")
    })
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
            admission: Mutex::new(()),
            started: Instant::now(),
        });
        d.reconcile().await?;
        // Queued intents are explicit pending requests, not interrupted turns.
        d.drain_queue();
        // Retention is metadata-driven and never reads finished logs. Sweep
        // once on startup, then hourly; protect every live shim/active lease.
        let maintenance = d.clone();
        tokio::spawn(async move {
            loop {
                let d = maintenance.clone();
                if let Err(e) =
                    tokio::task::spawn_blocking(move || crate::history::sweep(&d, now()))
                        .await
                        .unwrap_or_else(|e| Err(e.to_string()))
                {
                    eprintln!("demid: retention: {e}");
                }
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            }
        });
        eprintln!("demid: ready on {}", sock.display());
        crate::server::serve(d, listener).await;
        Ok(())
    })
}

#[cfg(test)]
mod crash_tests {
    use super::crash_reason;
    use serde_json::json;

    #[test]
    fn a_clean_exit_is_no_crash_and_a_crash_keeps_its_stderr_tail() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(crash_reason(dir.path(), 1, Some(&json!({"code": 0}))), None);
        assert_eq!(
            crash_reason(dir.path(), 1, Some(&json!({"code": 2}))).as_deref(),
            Some("exit code 2")
        );
        let lines: Vec<String> = (0..25).map(|n| format!("line {n}")).collect();
        std::fs::write(dir.path().join("stderr.1.log"), lines.join("\n\n")).unwrap();
        let reason = crash_reason(
            dir.path(),
            1,
            Some(&json!({"code": null, "signal": "SIGSEGV"})),
        )
        .unwrap();
        assert_eq!(
            reason,
            format!("killed by SIGSEGV\n{}", lines[5..].join("\n"))
        );
        assert!(
            crash_reason(dir.path(), 1, None)
                .unwrap()
                .starts_with("the shim ended without")
        );
        std::fs::write(dir.path().join("stderr.1.log"), "x".repeat(1 << 20)).unwrap();
        let reason = crash_reason(dir.path(), 1, Some(&json!({"code": 1}))).unwrap();
        assert_eq!(reason.len(), "exit code 1\n".len() + (16 << 10));
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;
    use demi_adapters::driver::{Driver, Launch};
    use demi_protocol::agent::SessionRef;
    use demi_protocol::ids::Timestamp;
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

    fn daemon(dir: &Path) -> Arc<Daemon> {
        let paths = Paths {
            runtime: dir.join("runtime"),
            state: dir.join("state"),
            data: dir.join("data"),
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
                resume_message: RESUME_MESSAGE.into(),
                logs: crate::config::Logs::default(),
                max_depth: crate::config::Limits::default().max_depth,
                rate_limit: crate::config::RateLimit::default(),
                pi_agent_dir: dir.join("pi-agent"),
                profiles: crate::profiles::ProfileStore::new(dir.join("pi-agent/agents")),
                profile_defaults: crate::config::ProfileDefaults::default(),
                max_running: 8,
                writers_per_repo: 3,
                idle_park_minutes: 20,
                idle_park_after: Duration::from_secs(20 * 60),
                // Unit fixtures have no result-delivery store.
                pending_delivery_guard: Arc::new(NoPendingDeliveries),
            },
            bus: broadcast::channel(16).0,
            agents: Mutex::new(HashMap::new()),
            admission: Mutex::new(()),
            started: Instant::now(),
        })
    }

    fn record(id: AgentId) -> AgentRecord {
        let spec: SpawnSpec =
            serde_json::from_value(json!({"role":"worker","cwd":"/unused"})).unwrap();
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

    #[tokio::test]
    async fn spawn_budgets_remain_rejected_without_recording_an_agent() {
        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        let spec = serde_json::from_value(json!({
            "role": "worker", "cwd": temp.path(), "task": "t", "limits": {"maxTurns": 3}
        }))
        .unwrap();
        let error = d.spawn(spec, None).await.unwrap_err();
        assert!(
            error.contains("`limits`") && error.contains("budgets are later"),
            "{error}"
        );
        assert!(d.reg.agents().unwrap().is_empty(), "nothing was recorded");
    }

    #[test]
    fn profile_fields_resolve_dispatch_then_profile_then_parent_then_config() {
        use demi_protocol::agent::McpSel;
        use demi_protocol::profile::ProfileWorkspace;

        let mut parent = record(AgentId("DIRECTOR".into()));
        parent.role = Role::Director;
        parent.workspace_id = Some(demi_protocol::ids::WorkspaceId("parent-ws".into()));
        parent.spec.model = Some("provider/director-model".into());
        parent.spec.thinking = Some("medium".into());
        parent.spec.tools = Some("read,bash".into());
        parent.spec.mcp = Some(McpSel::Inherit);
        parent.spec.workspace = Some(WorkspaceReq::Shared);

        let profile = crate::profiles::parse_profile(
            Path::new("worker.md"),
            "---\nname: worker\nmodel: provider/profile-model\nthinking: high\ntools: [read, edit]\nharness: pi\nworkspace: inherit\nmcp: [linear]\n---\nprofile prompt",
        )
        .unwrap();
        let mut explicit: SpawnSpec = serde_json::from_value(
            json!({"role":"worker", "cwd":"/repo", "model":"provider/dispatch-model"}),
        )
        .unwrap();
        resolve_profile_fields(
            &mut explicit,
            Some(&profile),
            Some(&parent),
            &crate::config::ProfileDefaults::default(),
        )
        .unwrap();
        assert_eq!(explicit.model.as_deref(), Some("provider/dispatch-model"));
        assert_eq!(explicit.thinking.as_deref(), Some("high"));
        assert_eq!(explicit.tools.as_deref(), Some("read,edit"));
        assert_eq!(explicit.harness, Some(HarnessId::Pi));
        assert_eq!(
            explicit.workspace,
            Some(WorkspaceReq::Join {
                workspace_id: demi_protocol::ids::WorkspaceId("parent-ws".into())
            })
        );
        assert_eq!(explicit.mcp, Some(McpSel::Names(vec!["linear".into()])));

        let mut inherited: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_profile_fields(
            &mut inherited,
            None,
            Some(&parent),
            &crate::config::ProfileDefaults::default(),
        )
        .unwrap();
        assert_eq!(inherited.model.as_deref(), Some("provider/director-model"));
        assert_eq!(inherited.thinking.as_deref(), Some("medium"));
        assert_eq!(inherited.tools.as_deref(), Some("read,bash"));
        assert_eq!(inherited.harness, Some(HarnessId::Pi));
        assert_eq!(inherited.workspace, Some(WorkspaceReq::Shared));
        assert_eq!(inherited.mcp, Some(McpSel::Inherit));

        let defaults = crate::config::ProfileDefaults {
            model: Some("provider/config-model".into()),
            thinking: Some("low".into()),
            tools: Some(vec!["read".into(), "grep".into()]),
            harness: Some(HarnessId::Pi),
            workspace: Some(ProfileWorkspace::Isolated),
            mcp: Some(McpSel::None),
        };
        let mut configured: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_profile_fields(&mut configured, None, None, &defaults).unwrap();
        assert_eq!(configured.model.as_deref(), Some("provider/config-model"));
        assert_eq!(configured.thinking.as_deref(), Some("low"));
        assert_eq!(configured.tools.as_deref(), Some("read,grep"));
        assert_eq!(configured.harness, Some(HarnessId::Pi));
        assert_eq!(
            configured.workspace,
            Some(WorkspaceReq::Isolated { base: None })
        );
        assert_eq!(configured.mcp, Some(McpSel::None));
    }

    #[tokio::test]
    async fn finished_launches_create_no_replay_tasks_or_resident_history() {
        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        let rec = record(AgentId("H".into()));
        d.reg.insert_agent(&rec).unwrap();
        for n in 1..=3 {
            d.reg.insert_launch(&rec.id, n).unwrap();
            d.reg
                .set_launch_exit(&rec.id, n, &json!({"code":0,"at":now().0 / 1000}))
                .unwrap();
        }
        // Old code would attempt to read this directory as a log and fail.
        std::fs::create_dir_all(d.cfg.paths.agent_dir(&rec.id).join("events.1.log")).unwrap();
        d.reconcile().await.unwrap();
        assert!(
            d.agents.lock().unwrap().is_empty(),
            "no dormant actors/rings/transcripts"
        );
        assert_eq!(
            Arc::strong_count(&d),
            1,
            "no background replay tasks own the daemon"
        );
        assert!(
            d.reg
                .agents()
                .unwrap()
                .iter()
                .all(|a| matches!(a.lifecycle, Lifecycle::Parked { .. }))
        );
    }

    #[tokio::test]
    async fn removal_never_deletes_a_workspace_outside_the_owned_root() {
        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        let mut rec = record(AgentId("OUTSIDE".into()));
        let ws_id = demi_protocol::ids::WorkspaceId("outside".into());
        rec.workspace_id = Some(ws_id.clone());
        let outside = temp.path().join("user-workspace");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(d.cfg.paths.workspaces()).unwrap();
        d.reg.insert_agent(&rec).unwrap();
        d.reg
            .insert_workspace(&crate::registry::WorkspaceRecord {
                id: ws_id,
                repo_root: outside.clone(),
                path: outside.clone(),
                jj_name: "user-workspace".into(),
                base: "trunk()".into(),
                base_commit: None,
                colocated: None,
                owned: true,
                state: "active".into(),
            })
            .unwrap();
        assert!(
            d.remove(&rec.id, RemoveWorkspace::Forget)
                .await
                .unwrap_err()
                .contains("not a Demi-created workspace")
        );
        assert!(outside.is_dir());
        assert!(d.reg.agent(&rec.id).unwrap().is_some());
        d.remove(&rec.id, RemoveWorkspace::Keep).await.unwrap();
        assert!(outside.is_dir());
    }

    #[tokio::test]
    async fn removal_and_retention_refuse_active_leases_and_live_shim_locks() {
        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        let rec = record(AgentId("LEASE".into()));
        d.reg.insert_agent(&rec).unwrap();
        let mut lease = crate::attach::Lease::new(&d.cfg, &rec, false);
        d.reg.save_lease(&rec.id, &lease).unwrap();
        assert!(d.remove(&rec.id, RemoveWorkspace::Keep).await.is_err());
        let dir = d.cfg.paths.agent_dir(&rec.id);
        std::fs::create_dir_all(&dir).unwrap();
        d.reg.insert_launch(&rec.id, 1).unwrap();
        d.reg
            .set_launch_exit(&rec.id, 1, &json!({"code":0,"at":1}))
            .unwrap();
        std::fs::write(dir.join("events.1.log"), "protected").unwrap();
        crate::history::sweep(&d, now()).unwrap();
        assert!(dir.join("events.1.log").exists());
        lease.status.state = demi_protocol::attach::LeaseState::Completed;
        d.reg.save_lease(&rec.id, &lease).unwrap();
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("shim.lock"))
            .unwrap();
        let held = Flock::lock(file, FlockArg::LockExclusiveNonblock).unwrap();
        assert!(d.remove(&rec.id, RemoveWorkspace::Keep).await.is_err());
        crate::history::sweep(&d, now()).unwrap();
        assert!(dir.join("events.1.log").exists());
        drop(held);
        // Default is 30 days, measured against the recorded exit, not mtime.
        crate::history::sweep(&d, Timestamp(30 * 86_400_000)).unwrap();
        assert!(dir.join("events.1.log").exists());
        crate::history::sweep(&d, Timestamp(30 * 86_400_000 + 1000)).unwrap();
        assert!(!dir.join("events.1.log").exists());
        assert!(dir.join("shim.lock").exists());
    }
}
