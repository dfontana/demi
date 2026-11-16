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
use demi_protocol::ids::{AgentId, WorkspaceId};
use demi_protocol::meta::Origin;
use nix::fcntl::{Flock, FlockArg};
use tokio::net::UnixListener;
use tokio::sync::{Mutex as AsyncMutex, broadcast, oneshot};

use crate::admission::{LaunchIntent, Prompt};
use crate::agent::{self, Boot, Handle};
use crate::paths::Paths;
use crate::registry::{AgentRecord, Registry, WorkspaceRecord};
use crate::shim;
use crate::util::{Result, ctx, now, ulid};
use crate::workspace::Jj;

/// How often demid re-checks the admission queue on its own.
const QUEUE_RECHECK: Duration = Duration::from_secs(2);

/// DESIGN §4 Resume; `{reason}` and `{time}` are filled in.
pub const RESUME_MESSAGE: &str = "Demi: your previous turn was interrupted ({reason}, {time}); \
this was not a rejection of your last action. Re-check the current state (files, workspace, \
running processes) before repeating any side effect, then continue the task.";

/// Pending recipient work blocks idle parking; registry errors fail closed.
pub trait PendingDeliveryGuard: std::fmt::Debug + Send + Sync {
    fn has_pending(&self, registry: &Registry, recipient: &AgentId) -> Result<bool>;
}

/// Reads the existing M2-05 result and M2-07 request-route stores, including
/// reserved but not yet acknowledged batches. No parallel delivery state.
#[derive(Debug, Default)]
pub struct RegistryPendingDeliveries;

impl PendingDeliveryGuard for RegistryPendingDeliveries {
    fn has_pending(&self, registry: &Registry, recipient: &AgentId) -> Result<bool> {
        Ok(registry
            .pending_deliveries()?
            .iter()
            .any(|delivery| delivery.parent_id.as_ref() == Some(recipient))
            || registry
                .pending_request_routes()?
                .iter()
                .any(|(parent, _)| parent == recipient))
    }
}

/// What a workspace forget did beyond forgetting it.
#[derive(Debug, Default)]
pub struct Forgot {
    /// A stale workspace's unsaved edits, kept in a separate commit.
    pub kept_edits: Option<demi_protocol::workspace::KeptEdits>,
    /// Why the cache directory could not be deleted (the forget stands).
    pub cache_warning: Option<String>,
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
    /// `[limits]`, reloaded from config.toml when it changes (§11 Limits).
    /// `max_depth: None` means no depth limit (the default).
    pub limits: Arc<crate::config::LiveLimits>,
    pub rate_limit: crate::config::RateLimit,
    pub notify: demi_protocol::daemon::NotificationSettings,
    pub ntfy: Option<crate::config::Ntfy>,
    pub desktop_notify_command: Vec<String>,
    pub pi_agent_dir: PathBuf,
    pub defaults: crate::config::Defaults,
    /// `[launch] env` and `[repos."<path>"] env` (DESIGN §10). Read at
    /// start; not reloaded like `limits`.
    pub launch_env: crate::config::LaunchEnv,
    /// `[director]` (DESIGN §10). Read at start, like `launch_env`.
    pub director: crate::config::Director,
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
        let limits = Arc::new(crate::config::LiveLimits::watching(
            crate::config::config_path()?,
            settings.limits.clone(),
        ));
        let idle_park_minutes = settings.parking.idle_minutes.get();
        let configured_idle_park_after = Duration::from_secs(u64::from(idle_park_minutes) * 60);
        let idle_park_after = configured_idle_park_after;
        let pi_agent_dir = crate::pi_agent_dir::agent_dir_from_env()?;
        Ok(Config {
            paths,
            shim: argv("DEMI_SHIM_COMMAND", vec![exe.clone(), "shim".into()])?,
            exec: vec![exe.clone(), "attach-exec".into()],
            harness,
            zmx: argv("DEMI_ZMX_COMMAND", vec!["zmx".into()])?,
            jj: Jj::default(),
            resume_message: RESUME_MESSAGE.into(),
            logs: settings.logs,
            limits,
            rate_limit: settings.rate_limit,
            notify: settings.notify,
            ntfy: settings.ntfy,
            desktop_notify_command: vec![exe, "__notify".into()],
            pi_agent_dir,
            defaults: settings.defaults,
            launch_env: settings.launch_env,
            director: settings.director,
            idle_park_minutes,
            idle_park_after,
            pending_delivery_guard: Arc::new(RegistryPendingDeliveries),
        })
    }
}

pub struct Daemon {
    pub cfg: Config,
    pub reg: Registry,
    pub bus: broadcast::Sender<Notification>,
    pub notifications: crate::notifications::NotificationService,
    pub(crate) push: Arc<crate::push::PushService>,
    agents: Mutex<HashMap<AgentId, Handle>>,
    pub(crate) admission: Mutex<()>,
    /// Serializes global director ensure/replace operations in one daemon.
    director_lock: AsyncMutex<()>,
    /// Per repository (canonical owning store root, shared by all of its
    /// workspaces): serializes Demi's workspace naming
    /// and `jj workspace add`, and its update-stale with the head queries
    /// that attribute a kept commit (M3-02/03).
    repo_locks: Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>,
    pub started: Instant,
    pub deliveries: crate::delivery::Router,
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
    pub(crate) fn rpc_live(&self, id: &AgentId) -> Result<bool> {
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
        if rec.role == Role::Director {
            return Err("the global director cannot be removed; use `demi director new` to preserve its history".into());
        }
        if crate::history::protected(self, id)?
            || matches!(
                rec.lifecycle,
                Lifecycle::Starting | Lifecycle::Queued | Lifecycle::Running | Lifecycle::Attached
            )
        {
            return Err("the agent has a live shim or active lease; stop it before removal".into());
        }
        // Its children report to it: removing it would orphan them.
        let children: Vec<String> = self
            .reg
            .agents()?
            .into_iter()
            .filter(|a| a.parent_id.as_ref() == Some(id))
            .map(|a| a.name)
            .collect();
        if !children.is_empty() {
            return Err(format!(
                "the agent still has children ({}); remove them first",
                children.join(", ")
            ));
        }
        let ws = match &rec.workspace_id {
            Some(ws_id) => self.reg.workspace(ws_id)?,
            None => None,
        };
        // Creation failed before the directory existed: nothing to forget,
        // and nothing to tell the owner to clean up.
        let never_created = ws.as_ref().is_some_and(|w| {
            w.state == "failed"
                && std::fs::symlink_metadata(&w.path)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        });
        let ws = ws.filter(|_| !never_created);
        let mut forgot = Forgot::default();
        if workspace == RemoveWorkspace::Forget && rec.workspace_id.is_some() && !never_created {
            let ws = ws.as_ref().ok_or("workspace metadata missing")?;
            forgot = self.forget_workspace(ws, true, Some(id)).await?;
            if let Some(warning) = &forgot.cache_warning {
                // Removing the agent now would orphan the cache. Keep the
                // row so the same removal can finish once the cause is fixed;
                // the retry won't see the kept edits again, so name them now.
                let kept = forgot.kept_edits.as_ref().map_or(String::new(), |k| {
                    format!(
                        "; the stale workspace's unsaved edits ({}) were kept in commit {}",
                        k.files.join(", "),
                        k.commit
                    )
                });
                return Err(format!(
                    "{warning}; agent kept; retry the removal after fixing it{kept}"
                ));
            }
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
            kept_edits: forgot.kept_edits,
            cache_warning: forgot.cache_warning,
        })
    }

    /// The one workspace forget (`workspaces.forget`, `agents.remove`).
    /// The cache directory's delete is best effort: a failure is logged and
    /// returned as `cache_warning`, never failing the forget.
    /// Refuses while another agent uses the workspace. Removing one agent
    /// (`except`) also refuses while a parked or ended agent uses it, since
    /// that agent could still be resumed there; a workspace-wide forget is
    /// the owner's explicit choice to strand them. `Jj::forget` snapshots
    /// first and deletes only a Demi-owned directory under the workspaces
    /// root; a forgotten workspace's leftover directory may still be deleted.
    /// Deleting the directory also deletes the workspace's cache directory
    /// (`cache/ws/<id>`); without `delete_dir` both are kept.
    pub async fn forget_workspace(
        &self,
        ws: &WorkspaceRecord,
        delete_dir: bool,
        except: Option<&AgentId>,
    ) -> Result<Forgot> {
        let forgotten = ws.state == "forgotten";
        if ws.state != "active" && !(forgotten && delete_dir) {
            return Err(format!("workspace is {}", ws.state));
        }
        let users = self.workspace_users(ws, except, except.is_some())?;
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
        let (caches, ws_id) = (self.cfg.paths.workspace_caches(), ws.id.0.clone());
        // A stale workspace's forget may run update-stale.
        let _repo_lock = self.repo_lock(&ws.repo_root).await;
        let kept = tokio::task::spawn_blocking(move || jj.forget(&root, &plan, owned, delete_dir))
            .await
            .map_err(ctx("jj forget task"))?
            .map_err(|e| e.to_string())?;
        // jj has forgotten it: record that before the best-effort cache
        // delete, so a cache failure can't leave the workspace shown active.
        self.reg.forget_workspace(&ws.id)?;
        // The workspace's cache directory goes with its directory.
        let cache_warning = if delete_dir {
            tokio::task::spawn_blocking(move || {
                crate::workspace::remove_cache_dir(&caches, &ws_id, owned)
            })
            .await
            .map_err(ctx("cache delete task"))?
            .err()
            .map(|e| {
                let msg = format!("cache directory not deleted: {e}");
                eprintln!("demid: workspace {}: {msg}", ws.id);
                msg
            })
        } else {
            None
        };
        Ok(Forgot {
            kept_edits: kept.map(Into::into),
            cache_warning,
        })
    }

    /// Agents that run in the workspace now or after a restart: members by
    /// id, or by cwd (canonical aliases too). Unless `include_dormant`,
    /// parked and ended agents don't count while no live shim or attach
    /// lease remains; a later resume fails because the workspace is gone.
    pub(crate) fn workspace_users(
        &self,
        ws: &WorkspaceRecord,
        except: Option<&AgentId>,
        include_dormant: bool,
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
            if uses && (include_dormant || !ended || crate::history::protected(self, &a.id)?) {
                users.push(a.name);
            }
        }
        Ok(users)
    }

    /// Holds this repository's workspace lock (see `repo_locks`). `dir` is
    /// any workspace of the repository: the key is the owning store's root,
    /// shared by all of its workspaces.
    pub async fn repo_lock(&self, dir: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        let (jj, d) = (self.cfg.jj.clone(), dir.to_owned());
        let key = tokio::task::spawn_blocking(move || jj.canonical_repo_root(&d).ok())
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned()));
        let lock = self
            .repo_locks
            .lock()
            .unwrap()
            .entry(key)
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    /// A jj command in the workspace reported it stale: show it on every
    /// row using it.
    pub fn mark_workspace_stale(&self, id: &WorkspaceId) {
        if self.reg.set_workspace_stale(id, true) {
            self.publish_workspace_rows(id);
        }
    }

    fn publish_workspace_rows(&self, id: &WorkspaceId) {
        if let Ok(agents) = self.reg.agents() {
            for a in agents
                .iter()
                .filter(|a| a.workspace_id.as_ref() == Some(id))
            {
                self.publish_row(&a.id);
            }
        }
    }

    pub(crate) fn notification_actor_restored(&self, id: &AgentId) -> bool {
        self.existing_handle(id)
            .is_none_or(|handle| handle.notification_restored())
    }

    pub(crate) fn notifications_restored(&self) -> bool {
        self.agents
            .lock()
            .unwrap()
            .values()
            .all(Handle::notification_restored)
    }

    pub fn publish_row(&self, id: &AgentId) {
        self.publish_replayed_row(id);
        self.push.check(self, Instant::now());
    }

    pub(crate) fn publish_replayed_row(&self, id: &AgentId) {
        if let Ok(Some(rec)) = self.reg.agent(id)
            && let Ok(row) = self.reg.row(&rec)
        {
            let _ = self.bus.send(Notification::Row(row));
        }
    }

    /// Ensure the single global director exists. Concurrent TUI startups
    /// serialize here and all receive the same agent.
    pub async fn ensure_director(self: &Arc<Self>) -> Result<SpawnResult> {
        let _guard = self.director_lock.lock().await;
        let directors: Vec<_> = self
            .reg
            .agents()?
            .into_iter()
            .filter(|agent| agent.role == Role::Director)
            .collect();
        match directors.as_slice() {
            [director] => Ok(SpawnResult {
                id: director.id.clone(),
                name: director.name.clone(),
            }),
            [] => self.spawn_director(None).await,
            _ => Err("multiple global directors exist; refusing to create another".into()),
        }
    }

    /// Start a fresh director session. Children are reassigned by the registry
    /// transaction while the retired director's row and harness session remain.
    pub async fn new_director(self: &Arc<Self>) -> Result<SpawnResult> {
        let _guard = self.director_lock.lock().await;
        let directors: Vec<_> = self
            .reg
            .agents()?
            .into_iter()
            .filter(|agent| agent.role == Role::Director)
            .collect();
        match directors.as_slice() {
            [] => self.spawn_director(None).await,
            [director] => {
                // Check before stopping the old session: an occupied name
                // must not interrupt a usable director.
                self.check_director_name(Some(&director.id))?;
                self.retire_director(&director.id).await?;
                let spawned = self.spawn_director(Some(&director.id)).await?;
                for agent in self.reg.agents()? {
                    if agent.id == director.id || agent.parent_id.as_ref() == Some(&spawned.id) {
                        self.publish_row(&agent.id);
                    }
                }
                Ok(spawned)
            }
            _ => Err(
                "multiple global directors exist; refusing to replace an ambiguous director".into(),
            ),
        }
    }

    async fn retire_director(self: &Arc<Self>, id: &AgentId) -> Result<()> {
        let handle = self.handle(id)?;
        let (reply, result) = oneshot::channel();
        handle
            .tx
            .send(agent::Cmd::RetireDirector { reply })
            .map_err(|_| "director task ended".to_owned())?;
        result.await.map_err(|_| "director task ended".to_owned())?
    }

    fn check_director_name(&self, replacing: Option<&AgentId>) -> Result<()> {
        let name = self.cfg.director.name.as_deref().unwrap_or("director");
        if let Some(other) = self
            .reg
            .agents()?
            .into_iter()
            .find(|a| a.name == name && Some(&a.id) != replacing)
        {
            return Err(format!(
                "director name {name:?} is already used by agent {}; choose another [director].name or remove that agent first",
                other.id,
            ));
        }
        Ok(())
    }

    async fn spawn_director(self: &Arc<Self>, replacing: Option<&AgentId>) -> Result<SpawnResult> {
        self.check_director_name(replacing)?;
        let cwd = self.cfg.paths.data.join("director");
        private_dirs(&cwd)?;
        let spec = SpawnSpec {
            task: None,
            name: Some(
                self.cfg
                    .director
                    .name
                    .as_deref()
                    .unwrap_or("director")
                    .into(),
            ),
            role: Role::Director,
            parent_id: None,
            origin: None,
            harness: None,
            model: None,
            thinking: None,
            tools: None,
            cwd,
            workspace: Some(WorkspaceReq::Shared),
            mcp: None,
            env: Default::default(),
            limits: None,
            no_queue: false,
        };
        self.spawn_internal(spec, None, true, Some(AgentId(ulid())), replacing.cloned())
            .await
    }

    /// `cwd`'s place in workspace `ws` when `cwd` lies in `ws` or in another
    /// workspace of the same jj repository: the same relative path under
    /// `ws.path`, or `ws.path` itself when that subdirectory does not exist
    /// there. `None` for a cwd in another repository or in none.
    async fn same_repo_place(&self, cwd: &Path, ws: &WorkspaceRecord) -> Option<PathBuf> {
        if crate::util::path_within(cwd, &ws.path) {
            return Some(cwd.to_owned());
        }
        let (jj, cwd, ws_path, ws_repo) = (
            self.cfg.jj.clone(),
            cwd.to_owned(),
            ws.path.clone(),
            ws.repo_root.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let mine = jj.canonical_repo_root(&cwd).ok()?;
            let theirs = jj
                .canonical_repo_root(&ws_path)
                .or_else(|_| jj.canonical_repo_root(&ws_repo))
                .ok()?;
            if mine != theirs {
                return None;
            }
            let root = jj.repo_root(&cwd).ok()?;
            let mapped = crate::util::relative_within(&cwd, &root)
                .map_or_else(|| ws_path.clone(), |rel| ws_path.join(rel));
            Some(if mapped.is_dir() { mapped } else { ws_path })
        })
        .await
        .ok()
        .flatten()
    }

    /// Writes the agent row, then hands off to its actor, which prepares the
    /// workspace and launches. Returns at once (lifecycle `starting`).
    pub async fn spawn(
        self: &Arc<Self>,
        spec: SpawnSpec,
        caller_id: Option<&AgentId>,
    ) -> Result<SpawnResult> {
        self.spawn_internal(spec, caller_id, false, None, None)
            .await
    }

    async fn spawn_internal(
        self: &Arc<Self>,
        mut spec: SpawnSpec,
        caller_id: Option<&AgentId>,
        allow_director: bool,
        id: Option<AgentId>,
        replacing: Option<AgentId>,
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
        if spec.role == Role::Director && !allow_director {
            return Err("the global director is managed by `demi` and `demi director new`".into());
        }
        if allow_director && spec.role != Role::Director {
            return Err("internal director spawn requires Role::Director".into());
        }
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

        // Stored as written but without `.`/`..` noise (`…/sub/../..`).
        spec.cwd = crate::util::lexical_normalize(&spec.cwd);
        // A worker's child joins the parent's workspace when its cwd is in
        // the same jj repository (any of its workspaces, the main checkout
        // included): the cwd's place inside its own workspace maps onto the
        // parent's. A cwd in another repository, or in none, takes the
        // ordinary default instead of silently running in the parent's.
        if spec.workspace.is_none()
            && let Some(p) = parent.as_ref().filter(|p| p.role != Role::Director)
            && let Some(ws_id) = &p.workspace_id
            && let Some(ws) = self.reg.workspace(ws_id)?
        {
            match self.same_repo_place(&spec.cwd, &ws).await {
                Some(cwd) => spec.cwd = cwd,
                None => {
                    spec.workspace = Some(
                        self.cfg
                            .defaults
                            .workspace
                            .map_or(WorkspaceReq::Shared, |w| workspace_request(w, None)),
                    );
                }
            }
        }
        resolve_launch_fields(&mut spec, parent.as_ref(), &self.cfg.defaults);
        if let Some(thinking) = spec.thinking.as_deref()
            && !matches!(
                thinking,
                "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
            )
        {
            return Err(format!("unsupported Pi thinking level `{thinking}`"));
        }
        if let Some(tools) = spec.tools.as_deref() {
            validate_tool_selection(tools)?;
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
        if let Some(max_depth) = self.cfg.limits.current().max_depth
            && depth > max_depth
        {
            return Err(format!(
                "maximum dispatch depth {max_depth} exceeded (requested depth {depth})"
            ));
        }
        let id = id.unwrap_or_else(|| AgentId(ulid()));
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
            followups: Vec::new(),
        };
        let _gate = self.admission.lock().unwrap();
        // The director is exempt from `max_running` and never queues.
        let admitted = spec.role == Role::Director
            || (self.reg.queue()?.is_empty() && self.capacity(repo.as_deref())?);
        if !admitted && spec.no_queue {
            return Err("capacity limit reached; dispatch refused by no_queue".into());
        }
        if admitted {
            rec.lifecycle = Lifecycle::Starting;
        }
        if let Some(previous) = replacing {
            self.reg.replace_director(
                &previous,
                &rec,
                repo.as_deref(),
                (!admitted).then_some(&intent),
            )?;
        } else {
            self.reg.insert_scheduled_agent(
                &rec,
                repo.as_deref(),
                (!admitted).then_some(&intent),
            )?;
        }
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
                // A live shim may still be draining a persisted terminal
                // stop. Keep the reason and intent for Actor::restore.
                if rec.lifecycle != Lifecycle::Running
                    && rec.stop_intent.is_none()
                    && !matches!(
                        rec.lifecycle,
                        Lifecycle::Stopped(StopReason::RateLimited { .. })
                    )
                {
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

/// Fill unset launch fields: explicit dispatch → the caller's persisted
/// selection → `[defaults]` config → harness default (owner, DESIGN §10).
fn resolve_launch_fields(
    spec: &mut SpawnSpec,
    parent: Option<&AgentRecord>,
    config: &crate::config::Defaults,
) {
    if spec.model.is_none() {
        spec.model = parent
            .and_then(|record| record.spec.model.clone())
            .or_else(|| config.model.clone());
    }
    if spec.thinking.is_none() {
        spec.thinking = parent
            .and_then(|record| record.spec.thinking.clone())
            .or_else(|| config.thinking.clone());
    }
    if spec.tools.is_none() {
        // Like its workspace, the director's tool selection is its own.
        spec.tools = parent
            .filter(|record| record.role != Role::Director)
            .and_then(|record| record.spec.tools.clone())
            .or_else(|| config.tools.as_ref().map(|tools| tools.join(",")));
    }
    if spec.harness.is_none() {
        spec.harness = parent
            .map(|record| {
                record
                    .spec
                    .harness
                    .clone()
                    .unwrap_or_else(|| record.harness.clone())
            })
            .or_else(|| config.harness.clone());
    }
    if spec.workspace.is_none() {
        spec.workspace = match parent {
            // A worker's child shares its parent's workspace: it joins the
            // parent's workspace, or runs shared when the parent has none
            // (owner). An explicit dispatch still chooses.
            Some(record) if record.role != Role::Director => Some(workspace_request(
                crate::config::DefaultWorkspace::Inherit,
                Some(record),
            )),
            // The director's shared data directory is not a workspace to
            // inherit: its children (and the owner's) take the config default.
            _ => config
                .workspace
                .map(|workspace| workspace_request(workspace, parent)),
        };
    }
    if spec.mcp.is_none() {
        spec.mcp = parent
            .and_then(|record| record.spec.mcp.clone())
            .or_else(|| config.mcp.clone())
            .or(Some(demi_protocol::agent::McpSel::Inherit));
    }
}

fn workspace_request(
    workspace: crate::config::DefaultWorkspace,
    parent: Option<&AgentRecord>,
) -> WorkspaceReq {
    use crate::config::DefaultWorkspace;
    match workspace {
        DefaultWorkspace::Isolated => WorkspaceReq::Isolated { base: None },
        DefaultWorkspace::Shared => WorkspaceReq::Shared,
        DefaultWorkspace::Inherit => parent
            .and_then(|record| record.workspace_id.clone())
            .map_or(WorkspaceReq::Shared, |workspace_id| WorkspaceReq::Join {
                workspace_id,
            }),
    }
}

fn validate_tool_selection(value: &str) -> Result<()> {
    let names: Vec<&str> = value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    let has_modifier = names
        .iter()
        .any(|name| name.starts_with('+') || name.starts_with('-'));
    let has_plain = names
        .iter()
        .any(|name| !name.starts_with('+') && !name.starts_with('-'));
    if has_modifier && has_plain {
        return Err("Pi --tools cannot mix a plain allowlist with +name/-name modifiers".into());
    }
    Ok(())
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
        reg.configure_director_name(cfg.director.name.as_deref())?;
        let notifications = crate::notifications::NotificationService::new(
            cfg.notify,
            cfg.desktop_notify_command.clone(),
        );
        let d = Arc::new(Daemon {
            cfg,
            reg,
            bus: broadcast::channel(4096).0,
            notifications,
            push: Arc::default(),
            agents: Mutex::new(HashMap::new()),
            admission: Mutex::new(()),
            director_lock: AsyncMutex::new(()),
            repo_locks: Mutex::default(),
            started: Instant::now(),
            deliveries: crate::delivery::Router::default(),
        });
        d.reconcile().await?;
        d.push.start(&d, Instant::now());
        d.push.check(&d, Instant::now());
        // Queued intents are explicit pending requests, not interrupted turns.
        d.drain_queue();
        // A periodic drain admits queued work after a [limits] edit (the
        // drain re-reads config.toml) or any slot release no event reported.
        let drainer = d.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(QUEUE_RECHECK).await;
                drainer.drain_queue();
                drainer.push.check(&drainer, Instant::now());
            }
        });
        crate::delivery::start(d.clone());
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
#[path = "integration_tests.rs"]
mod integration_tests;

#[cfg(test)]
pub(crate) mod history_tests {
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
                resume_message: RESUME_MESSAGE.into(),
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
                idle_park_after: Duration::from_secs(20 * 60),
                pending_delivery_guard: Arc::new(RegistryPendingDeliveries),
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

    #[test]
    fn launch_env_sets_the_cache_and_templates_but_never_demis_own_variables() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config.toml");
        std::fs::write(
            &config,
            "[launch.env]\nCARGO_TARGET_DIR = '{cache}/target'\nFROM_DISPATCH = 'config'\nPLAIN = 'x'\n",
        )
        .unwrap();
        let mut cfg = daemon(temp.path()).cfg.clone();
        cfg.launch_env = crate::config::read_settings(&config).unwrap().launch_env;
        let mut rec = record(AgentId("A1".into()));
        rec.spec.env = std::collections::BTreeMap::from([
            ("FROM_DISPATCH".into(), "dispatch".into()),
            ("DEMI_CACHE_DIR".into(), "/stale".into()),
            ("DEMI_AGENT_ID".into(), "spoof".into()),
        ]);
        let places = crate::config::Places {
            cache: Some("/c/ws/w1".into()),
            ..Default::default()
        };
        let env = crate::attach::env(&cfg, &rec, true, &places);
        assert_eq!(env["DEMI_CACHE_DIR"], "/c/ws/w1");
        assert_eq!(env["CARGO_TARGET_DIR"], "/c/ws/w1/target");
        assert_eq!(env["FROM_DISPATCH"], "config");
        assert_eq!(env["DEMI_AGENT_ID"], "A1");
        // No cache: no DEMI_CACHE_DIR (the shim removes an inherited one) and
        // no variable that needs it.
        let env = crate::attach::env(&cfg, &rec, true, &Default::default());
        assert!(!env.contains_key("DEMI_CACHE_DIR"));
        assert!(!env.contains_key("CARGO_TARGET_DIR"));
        assert_eq!(env["PLAIN"], "x");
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
    fn launch_fields_resolve_dispatch_then_parent_then_config() {
        use crate::config::{DefaultWorkspace, Defaults};
        use demi_protocol::agent::McpSel;

        let mut parent = record(AgentId("DIRECTOR".into()));
        parent.role = Role::Director;
        parent.workspace_id = Some(demi_protocol::ids::WorkspaceId("parent-ws".into()));
        parent.spec.model = Some("provider/director-model".into());
        parent.spec.thinking = Some("medium".into());
        parent.spec.tools = Some("read,bash".into());
        parent.spec.mcp = Some(McpSel::Names(vec!["parent".into()]));
        parent.spec.workspace = Some(WorkspaceReq::Shared);

        let mut explicit: SpawnSpec = serde_json::from_value(json!({
            "role":"worker", "cwd":"/repo", "model":"provider/dispatch-model",
            "thinking":"high", "tools":"read,edit",
            "workspace":{"kind":"isolated"},
            "mcp":{"kind":"names", "names":["dispatch"]}
        }))
        .unwrap();
        let config = Defaults {
            model: Some("provider/config-model".into()),
            thinking: Some("low".into()),
            tools: Some(vec!["read".into(), "grep".into()]),
            harness: Some(HarnessId::Pi),
            workspace: Some(DefaultWorkspace::Shared),
            mcp: Some(McpSel::None),
        };
        resolve_launch_fields(&mut explicit, Some(&parent), &config);
        assert_eq!(explicit.model.as_deref(), Some("provider/dispatch-model"));
        assert_eq!(explicit.thinking.as_deref(), Some("high"));
        assert_eq!(explicit.tools.as_deref(), Some("read,edit"));
        assert_eq!(explicit.harness, Some(HarnessId::Pi));
        assert_eq!(
            explicit.workspace,
            Some(WorkspaceReq::Isolated { base: None })
        );
        assert_eq!(explicit.mcp, Some(McpSel::Names(vec!["dispatch".into()])));

        // The parent's persisted selection outranks config (owner).
        let mut inherited: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_launch_fields(&mut inherited, Some(&parent), &Defaults::default());
        assert_eq!(inherited.model.as_deref(), Some("provider/director-model"));
        assert_eq!(inherited.thinking.as_deref(), Some("medium"));
        // A director parent's tool selection is never inherited.
        assert_eq!(inherited.tools, None);
        assert_eq!(inherited.harness, Some(HarnessId::Pi));
        // A director parent's shared placement is never inherited (P2-C):
        // with no config workspace the spawn runs shared by default.
        assert_eq!(inherited.workspace, None);
        assert_eq!(inherited.mcp, Some(McpSel::Names(vec!["parent".into()])));
        let mut over_config: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_launch_fields(&mut over_config, Some(&parent), &config);
        assert_eq!(
            over_config.model.as_deref(),
            Some("provider/director-model")
        );
        assert_eq!(over_config.mcp, Some(McpSel::Names(vec!["parent".into()])));
        assert_eq!(over_config.workspace, Some(WorkspaceReq::Shared));

        // Config fills a missing parent selection.
        let mut sparse_parent = parent.clone();
        sparse_parent.spec.model = None;
        sparse_parent.spec.mcp = None;
        let mut filled: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_launch_fields(&mut filled, Some(&sparse_parent), &config);
        assert_eq!(filled.model.as_deref(), Some("provider/config-model"));
        assert_eq!(filled.thinking.as_deref(), Some("medium"));
        assert_eq!(filled.mcp, Some(McpSel::None));

        let mut worker_parent = parent.clone();
        worker_parent.role = Role::Worker;
        let mut from_worker: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_launch_fields(&mut from_worker, Some(&worker_parent), &config);
        assert_eq!(
            from_worker.workspace,
            Some(WorkspaceReq::Join {
                workspace_id: demi_protocol::ids::WorkspaceId("parent-ws".into())
            }),
            "a worker's child joins its parent's workspace, over config"
        );

        let isolated_default = Defaults {
            workspace: Some(DefaultWorkspace::Isolated),
            ..Defaults::default()
        };
        let mut from_director: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_launch_fields(&mut from_director, Some(&parent), &isolated_default);
        assert_eq!(
            from_director.workspace,
            Some(WorkspaceReq::Isolated { base: None })
        );

        // A configured `inherit` joins the dispatching agent's workspace.
        let inherit_default = Defaults {
            workspace: Some(DefaultWorkspace::Inherit),
            ..Defaults::default()
        };
        let mut joined: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_launch_fields(&mut joined, Some(&parent), &inherit_default);
        assert_eq!(
            joined.workspace,
            Some(WorkspaceReq::Join {
                workspace_id: demi_protocol::ids::WorkspaceId("parent-ws".into())
            })
        );

        let mut configured: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_launch_fields(
            &mut configured,
            None,
            &Defaults {
                workspace: Some(DefaultWorkspace::Isolated),
                ..config.clone()
            },
        );
        assert_eq!(configured.model.as_deref(), Some("provider/config-model"));
        assert_eq!(configured.thinking.as_deref(), Some("low"));
        assert_eq!(configured.tools.as_deref(), Some("read,grep"));
        assert_eq!(configured.harness, Some(HarnessId::Pi));
        assert_eq!(
            configured.workspace,
            Some(WorkspaceReq::Isolated { base: None })
        );
        assert_eq!(configured.mcp, Some(McpSel::None));

        let mut defaulted: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_launch_fields(&mut defaulted, None, &Defaults::default());
        assert_eq!(defaulted.mcp, Some(McpSel::Inherit));
        assert!(
            validate_tool_selection("read,+codemode")
                .unwrap_err()
                .contains("cannot mix")
        );
        assert!(validate_tool_selection("+codemode,-write").is_ok());
    }

    #[test]
    fn worker_children_share_the_parent_workspace_unless_dispatched_otherwise() {
        use crate::config::{DefaultWorkspace, Defaults};
        let isolated_default = Defaults {
            workspace: Some(DefaultWorkspace::Isolated),
            ..Defaults::default()
        };
        let mut parent = record(AgentId("PARENT".into()));
        parent.spec.workspace = Some(WorkspaceReq::Isolated {
            base: Some("main".into()),
        });
        parent.workspace_id = Some(WorkspaceId("parent-ws".into()));
        let child = |parent: &AgentRecord, dispatch: serde_json::Value, config: &Defaults| {
            let mut spec: SpawnSpec = serde_json::from_value(dispatch).unwrap();
            resolve_launch_fields(&mut spec, Some(parent), config);
            spec.workspace
        };
        let plain = json!({"role":"worker", "cwd":"/repo"});

        // An isolated worker's default child joins its workspace, whatever
        // the parent's dispatch base or the configured default.
        for config in [&Defaults::default(), &isolated_default] {
            assert_eq!(
                child(&parent, plain.clone(), config),
                Some(WorkspaceReq::Join {
                    workspace_id: WorkspaceId("parent-ws".into())
                })
            );
        }
        // An explicit dispatch still chooses: isolated without a base takes
        // the nested parent-checkpoint path, and a child base stays explicit.
        assert_eq!(
            child(
                &parent,
                json!({"role":"worker", "cwd":"/repo", "workspace":{"kind":"isolated"}}),
                &Defaults::default()
            ),
            Some(WorkspaceReq::Isolated { base: None })
        );
        assert_eq!(
            child(
                &parent,
                json!({"role":"worker", "cwd":"/repo", "workspace":{"kind":"isolated", "base":"main"}}),
                &Defaults::default()
            ),
            Some(WorkspaceReq::Isolated {
                base: Some("main".into())
            }),
            "a child-supplied base remains explicit"
        );
        assert_eq!(
            child(
                &parent,
                json!({"role":"worker", "cwd":"/repo", "workspace":{"kind":"shared"}}),
                &isolated_default
            ),
            Some(WorkspaceReq::Shared)
        );

        // A shared worker has no workspace: its child runs shared too.
        let mut shared = parent.clone();
        shared.spec.workspace = Some(WorkspaceReq::Shared);
        shared.workspace_id = None;
        assert_eq!(
            child(&shared, plain.clone(), &isolated_default),
            Some(WorkspaceReq::Shared)
        );
        // A worker that joined another workspace passes that one on.
        let mut joined = parent.clone();
        joined.spec.workspace = Some(WorkspaceReq::Join {
            workspace_id: WorkspaceId("joined-ws".into()),
        });
        joined.workspace_id = Some(WorkspaceId("joined-ws".into()));
        assert_eq!(
            child(&joined, plain.clone(), &Defaults::default()),
            Some(WorkspaceReq::Join {
                workspace_id: WorkspaceId("joined-ws".into())
            })
        );

        // Director and owner dispatches keep the config default.
        let mut director = parent.clone();
        director.role = Role::Director;
        assert_eq!(
            child(&director, plain.clone(), &isolated_default),
            Some(WorkspaceReq::Isolated { base: None }),
            "config-selected isolated mode keeps its ordinary default base"
        );
        assert_eq!(child(&director, plain.clone(), &Defaults::default()), None);
        let mut owner: SpawnSpec = serde_json::from_value(plain).unwrap();
        resolve_launch_fields(&mut owner, None, &isolated_default);
        assert_eq!(owner.workspace, Some(WorkspaceReq::Isolated { base: None }));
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
