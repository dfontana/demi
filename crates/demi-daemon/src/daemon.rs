//! demid's shared state, startup and reconcile.

mod project_create;
mod project_recovery;

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use demi_adapters::driver::Harness;
use demi_protocol::agent::StopReason;
use demi_protocol::agent::{
    HarnessId, Lifecycle, McpSel, Role, RunStatus, SpawnSpec, WorkspaceReq,
};
use demi_protocol::attach::{ATTACH_EXEC_COMMAND, ExitReceipt, LeaseState};
use demi_protocol::daemon::{Notification, SpawnResult};
use demi_protocol::history::{RemoveResult, RemoveWorkspace};
use demi_protocol::ids::{AgentId, WorkspaceId};
use demi_protocol::meta::Origin;
use nix::fcntl::{Flock, FlockArg};
use tokio::net::UnixListener;
use tokio::sync::{Mutex as AsyncMutex, broadcast, oneshot, watch};

use crate::admission::{LaunchIntent, Prompt};
use crate::agent::{self, Boot, Handle};
use crate::paths::Paths;
use crate::registry::{AgentRecord, Registry, StopIntent, WorkspaceRecord, WorkspaceState};
use crate::util::{Result, ctx, now, ulid};
use crate::workspace::Jj;
use crate::writer::{self, Proof};

/// How often demid re-checks the admission queue on its own.
const QUEUE_RECHECK: Duration = Duration::from_secs(2);
/// Default display and lookup name for the primary director.
const DEFAULT_DIRECTOR_NAME: &str = "director";

fn validate_director_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.trim() != name || name.chars().any(char::is_control) {
        return Err(
            "director name must be non-empty, without surrounding whitespace or control characters"
                .into(),
        );
    }
    Ok(())
}
/// Number of daemon notifications retained by the broadcast channel.
const EVENT_BROADCAST_CAPACITY: usize = 4096;
/// Delay between metadata-driven retention sweeps.
const RETENTION_SWEEP_INTERVAL: Duration = Duration::from_secs(3600);

/// `{reason}` and `{time}` are filled in.
pub(crate) const RESUME_MESSAGE: &str = "Demi: your previous turn was interrupted ({reason}, {time}); \
this was not a rejection of your last action. Re-check the current state (files, workspace, \
running processes) before repeating any side effect, then continue the task.";

#[cfg(feature = "integration-test-support")]
#[derive(Debug, Clone)]
pub(crate) struct TestChecks {
    period: Duration,
    pub(crate) push_now: fn(Instant) -> Instant,
    after_push_drain: fn(),
}

#[derive(Debug, Clone)]
pub struct Config {
    pub paths: Paths,
    /// The attach helper that runs the interactive harness holding
    /// `shim.lock`: `demi attach-exec`.
    pub exec: Vec<String>,
    /// The harness every agent runs on (only Pi in M1).
    pub harness: Arc<dyn Harness>,
    /// zmx command prefix (DEMI_ZMX_COMMAND, a JSON string array).
    pub zmx: Vec<String>,
    pub jj: Jj,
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
    /// `[launch] env` and `[repos."<path>"] env`. Read at
    /// start; not reloaded like `limits`.
    pub launch_env: crate::config::LaunchEnv,
    /// `[director]`. Read at start, like `launch_env`.
    pub director: crate::config::Director,
    pub idle_park_minutes: u32,
    #[cfg(feature = "integration-test-support")]
    idle_park_after_override: Option<Duration>,
    #[cfg(feature = "integration-test-support")]
    pub(crate) test_checks: Option<TestChecks>,
    pub(crate) artifacts: Option<crate::config::ArtifactsConfig>,
}

impl Config {
    pub(crate) fn idle_park_after(&self) -> Duration {
        #[cfg(feature = "integration-test-support")]
        if let Some(after) = self.idle_park_after_override {
            return after;
        }
        Duration::from_secs(u64::from(self.idle_park_minutes) * 60)
    }

    /// Accelerate only the timer in the test multicall daemon, not the
    /// configured minute value reported to the owner in park metadata.
    #[doc(hidden)]
    #[cfg(feature = "integration-test-support")]
    pub fn with_idle_park_after_for_test(mut self, after: Duration) -> Self {
        self.idle_park_after_override = Some(after);
        self
    }

    /// Only in the multicall test daemon: schedule eligibility checks and
    /// supply the push evaluator's monotonic clock. No I/O or park deadlines.
    #[cfg(feature = "integration-test-support")]
    #[doc(hidden)]
    pub fn with_test_checks(
        mut self,
        period: Duration,
        push_now: fn(Instant) -> Instant,
        after_push_drain: fn(),
    ) -> Self {
        self.test_checks = Some(TestChecks {
            period,
            push_now,
            after_push_drain,
        });
        self
    }

    pub(crate) fn recheck(&self, normal: Duration) -> Duration {
        #[cfg(feature = "integration-test-support")]
        if let Some(checks) = &self.test_checks {
            return normal.min(checks.period);
        }
        normal
    }

    /// Paths from the XDG environment. `DEMI_ZMX_COMMAND` (a JSON string
    /// array) overrides zmx; the harness reads its own overrides.
    pub fn from_env() -> Result<Config> {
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
        let pi_agent_dir = crate::pi_agent_dir::agent_dir_from_env()?;
        Ok(Config {
            paths,
            exec: vec![exe.clone(), ATTACH_EXEC_COMMAND.into()],
            harness,
            zmx: crate::config::zmx_command(demi_protocol::env::CommandEnv::Daemon)?,
            jj: Jj::default(),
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
            #[cfg(feature = "integration-test-support")]
            idle_park_after_override: None,
            #[cfg(feature = "integration-test-support")]
            test_checks: None,
            artifacts: settings.artifacts,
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
    /// Serializes cache allocation and writer claims against cache-only prune.
    /// Workspace operations take the repository lock first when needed.
    pub(crate) cache_gate: AsyncMutex<()>,
    pub(crate) shutdown: watch::Sender<bool>,
    /// Serializes global director ensure/replace operations in one daemon.
    director_lock: AsyncMutex<()>,
    /// Serializes mutations, snapshots and destructive user checks across
    /// all workspaces of the same canonical owning store.
    repo_locks: Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>,
    pub started: Instant,
    pub deliveries: crate::delivery::Router,
    pub(crate) panels: crate::panel::Hub,
    pub(crate) artifacts: crate::artifacts::Artifacts,
}

impl Daemon {
    pub fn handle(self: &Arc<Self>, id: &AgentId) -> Result<Handle> {
        let mut agents = self.agents.lock().unwrap();
        if let Some(h) = agents.get(id) {
            return Ok(h.clone());
        }
        self.reg.require_agent(id)?;
        self.require_open()?;
        let h = agent::start(self.clone(), id.clone(), Boot::Dormant);
        agents.insert(id.clone(), h.clone());
        Ok(h)
    }

    pub(crate) fn rpc_live(&self, id: &AgentId) -> Result<bool> {
        Ok(!self.closing() && self.existing_handle(id).is_some_and(|h| h.rpc_live()))
    }

    /// No writer may start or have its workspace destroyed without both
    /// an available flock and positive resolution of any may-start fence.
    pub(crate) fn writer_busy(&self, id: &AgentId) -> Result<bool> {
        let dir = self.cfg.paths.agent_dir(id);
        if writer::held(&dir).map_err(ctx("writer lock"))? {
            return Ok(true);
        }
        if let Some(generation) = writer::active_generation(&dir).map_err(ctx("writer fence"))? {
            return Ok(writer::proof(&dir, &generation)
                .map_err(ctx("writer proof"))?
                .is_none());
        }
        Ok(false)
    }

    pub(crate) fn closing(&self) -> bool {
        *self.shutdown.borrow()
    }

    pub(crate) fn require_open(&self) -> Result<()> {
        if self.closing() {
            Err("demid is shutting down".into())
        } else {
            Ok(())
        }
    }

    pub(crate) fn shutdown_signal(&self) -> watch::Receiver<bool> {
        self.shutdown.subscribe()
    }

    pub(crate) fn begin_shutdown(&self) {
        let _gate = self.admission.lock().unwrap();
        self.panels.close();
        self.shutdown.send_replace(true);
    }

    async fn await_shutdown(&self) {
        let waiters = self
            .agents
            .lock()
            .unwrap()
            .values()
            .map(Handle::shutdown_done)
            .collect::<Vec<_>>();
        let drain = async {
            for mut done in waiters {
                let _ = done.wait_for(|done| *done).await;
            }
        };
        if tokio::time::timeout(Duration::from_secs(8), drain)
            .await
            .is_err()
        {
            eprintln!(
                "demid: shutdown deadline reached; unresolved writer fences remain in effect"
            );
        }
        self.push.shutdown().await;
    }

    pub fn existing_handle(&self, id: &AgentId) -> Option<Handle> {
        self.agents.lock().unwrap().get(id).cloned()
    }

    /// Called inside the agent actor, serialized with send/resume/attach.
    pub async fn remove(
        self: &Arc<Self>,
        id: &AgentId,
        workspace: RemoveWorkspace,
    ) -> Result<RemoveResult> {
        let rec = self.reg.require_agent(id)?;
        let _director_guard = if rec.role == Role::Director {
            if !rec.is_root_director() || rec.depth != 0 {
                return Err("only a peer root director can be removed".into());
            }
            let primary = self.reg.primary_director()?.ok_or_else(|| {
                "the primary director identity is missing; refusing removal".to_owned()
            })?;
            if primary.id == *id {
                // Recreate takes this lock before asking the primary actor
                // to retire. Never wait for it from that actor.
                return Err("the primary director cannot be removed; use `demi agent director recreate` to preserve its history".into());
            }
            // Prevent a project birth between this peer's child check and
            // the launch/history cleanup below.
            Some(self.director_lock.lock().await)
        } else {
            None
        };
        if crate::panel::fenced(self, id)?
            || crate::history::protected(self, id)?
            || matches!(
                rec.lifecycle,
                Lifecycle::Starting | Lifecycle::Queued | Lifecycle::Running | Lifecycle::Attached
            )
        {
            return Err("the agent has a live or unproven session writer or active lease; stop it before removal".into());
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
        let mut ws = match &rec.workspace_id {
            Some(ws_id) => self.reg.workspace(ws_id)?,
            None => None,
        };
        // An interrupted/failed create with no directory has no external
        // workspace to forget. Mark its durable intent forgotten before removing the agent
        // so it cannot remain as an orphaned failed project artifact.
        let never_created = ws.as_ref().is_some_and(|w| {
            matches!(w.state, WorkspaceState::Creating | WorkspaceState::Failed)
                && crate::workspace::path_is_absent(&w.path)
        });
        if never_created && let Some(workspace) = ws.take() {
            self.reg.forget_workspace(&workspace.id)?;
        }
        let forget = workspace != RemoveWorkspace::Keep;
        if forget && rec.workspace_id.is_some() && !never_created {
            let ws = ws.as_ref().ok_or("workspace metadata missing")?;
            let delete_dir = workspace == RemoveWorkspace::Forget;
            if let Some(warning) = self.forget_workspace(ws, delete_dir, Some(id)).await? {
                return Err(format!(
                    "workspace forgotten and its directory deleted, but {warning}; agent kept; retry the removal after fixing it"
                ));
            }
        }
        for launch in self.reg.launches(id)? {
            crate::history::prune_launch(&self.cfg.paths.agent_dir(id), launch.n)?;
        }
        crate::artifacts::Artifacts::delete_creator(self.clone(), id.clone()).await?;
        self.agents.lock().unwrap().remove(id);
        Ok(RemoveResult {
            workspace_id: rec.workspace_id,
            workspace_path: ws.as_ref().map(|w| w.path.clone()),
            workspace_forgotten: ws
                .as_ref()
                .is_some_and(|w| forget || w.state == WorkspaceState::Forgotten),
            jj_workspace: ws.map(|w| w.jj_name),
        })
    }

    /// The one workspace forget (`workspaces.forget`, `agents.remove`).
    /// The cache directory's delete is best effort: a failure is logged and
    /// returned as `cache_warning`, never failing the forget.
    /// Refuses while another agent uses the workspace. Removing one agent
    /// (`except`) also refuses while a parked or ended agent uses it, since
    /// that agent could still be resumed there; a workspace-wide forget is
    /// the owner's explicit choice to strand them. Snapshot before forget;
    /// deleting for a parked creator may first require native stale recovery.
    /// Delete only a verified Demi-owned directory under the workspaces root.
    /// A forgotten row never authorizes a
    /// second source operation. Combined removal can retry its recorded cache
    /// intent if the former source path remains absent. Deleting the directory also deletes
    /// the independently verified disposable cache, if one exists; without
    /// `delete_dir` both are kept.
    pub async fn forget_workspace(
        &self,
        ws: &WorkspaceRecord,
        delete_dir: bool,
        except: Option<&AgentId>,
    ) -> Result<Option<String>> {
        // Serialize the user check and destruction with the final workspace
        // recheck before a launch or an attach can acquire writer authority.
        let (ws, _repo_lock) = self.lock_recorded_workspace(ws).await?;
        let ws = &ws;
        let interrupted_create = match ws.state {
            WorkspaceState::Creating | WorkspaceState::Failed if except.is_some() => true,
            WorkspaceState::Active => false,
            WorkspaceState::Forgotten if delete_dir => false,
            state => return Err(format!("workspace is {state}")),
        };
        let users = self.workspace_users(ws, except, except.is_some())?;
        if !users.is_empty() {
            return Err(format!(
                "workspace is still used by agent(s): {}",
                users.join(", ")
            ));
        }
        if ws.state == WorkspaceState::Forgotten {
            // A kept or replaced workspace can reuse the old path, name and
            // store: none of that restores source authority. Never invoke jj
            // for a cache retry, or report a replacement as 'directory deleted'.
            match std::fs::symlink_metadata(&ws.path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_) => {
                    return Err(format!(
                        "workspace already forgotten; Demi will not delete source at {}; use owner cache prune for the cache",
                        ws.path.display()
                    ));
                }
                Err(e) => {
                    return Err(format!(
                        "could not verify absent source {}: {e}",
                        ws.path.display()
                    ));
                }
            }
            if except.is_none() {
                return Err(
                    "workspace already forgotten; use owner cache prune for a cache-only retry"
                        .into(),
                );
            }
            let cache_warning = crate::cache::retry_forget(self, &ws.id)
                .await
                .err()
                .map(|error| format!("cache directory not deleted: {error}"));
            return Ok(cache_warning);
        }
        let plan = crate::workspace::Plan::from(ws);
        // Only actor-serialized removal of the parked creator can use the
        // stale-delete recovery. A workspace-wide forget does not exclude all
        // dormant users, and failed-create/cache retry have separate paths.
        let parked_creator = if !interrupted_create
            && delete_dir
            && ws.owned
            && let Some(id) = except
            && ws.creator_id.as_ref() == Some(id)
        {
            let creator = self.reg.require_agent(id)?;
            (matches!(creator.lifecycle, Lifecycle::Parked { .. })
                && creator.workspace_id.as_ref() == Some(&ws.id))
            .then_some(creator.cwd)
        } else {
            None
        };
        let (jj, root, owned) = (self.cfg.jj.clone(), self.cfg.paths.workspaces(), ws.owned);
        let result = tokio::task::spawn_blocking(move || {
            if interrupted_create {
                // No owned bit: only exact JJ registration can prove this leftover.
                jj.forget_failed_create(&root, &plan, delete_dir)
            } else if let Some(cwd) = parked_creator {
                jj.delete_parked_workspace(&root, &plan, owned, &cwd)
            } else {
                jj.forget(&root, &plan, owned, delete_dir)
            }
        })
        .await
        .map_err(ctx("jj forget task"))?;
        self.workspace_result(&ws.id, result)?;
        // jj has forgotten it: record that before the best-effort cache
        // delete, so a cache failure can't leave the workspace shown active.
        self.reg.forget_workspace(&ws.id)?;
        // Source ownership alone does not authorize cache deletion.
        let cache_warning = if delete_dir && !interrupted_create {
            crate::cache::forget(self, &ws.id).await.err().map(|e| {
                let msg = format!("cache directory not deleted: {e}");
                eprintln!("demid: workspace {}: {msg}", ws.id);
                msg
            })
        } else {
            None
        };
        Ok(cache_warning)
    }

    /// Agents that may use the workspace now or after a restart: members by
    /// id, or by cwd (canonical aliases too). This is a destructive-use check,
    /// not permission to act for the workspace creator. Unless `include_dormant`,
    /// parked and ended agents don't count while no writer veto or attach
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

    pub(crate) async fn lock_launch_workspace(
        self: &Arc<Self>,
        rec: &AgentRecord,
    ) -> Result<Option<(WorkspaceRecord, tokio::sync::OwnedMutexGuard<()>)>> {
        let Some(workspace) = crate::cache::launch_workspace(self, rec)? else {
            if !self.reg.is_lightweight_lead(&rec.id)? && self.in_lightweight_project(&rec.id)? {
                return Err(
                    "lightweight project implementation requires a managed JJ workspace".into(),
                );
            }
            match std::fs::canonicalize(&rec.cwd) {
                Ok(cwd) => self.reject_cwd_only_membership(&cwd)?,
                // A missing unmanaged cwd still has a failed launch attempt
                // recorded by the guard. It is never substituted with another cwd.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("canonical launch cwd: {error}")),
            }
            return Ok(None);
        };
        let (current, guard) = self.lock_recorded_workspace(&workspace).await?;
        if !current.state.is_active() {
            return Err(format!("agent workspace is {}", current.state));
        }
        let plan = crate::workspace::Plan::from(&current);
        crate::workspace::validate_owned_path(&self.cfg.paths.workspaces(), &plan, current.owned)
            .map_err(|e| format!("agent workspace path: {e}"))?;
        let (jj, cwd) = (self.cfg.jj.clone(), rec.cwd.clone());
        tokio::task::spawn_blocking(move || {
            jj.verify_workspace(&plan)?;
            jj.verify_workspace_cwd(&cwd, &plan)
        })
        .await
        .map_err(ctx("workspace verification task"))?
        .map_err(|e| format!("agent workspace verification: {e}"))?;
        if let Some((_, repository)) = self.bound_project(&rec.id)? {
            self.require_bound_store(&repository, &current)?;
        }
        Ok(Some((current, guard)))
    }

    /// Reload the state under the same store gate used for the JJ operation.
    /// Do not resolve the endpoint a second time after acquiring the gate.
    async fn lock_recorded_workspace(
        &self,
        ws: &WorkspaceRecord,
    ) -> Result<(WorkspaceRecord, tokio::sync::OwnedMutexGuard<()>)> {
        let owner = ws.repo_key();
        let guard = self.repo_lock(&owner).await;
        let mut current = self
            .reg
            .workspace(&ws.id)?
            .ok_or("workspace metadata missing")?;
        if current.repo_root != ws.repo_root || current.source_root != ws.source_root {
            return Err("recorded workspace placement changed".into());
        }
        current.repo_root = owner;
        Ok((current, guard))
    }

    pub(crate) async fn repo_lock(&self, repo_root: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self
            .repo_locks
            .lock()
            .unwrap()
            .entry(repo_root.to_owned())
            .or_default()
            .clone();
        lock.lock_owned().await
    }

    /// Record whether the workspace is stale for all of its members.
    pub(crate) fn workspace_result<T>(
        &self,
        id: &WorkspaceId,
        result: crate::workspace::Result<T>,
    ) -> Result<T> {
        let stale = match &result {
            Ok(_) => false,
            Err(error) if error.is_stale() => true,
            Err(error) => return Err(error.to_string()),
        };
        if self.reg.set_workspace_stale(id, stale) {
            self.publish_workspace_rows(id);
        }
        result.map_err(|e| e.to_string())
    }

    pub(crate) async fn workspace_diff(
        self: &Arc<Self>,
        agent: &AgentRecord,
    ) -> Result<Option<String>> {
        let Some((ws, _guard)) = self.lock_launch_workspace(agent).await? else {
            return Ok(None);
        };
        let base = ws.base_commit.ok_or("workspace has no pinned base")?;
        let (jj, path) = (self.cfg.jj.clone(), ws.path);
        let result = tokio::task::spawn_blocking(move || jj.diff_with_stat(&path, &base))
            .await
            .map_err(ctx("jj diff task"))?;
        if let Ok((_, stat)) = &result {
            self.reg.set_workspace_diffstat(&ws.id, stat)?;
        }
        let (diff, _) = self.workspace_result(&ws.id, result)?;
        self.publish_row(&agent.id);
        Ok(Some(diff))
    }

    pub(crate) async fn review_target(
        self: &Arc<Self>,
        agent: &AgentRecord,
        existing_workspace: Option<demi_protocol::ids::WorkspaceId>,
    ) -> Result<Option<demi_protocol::workspace::ReviewTarget>> {
        let (ws, _guard) = self
            .lock_launch_workspace(agent)
            .await?
            .ok_or("Select the original managed project lead")?;
        if ws.project_lead_id.as_ref() != Some(&agent.id)
            || ws.creator_id.as_ref() != Some(&agent.id)
        {
            return Err("Select the original managed project lead".into());
        }
        if let Some(expected) = existing_workspace {
            return if ws.id == expected {
                Ok(None)
            } else {
                Err("The lead's registered review workspace changed".into())
            };
        }
        let dispatch_base = ws.base_commit.ok_or("Workspace has no pinned base")?;
        let jj = self.cfg.jj.clone();
        tokio::task::spawn_blocking(move || {
            let (base, tip) = jj
                .review_range(&ws.path, &dispatch_base)
                .map_err(|error| error.to_string())?;
            Ok(Some(demi_protocol::workspace::ReviewTarget {
                workspace_id: ws.id,
                cwd: ws.path,
                base,
                tip,
            }))
        })
        .await
        .map_err(ctx("review target verification"))?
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

    pub fn publish_row(&self, id: &AgentId) {
        self.publish_replayed_row(id);
        if self.cfg.ntfy.is_some() {
            self.push.row_changed(self, id, Instant::now());
        }
    }

    pub(crate) fn publish_replayed_row(&self, id: &AgentId) {
        if let Ok(Some(rec)) = self.reg.agent(id)
            && let Ok(row) = self.owner_row(&rec)
        {
            let _ = self.bus.send(Notification::Row(row));
        }
    }

    /// Exclude replacement while the primary actor rotates its conversation.
    /// A peer's removal already runs on its own actor and takes this lock;
    /// never hold it while waiting for that actor.
    pub(crate) async fn fence_replacement(
        &self,
        id: &AgentId,
    ) -> Result<Option<tokio::sync::MutexGuard<'_, ()>>> {
        if self.reg.primary_director()?.is_some_and(|a| a.id == *id) {
            Ok(Some(self.director_lock.lock().await))
        } else {
            Ok(None)
        }
    }

    /// Ensure the durable primary director exists. Concurrent TUI startups
    /// serialize here and all receive the same agent, regardless of peers.
    pub async fn ensure_director(self: &Arc<Self>) -> Result<SpawnResult> {
        let _guard = self.director_lock.lock().await;
        match self.reg.primary_director()? {
            Some(director) => Ok(SpawnResult {
                id: director.id,
                name: director.name,
            }),
            None => self.spawn_director(None).await,
        }
    }

    /// Start a fresh primary director session. Children are reassigned by the
    /// registry transaction while the retired row and harness session remain.
    pub async fn new_director(self: &Arc<Self>) -> Result<SpawnResult> {
        let _guard = self.director_lock.lock().await;
        match self.reg.primary_director()? {
            None => self.spawn_director(None).await,
            Some(director) => {
                let _coordination = self.reg.coordination.replace(&self.reg, &director.id)?;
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
        }
    }

    /// Create a separate parentless director thread. The task is persisted as
    /// its initial launch intent; only its origin survives, never the creating
    /// agent's ID or other parent-linked state.
    pub async fn create_director(
        self: &Arc<Self>,
        name: String,
        task: Option<String>,
        origin: Origin,
        repo_keys: Vec<String>,
    ) -> Result<SpawnResult> {
        validate_director_name(&name)?;
        if !matches!(origin, Origin::Human | Origin::Director) {
            return Err("a peer director seed must originate from the owner or a director".into());
        }
        let primary = self.reg.primary_director()?;
        self.check_name_available(&name)?;
        if primary.is_none() && name == self.director_name() {
            return Err(format!(
                "director name {name:?} is reserved for the primary director"
            ));
        }
        let mut stores = Vec::new();
        if !repo_keys.is_empty() {
            if origin != Origin::Human {
                return Err("only the owner can assign repository boards at creation".into());
            }
            let mut available = self.director_repo_choices().await?;
            let mut seen = std::collections::HashSet::new();
            for key in repo_keys {
                if seen.insert(key.clone()) {
                    let (store, _) = available.remove(&key).ok_or_else(|| {
                        "A selected repository is no longer verified; reopen the repository picker".to_owned()
                    })?;
                    stores.push(store);
                }
            }
        }
        // This also establishes durable primary identity before adding a peer,
        // so an interrupted first startup cannot promote that peer by guess.
        self.ensure_director().await?;
        let _guard = self.director_lock.lock().await;
        self.check_name_available(&name)?;
        let id = AgentId(ulid());
        let cwd = self
            .cfg
            .paths
            .data
            .join("directors")
            .join(id.0.to_ascii_lowercase());
        let parent = cwd
            .parent()
            .ok_or_else(|| "peer director cwd has no parent".to_owned())?;
        crate::util::private_dirs(parent)?;
        std::fs::create_dir(&cwd).map_err(ctx("create peer director cwd"))?;
        std::fs::set_permissions(&cwd, std::fs::Permissions::from_mode(0o700))
            .map_err(ctx("chmod peer director cwd"))?;
        let spec = SpawnSpec {
            task,
            name: Some(name),
            role: Role::Director,
            parent_id: None,
            origin: None,
            harness: None,
            model: None,
            thinking: None,
            tools: None,
            cwd: cwd.clone(),
            workspace: Some(WorkspaceReq::Shared),
            mcp: None,
            env: Default::default(),
            limits: None,
            no_queue: false,
        };
        let result = self
            .spawn_internal(spec, None, Some(id), None, false, Some((origin, stores)))
            .await;
        match result {
            Ok(result) => Ok(result),
            Err(error) => {
                let _ = std::fs::remove_dir(&cwd);
                Err(error)
            }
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

    fn director_name(&self) -> &str {
        self.cfg
            .director
            .name
            .as_deref()
            .unwrap_or(DEFAULT_DIRECTOR_NAME)
    }

    fn check_director_name(&self, replacing: Option<&AgentId>) -> Result<()> {
        let name = self.director_name();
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

    fn check_name_available(&self, name: &str) -> Result<()> {
        if self.reg.agents()?.iter().any(|a| a.name == name) {
            return Err(format!(
                "director name {name:?} is already in use; choose another name"
            ));
        }
        Ok(())
    }

    async fn spawn_director(self: &Arc<Self>, replacing: Option<&AgentId>) -> Result<SpawnResult> {
        self.check_director_name(replacing)?;
        let cwd = self.cfg.paths.data.join("director");
        crate::util::private_dirs(&cwd)?;
        let spec = SpawnSpec {
            task: None,
            name: Some(self.director_name().into()),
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
        self.spawn_internal(
            spec,
            None,
            Some(AgentId(ulid())),
            replacing.cloned(),
            true,
            Some((Origin::Human, Vec::new())),
        )
        .await
    }

    /// Map a requested cwd into an explicitly selected or caller-owned
    /// workspace. The selected workspace is the authority; the cwd only
    /// chooses a corresponding subdirectory within the same store.
    async fn map_cwd_into_workspace(
        &self,
        cwd: &Path,
        workspace: &WorkspaceRecord,
    ) -> Result<PathBuf> {
        let (jj, cwd, ws_path, expected_store) = (
            self.cfg.jj.clone(),
            cwd.to_owned(),
            workspace.path.clone(),
            workspace.repo_root.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let cwd = std::fs::canonicalize(&cwd).map_err(ctx("canonical cwd"))?;
            let (source_root, source_store) = jj.location(&cwd).map_err(ctx("jj location"))?;
            if source_store != expected_store {
                return Err(format!(
                    "cwd {} belongs to another repository; a worker in a managed workspace must explicitly isolate cross-repo work",
                    cwd.display()
                ));
            }
            let target_root = std::fs::canonicalize(&ws_path).map_err(ctx("workspace path"))?;
            let relative = cwd.strip_prefix(&source_root).map_err(|_| {
                format!("cwd {} is not inside its jj workspace", cwd.display())
            })?;
            let candidate = target_root.join(relative);
            match std::fs::symlink_metadata(&candidate) {
                Err(error) => Err(format!("mapped cwd {}: {error}", candidate.display())),
                Ok(metadata) if !metadata.is_dir() => Err(format!(
                    "mapped cwd {} is not a directory",
                    candidate.display()
                )),
                Ok(_) => {
                    let mapped = std::fs::canonicalize(&candidate).map_err(ctx("mapped cwd"))?;
                    if !mapped.starts_with(&target_root) {
                        return Err(format!(
                            "mapped cwd {} escapes managed workspace {}",
                            mapped.display(),
                            target_root.display()
                        ));
                    }
                    Ok(mapped)
                }
            }
        })
        .await
        .map_err(ctx("workspace cwd mapping"))?
    }

    /// Detect an alias that lexically names a directory inside a tracked
    /// workspace but resolves outside it. Such a path must not turn into an
    /// unmanaged checkout through a symlink.
    fn reject_workspace_symlink_escape(&self, requested: &Path, canonical: &Path) -> Result<()> {
        for workspace in self.reg.workspaces()? {
            if !requested.starts_with(&workspace.path) {
                continue;
            }
            let root =
                std::fs::canonicalize(&workspace.path).map_err(ctx("managed workspace path"))?;
            if !canonical.starts_with(&root) {
                return Err(format!(
                    "cwd {} resolves outside managed workspace {}; refusing the symlink escape",
                    requested.display(),
                    workspace.path.display()
                ));
            }
        }
        Ok(())
    }

    /// Cwd is not authority to join a workspace. Refuse a standalone shared
    /// launch whose path is already inside a managed workspace; callers must
    /// explicitly select a permitted join or use their own managed workspace.
    fn reject_cwd_only_membership(&self, cwd: &Path) -> Result<()> {
        for workspace in self.reg.workspaces()? {
            if std::fs::canonicalize(&workspace.path).is_ok_and(|root| cwd.starts_with(root)) {
                return Err(format!(
                    "cwd {} is inside managed workspace {}; select workspace=join explicitly or dispatch from its project lineage",
                    cwd.display(),
                    workspace.path.display()
                ));
            }
        }
        Ok(())
    }

    fn can_join_workspace(&self, caller: Option<&AgentRecord>, ws: &WorkspaceRecord) -> Result<()> {
        let Some(caller) = caller else {
            // The owner retains global placement authority, including over
            // legacy workspaces without lineage metadata.
            return Ok(());
        };
        let (Some(creator), Some(target_lead)) = (&ws.creator_id, &ws.project_lead_id) else {
            return Err(format!(
                "workspace {} has no recorded project lineage; only the owner may join it",
                ws.id
            ));
        };
        if caller.role == Role::Director {
            if !caller.is_root_director() || caller.depth != 0 {
                return Err(format!(
                    "director {} is not a parentless project root",
                    caller.id
                ));
            }
            let root = self.reg.tree_root(&caller.id)?;
            let creator_root = self.reg.tree_root(creator)?;
            let lead_root = self.reg.tree_root(target_lead)?;
            if root != creator_root || root != lead_root {
                return Err(format!(
                    "workspace {} is outside director {}'s tree",
                    ws.id, caller.name
                ));
            }
            return Ok(());
        }
        let caller_lead = match &caller.workspace_id {
            Some(id) => self
                .reg
                .workspace(id)?
                .ok_or_else(|| format!("unknown caller workspace {id}"))
                .map(|workspace| workspace.project_lead_id.or(workspace.creator_id))?,
            None => None,
        };
        if caller_lead.as_ref() != Some(target_lead) {
            return Err(format!(
                "workspace {} is outside agent {}'s project",
                ws.id, caller.name
            ));
        }
        if !self.reg.has_ancestor(Some(creator.clone()), &caller.id)? {
            return Err(format!(
                "workspace {} is outside agent {}'s project subtree",
                ws.id, caller.name
            ));
        }
        Ok(())
    }

    /// Caller holds the repository lock. Verify and fence the effective
    /// source before a pin or workspace add can snapshot it. A managed path
    /// with no matching registration is not an external source fallback.
    pub(crate) async fn admit_creation_source(
        &self,
        source: &Path,
        caller: Option<&AgentId>,
    ) -> Result<Vec<crate::authority::Permit>> {
        // A jj location is canonical, while a workspace record retains the
        // configured path spelling. Match either, but validate ownership and
        // jj identity using the original recorded path.
        if let Some(ws) =
            self.reg.workspaces()?.into_iter().find(|w| {
                w.path == source || w.path.canonicalize().is_ok_and(|path| path == source)
            })
        {
            if !ws.state.is_active() || !ws.owned {
                return Err(format!(
                    "source workspace {} is not active and owned",
                    ws.id
                ));
            }
            let plan = crate::workspace::Plan {
                repo: ws.repo_key(),
                ..crate::workspace::Plan::from(&ws)
            };
            crate::workspace::validate_owned_path(&self.cfg.paths.workspaces(), &plan, ws.owned)
                .map_err(|e| format!("source workspace path: {e}"))?;
            if let Some(caller) = caller {
                let caller = self.reg.require_agent(caller)?;
                if caller.role == Role::Director {
                    self.can_join_workspace(Some(&caller), &ws)?;
                }
            }
            // Durable lineage matters even if the creator is gone or the
            // workspace currently has no registered writer. Also fence
            // aliases in other branches that are actually using this checkout.
            let mut users: std::collections::BTreeSet<_> = ws
                .creator_id
                .iter()
                .chain(&ws.project_lead_id)
                .cloned()
                .collect();
            users.extend(
                self.reg
                    .agents()?
                    .into_iter()
                    .filter_map(|a| (a.workspace_id.as_ref() == Some(&ws.id)).then_some(a.id)),
            );
            let mut permits = Vec::new();
            for target in users {
                permits.push(self.reg.coordination.admit(
                    &self.reg,
                    caller,
                    &target,
                    crate::authority::Action::Mutate,
                )?);
            }
            let jj = self.cfg.jj.clone();
            tokio::task::spawn_blocking(move || jj.verify_workspace(&plan))
                .await
                .map_err(ctx("source workspace verification task"))?
                .map_err(|e| format!("source workspace verification: {e}"))?;
            return Ok(permits);
        }
        let actual = std::fs::canonicalize(source).map_err(ctx("source workspace path"))?;
        let managed_root = crate::util::canonicalize_or_keep(&self.cfg.paths.workspaces());
        if actual != source || actual.starts_with(managed_root) {
            return Err(format!(
                "source workspace {} no longer matches its dispatch path",
                source.display()
            ));
        }
        Ok(Vec::new())
    }

    async fn plan_isolated_workspace(
        &self,
        rec: &mut AgentRecord,
        parent_workspace: Option<&WorkspaceRecord>,
        requested_base: Option<&str>,
        source_permits: &mut Vec<crate::authority::Permit>,
        bound: Option<&(AgentId, crate::workspace::ProjectRepository)>,
    ) -> Result<(WorkspaceRecord, tokio::sync::OwnedMutexGuard<()>)> {
        let (jj, cwd) = (self.cfg.jj.clone(), rec.spec.cwd.clone());
        let (cwd_root, cwd_store) = tokio::task::spawn_blocking(move || jj.location(&cwd))
            .await
            .map_err(ctx("jj location task"))?
            .map_err(ctx("jj location"))?;
        if rec
            .parent_id
            .as_ref()
            .map(|id| self.reg.is_lightweight_lead(id))
            .transpose()?
            .unwrap_or(false)
            && rec.spec.cwd != cwd_root
        {
            return Err(format!(
                "request_workspace requires the exact JJ checkout root; {} is inside {}. Use the root only if it is the intended target",
                rec.spec.cwd.display(),
                cwd_root.display()
            ));
        }
        let project_lead_id = match parent_workspace {
            Some(parent) => parent.project_lead_id.clone().ok_or_else(|| {
                format!(
                    "workspace {} has no recorded project lead; cannot create a managed descendant",
                    parent.id
                )
            })?,
            None => rec.id.clone(),
        };
        let parent_in_store = parent_workspace.filter(|parent| parent.repo_root == cwd_store);
        if parent_in_store.is_none() && rec.spec.origin == Some(Origin::Agent) {
            self.reject_cwd_only_membership(&rec.spec.cwd)?;
        }
        let source_root = parent_in_store.map_or(cwd_root, |parent| parent.path.clone());
        let repo_lock = self.repo_lock(&cwd_store).await;
        *source_permits = self
            .admit_creation_source(&source_root, rec.parent_id.as_ref())
            .await?;
        if let Some((lead, repository)) = bound {
            if rec.parent_id.as_ref() != Some(lead) && parent_in_store.is_none() {
                return Err("bound project descendants must dispatch from a managed workspace in the project's repository".into());
            }
            self.require_bound_creation_source(
                lead,
                repository,
                rec.parent_id.as_ref(),
                &source_root,
                &cwd_store,
            )
            .await?;
        }
        let base_request = requested_base.unwrap_or(if parent_in_store.is_some() {
            "@"
        } else {
            crate::workspace::DEFAULT_BASE
        });
        let repo_root = cwd_store;
        let (jj, source_for_pin, base_for_pin) = (
            self.cfg.jj.clone(),
            source_root.clone(),
            base_request.to_owned(),
        );
        let store = repo_root.clone();
        let (base_commit, mut names) = tokio::task::spawn_blocking(move || -> Result<_> {
            let pin = jj
                .pin_base(&source_for_pin, &store, &base_for_pin)
                .map_err(|e| format!("workspace base: {e}"))?;
            let names = jj
                .workspace_names(&store)
                .map_err(|e| format!("workspace names: {e}"))?;
            Ok((pin, names))
        })
        .await
        .map_err(ctx("workspace planning task"))??;

        names.extend(self.reg.workspace_jj_names()?);
        let id = WorkspaceId(rec.id.0.to_ascii_lowercase());
        let jj_name = crate::workspace::jj_name(&rec.name, &rec.id.0, &names);
        let plan = crate::workspace::plan(&self.cfg.paths.workspaces(), &repo_root, &id.0, jj_name);
        crate::workspace::validate_create_path(&self.cfg.paths.workspaces(), &plan)
            .map_err(|e| format!("workspace path: {e}"))?;
        let workspace = WorkspaceRecord {
            id: id.clone(),
            repo_root,
            path: plan.path.clone(),
            jj_name: plan.name.clone(),
            base: base_request.to_owned(),
            base_commit: Some(base_commit),
            colocated: None,
            source_root: Some(source_root),
            creator_id: Some(rec.id.clone()),
            project_lead_id: Some(project_lead_id),
            owned: false,
            state: WorkspaceState::Creating,
        };
        // Persist exact membership and launch cwd before the admission row is
        // written. The registry transaction below inserts both records.
        rec.workspace_id = Some(id);
        rec.cwd = plan.path.clone();
        Ok((workspace, repo_lock))
    }

    async fn resolve_placement(
        &self,
        rec: &mut AgentRecord,
        caller: Option<&AgentRecord>,
        source_permits: &mut Vec<crate::authority::Permit>,
    ) -> Result<(
        Option<WorkspaceRecord>,
        Option<tokio::sync::OwnedMutexGuard<()>>,
    )> {
        let parent_workspace = if let Some(caller) = caller
            && caller.role != Role::Director
            && let Some(id) = &caller.workspace_id
        {
            let workspace = self
                .reg
                .workspace(id)?
                .ok_or_else(|| format!("unknown caller workspace {id}"))?;
            if !workspace.state.is_active() {
                return Err(format!("caller workspace is {}", workspace.state));
            }
            Some(workspace)
        } else {
            None
        };
        let bound = match caller {
            Some(caller) => self.bound_project(&caller.id)?,
            None => None,
        };
        match rec.spec.workspace.clone() {
            Some(WorkspaceReq::Isolated { base }) => {
                let (workspace, repo_lock) = self
                    .plan_isolated_workspace(
                        rec,
                        parent_workspace.as_ref(),
                        base.as_deref(),
                        source_permits,
                        bound.as_ref(),
                    )
                    .await?;
                Ok((Some(workspace), Some(repo_lock)))
            }
            Some(WorkspaceReq::Shared) => {
                if let Some(workspace) = parent_workspace.as_ref() {
                    if let Some((_, repository)) = &bound {
                        self.require_bound_store(repository, workspace)?;
                    }
                    rec.cwd = self
                        .map_cwd_into_workspace(&rec.spec.cwd, workspace)
                        .await?;
                    rec.workspace_id = Some(workspace.id.clone());
                } else {
                    self.reject_cwd_only_membership(&rec.cwd)?;
                }
                Ok((None, None))
            }
            Some(WorkspaceReq::Join { workspace_id }) => {
                let workspace = self
                    .reg
                    .workspace(&workspace_id)?
                    .ok_or_else(|| format!("unknown workspace {workspace_id}"))?;
                if !workspace.state.is_active() {
                    return Err(format!("workspace is {}", workspace.state));
                }
                self.can_join_workspace(caller, &workspace)?;
                if let Some((_, repository)) = &bound {
                    self.require_bound_store(repository, &workspace)?;
                }
                rec.cwd = self
                    .map_cwd_into_workspace(&rec.spec.cwd, &workspace)
                    .await?;
                rec.workspace_id = Some(workspace_id);
                Ok((None, None))
            }
            None => {
                self.reject_cwd_only_membership(&rec.cwd)?;
                Ok((None, None))
            }
        }
    }

    /// A shared checkout may not be a registered jj workspace. That is a
    /// valid dispatch, but contributes no repository-board membership.
    pub(crate) async fn verified_board_store(
        &self,
        cwd: &Path,
    ) -> Result<Option<crate::workspace::BoardStore>> {
        let (jj, cwd) = (self.cfg.jj.clone(), cwd.to_owned());
        tokio::task::spawn_blocking(move || jj.board_store(&cwd))
            .await
            .map_err(ctx("verify board workspace"))
    }

    /// Owner picker sources: existing board stores and active managed
    /// workspaces within director trees, including pre-board workspaces.
    pub(crate) async fn director_repo_choices(
        &self,
    ) -> Result<
        std::collections::BTreeMap<
            String,
            (
                crate::workspace::BoardStore,
                demi_protocol::daemon::DirectorRepo,
            ),
        >,
    > {
        let mut workspaces = self.reg.workspaces()?;
        workspaces.retain(|w| {
            w.owned
                && w.state == WorkspaceState::Active
                && w.creator_id
                    .as_ref()
                    .and_then(|id| self.reg.tree_root(id).ok())
                    .and_then(|id| self.reg.agent(&id).ok().flatten())
                    .is_some_and(|root| root.is_root_director())
        });
        workspaces.sort_by(|a, b| a.path.cmp(&b.path));
        let known = self.reg.known_board_stores()?;
        let jj = self.cfg.jj.clone();
        tokio::task::spawn_blocking(move || {
            let mut choices = std::collections::BTreeMap::new();
            let mut add = |store: crate::workspace::BoardStore, workspace_path: Option<String>| {
                let key = format!("{}:{}:{}", store.device, store.inode, store.root);
                let choice = demi_protocol::daemon::DirectorRepo {
                    key: key.clone(),
                    repo_root: store.root.clone(),
                    workspace_path,
                };
                choices.entry(key).or_insert((store, choice));
            };
            for w in workspaces {
                if let Some(store) = jj.board_store(&w.path)
                    && Path::new(&store.root) == w.repo_root
                {
                    add(store, w.path.to_str().map(str::to_owned));
                }
            }
            for store in known {
                if jj.board_store(Path::new(&store.root)).as_ref() == Some(&store) {
                    add(store, None);
                }
            }
            choices
        })
        .await
        .map_err(ctx("verify director repository choices"))
    }

    fn in_lightweight_project(&self, member: &AgentId) -> Result<bool> {
        match self.reg.authority(member)? {
            Some(authority) => self.reg.is_lightweight_lead(&authority.lead_id),
            None => Ok(false),
        }
    }

    /// Writes the agent row, then hands off to its actor, which prepares the
    /// workspace and launches. Returns at once (lifecycle `starting`).
    pub async fn spawn(
        self: &Arc<Self>,
        spec: SpawnSpec,
        caller_id: Option<&AgentId>,
    ) -> Result<SpawnResult> {
        self.spawn_internal(spec, caller_id, None, None, false, None)
            .await
    }

    async fn spawn_internal(
        self: &Arc<Self>,
        mut spec: SpawnSpec,
        caller_id: Option<&AgentId>,
        id: Option<AgentId>,
        replacing: Option<AgentId>,
        primary_director: bool,
        director: Option<(Origin, Vec<crate::workspace::BoardStore>)>,
    ) -> Result<SpawnResult> {
        // Spawn limits are budgets and remain later scope. MCP selections are
        // parsed and persisted, but M2-09 owns their launch behavior.
        if spec.limits.is_some() {
            return Err("spawn field `limits` is not supported yet (budgets are later)".into());
        }
        demi_protocol::env::validate_dispatch_env(&spec.env)?;
        // Caller identity is fixed by this connection's successful hello.
        // Never trust parent/origin values supplied in the spawn payload.
        let parent = caller_id
            .map(|id| {
                self.reg
                    .agent(id)?
                    .ok_or_else(|| format!("unknown caller agent {id}"))
            })
            .transpose()?;
        let from_planning_lead = match &parent {
            Some(parent) => self.reg.is_lightweight_lead(&parent.id)?,
            None => false,
        };
        if let Some(lead) = parent.as_ref().filter(|_| from_planning_lead) {
            validate_implementation_spec(&spec)?;
            if lead.role != Role::Worker
                || !self
                    .reg
                    .authority(&lead.id)?
                    .is_some_and(|a| a.lead_id == lead.id)
                || !crate::attach::lightweight_profile(self, lead)?
            {
                return Err(
                    "workspace requests require the registered lightweight project lead".into(),
                );
            }
        }
        if spec.role == Role::Director && director.is_none() {
            return Err(
                "directors are managed by `demi agent director add` and `demi agent director recreate`".into(),
            );
        }
        if caller_id.is_some() && spec.role == Role::Director {
            return Err("an agent cannot dispatch another director".into());
        }
        let (director_origin, explicit_stores) = director.unzip();
        let origin = director_origin.unwrap_or_else(|| {
            parent.as_ref().map_or(Origin::Human, |parent| {
                if parent.role == Role::Director {
                    Origin::Director
                } else {
                    Origin::Agent
                }
            })
        });
        spec.parent_id = caller_id.cloned();
        spec.origin = Some(origin);

        // Canonicalize before placement. Keep the normalized spelling only to
        // detect a symlink that lexically appears inside a managed workspace
        // but resolves outside it.
        let requested_cwd = crate::util::lexical_normalize(&spec.cwd);
        // The bound request must resolve as written, not as if `..` had
        // been interpreted lexically before following symlinks.
        let canonical_input = if let Some(lead) = parent.as_ref().filter(|_| from_planning_lead)
            && self.reg.project_repository(&lead.id)?.is_some()
        {
            &spec.cwd
        } else {
            &requested_cwd
        };
        if !canonical_input.is_absolute() || !canonical_input.is_dir() {
            return Err(format!(
                "cwd {} is not an absolute directory",
                canonical_input.display()
            ));
        }
        spec.cwd = std::fs::canonicalize(canonical_input).map_err(ctx("canonical cwd"))?;
        self.reject_workspace_symlink_escape(&requested_cwd, &spec.cwd)?;
        let explicit_shared = matches!(spec.workspace, Some(WorkspaceReq::Shared));
        // Use the same MCP selection precedence as ordinary dispatch, without
        // inheriting the planning cwd or model/tool choices for implementation.
        if let Some(lead) = parent.as_ref().filter(|_| from_planning_lead) {
            spec.mcp = crate::attach::mcp_selection(&self.cfg, lead, true).cloned();
            if spec.mcp != Some(McpSel::Inherit) {
                spec.env.remove(crate::attach::MCP_SNAPSHOT_ENV);
            }
        }
        let loadout_parent = parent.as_ref().filter(|_| !from_planning_lead);
        resolve_launch_fields(&mut spec, loadout_parent, &self.cfg.defaults);
        if let Some(thinking) = spec.thinking.as_deref() {
            self.cfg.harness.validate_thinking(thinking)?;
        }
        if let Some(tools) = spec.tools.as_deref() {
            self.cfg.harness.validate_tools(tools)?;
        }

        let harness = self.cfg.harness.id();
        if let Some(h) = spec.harness.as_ref().filter(|h| **h != harness) {
            return Err(format!("harness {h:?} is not supported yet"));
        }
        let depth = if spec.role == Role::Director {
            0
        } else if let Some(parent) = &parent {
            parent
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
        let id = match id {
            Some(id) => id,
            None => AgentId(ulid()),
        };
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
        // Keep any source project's permit through pinning and durable
        // admission, including when capacity defers the workspace creation.
        let mut source_permits = Vec::new();
        let (planned_workspace, _placement_repo_lock) = self
            .resolve_placement(&mut rec, parent.as_ref(), &mut source_permits)
            .await?;
        if rec.workspace_id.is_none()
            && let Some(parent) = &parent
            && (from_planning_lead || self.in_lightweight_project(&parent.id)?)
        {
            return Err(
                "lightweight project implementation requires a managed JJ workspace".into(),
            );
        }
        // Isolated placement pins its canonical writer store at dispatch time,
        // before any queue decision. Other modes use their selected workspace
        // (if any); shared unmanaged work does not consume a writer slot.
        let repo = match planned_workspace.as_ref() {
            Some(workspace) => Some(workspace.repo_root.clone()),
            None => self.writer_repo(&rec).await?,
        };
        let board_store = if !parent.as_ref().is_some_and(AgentRecord::is_root_director) {
            None
        } else if let Some(root) = &repo {
            crate::workspace::BoardStore::at_owner(root)
        } else if explicit_shared {
            self.verified_board_store(&rec.cwd).await?
        } else {
            None
        };
        let intent = LaunchIntent {
            prompt: spec.task.map(|text| Prompt {
                text,
                mode: demi_protocol::daemon::SendMode::Auto,
                origin,
            }),
            followups: Vec::new(),
        };
        // Publish new cache user claims (including queued joins and external
        // shared checkouts) on the same side of the prune gate as allocation.
        // Registration uses repo -> cache -> admission, never the reverse.
        let _cache_guard = if rec.role == Role::Worker {
            Some(self.cache_gate.lock().await)
        } else {
            None
        };
        let _gate = self.admission.lock().unwrap();
        self.require_open()?;
        // Only the primary is exempt from `max_running`; peers queue like workers.
        let admitted =
            primary_director || (self.reg.queue()?.is_empty() && self.capacity(repo.as_deref())?);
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
            self.reg.insert_scheduled_agent_with_workspace(
                &rec,
                repo.as_deref(),
                (!admitted).then_some(&intent),
                planned_workspace.as_ref(),
                primary_director,
                (
                    board_store.as_ref(),
                    explicit_stores.as_deref().unwrap_or_default(),
                ),
            )?;
        }
        if admitted {
            let handle = agent::start(self.clone(), id.clone(), Boot::Launch(intent));
            self.agents.lock().unwrap().insert(id.clone(), handle);
        }
        self.publish_row(&id);
        Ok(SpawnResult { id, name })
    }

    /// Reconcile previous processes without adopting their pipes or reducing
    /// their journal into live state. Query-only history still reads it.
    async fn reconcile(self: &Arc<Self>) -> Result<()> {
        self.reg.reconcile_return_notes()?;
        let rows = self.reg.agents()?;
        // After a hard daemon crash, guards receive EOF at once but can still
        // be reaping. Give them one shared cleanup window before admitting
        // work. Unknown proof after that window stays a per-writer veto.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline
            && rows.iter().any(|rec| {
                let dir = self.cfg.paths.agent_dir(&rec.id);
                let headless = writer::active_generation(&dir).is_ok_and(|g| match g {
                    Some(g) => g.starts_with("headless-"),
                    None => matches!(rec.lifecycle, Lifecycle::Starting | Lifecycle::Running),
                });
                headless && writer::held(&dir).is_ok_and(|held| held)
            })
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        for rec in rows {
            let id = &rec.id;
            if matches!(
                rec.lifecycle,
                Lifecycle::Starting | Lifecycle::Running | Lifecycle::Attached
            ) && self.reg.admission_repo(id)?.is_none()
                && let Some(repo) = self.writer_repo(&rec).await?
            {
                self.reg.remember_repo(id, &repo)?;
            }
            let mut handoff_failed = false;
            if let Some(mut lease) = self.reg.lease(id)? {
                if lease.status.state == LeaseState::Attached {
                    // Older daemons committed the lease before updating the row.
                    // Repair that split once, before the actor watches the lease.
                    if rec.lifecycle != Lifecycle::Attached {
                        self.reg.set_lifecycle(id, &Lifecycle::Attached)?;
                    }
                    // Only zmx owns this writer; the actor polls the lease.
                    self.handle(id)?;
                    continue;
                }
                if matches!(
                    lease.status.state,
                    LeaseState::Releasing | LeaseState::Resuming
                ) {
                    lease.status.state = LeaseState::Failed;
                    lease.status.notice = Some("demid stopped during the attach handoff".into());
                    self.reg.save_lease(id, &lease)?;
                    handoff_failed = true;
                }
            }
            if handoff_failed
                || matches!(
                    rec.lifecycle,
                    Lifecycle::Starting | Lifecycle::Running | Lifecycle::Attached
                )
                || rec.stop_intent.is_some()
            {
                let dir = self.cfg.paths.agent_dir(id);
                let launch = self.reg.latest_launch(id)?;
                let generation = launch.as_ref().map(|l| format!("headless-{}", l.n));
                let evidence = (|| -> Result<_> {
                    let active = writer::active_generation(&dir).map_err(ctx("writer fence"))?;
                    let proof = match generation.as_deref() {
                        Some(g) => writer::proof(&dir, g).map_err(ctx("writer proof"))?,
                        None => None,
                    };
                    Ok((self.writer_busy(id)?, active, proof))
                })();
                let (busy, active, proof) = evidence.unwrap_or_else(|error| {
                    eprintln!("demid: {id}: writer evidence unavailable: {error}");
                    (true, None, None)
                });
                let stop = rec.stop_intent.as_ref().map(StopIntent::terminal_lifecycle);
                let no_spawn = proof == Some(Proof::NoSpawn)
                    || (matches!(rec.lifecycle, Lifecycle::Starting)
                        && !busy
                        && proof.is_none()
                        && (generation.is_none() || active != generation));
                let lifecycle = if matches!(
                    rec.lifecycle,
                    Lifecycle::Stopped(StopReason::RateLimited { .. })
                ) && !matches!(stop, Some(Lifecycle::Stopped(StopReason::User)))
                {
                    // Rate-limit cleanup uses the park intent to close stdin,
                    // not to override the durable terminal reason.
                    rec.lifecycle.clone()
                } else if matches!(rec.lifecycle, Lifecycle::Running)
                    && rec.run_status == RunStatus::RateLimited
                    && !matches!(stop, Some(Lifecycle::Stopped(StopReason::User)))
                {
                    Lifecycle::Stopped(StopReason::RateLimited { resets_at: None })
                } else if let Some(stopped) = stop {
                    stopped
                } else if no_spawn && !handoff_failed {
                    if let Some(ws) = &rec.workspace_id
                        && self
                            .reg
                            .workspace(ws)?
                            .is_some_and(|w| w.state == WorkspaceState::Creating)
                    {
                        self.reg.set_workspace_state(ws, WorkspaceState::Failed)?;
                    }
                    self.reg.set_status(id, RunStatus::Idle)?;
                    Lifecycle::Failed {
                        message: "demid stopped before the agent started".into(),
                    }
                } else {
                    // An observed mid-turn status is more specific than the
                    // pending-input marker. Before the first event, Starting
                    // must not hide that a prompt may already be in Pi.
                    let status = if rec.run_status.is_mid_turn() {
                        rec.run_status
                    } else {
                        rec.last_status_before_interrupt.unwrap_or(rec.run_status)
                    };
                    self.reg
                        .set_last_status_before_interrupt(id, Some(status))?;
                    let message = if handoff_failed {
                        "demid stopped during the attach handoff"
                    } else if busy {
                        "demid stopped; previous writer cleanup has not been proved"
                    } else {
                        "demid stopped while the harness was running"
                    };
                    Lifecycle::Interrupted {
                        reason: Some(message.into()),
                    }
                };
                if rec.lifecycle != Lifecycle::Starting
                    || !self.reg.hold_opening(id, &rec.lifecycle, &lifecycle)?
                {
                    self.reg.set_lifecycle(id, &lifecycle)?;
                }
                if !busy {
                    self.reg.set_stop_intent(id, None)?;
                }
            }
            self.reg.expire_requests(id)?;
        }
        Ok(())
    }
}

pub(crate) fn validate_implementation_spec(spec: &SpawnSpec) -> Result<()> {
    if spec.role != Role::Worker
        || spec.task.as_ref().is_none_or(|task| task.trim().is_empty())
        || !spec.cwd.is_absolute()
        || !matches!(&spec.workspace, Some(WorkspaceReq::Isolated { base })
            if base.as_ref().is_none_or(|base| !base.trim().is_empty()))
        || spec.name.is_some()
        || spec.parent_id.is_some()
        || spec.origin.is_some()
        || spec.harness.is_some()
        || spec.model.is_some()
        || spec.thinking.is_some()
        || spec.tools.is_some()
        || spec.mcp.is_some()
        || spec.limits.is_some()
        || spec.no_queue
    {
        return Err("request_workspace requires a worker task, absolute JJ source, and isolated workspace with optional base; launch overrides are not allowed".into());
    }
    if !spec.env.is_empty()
        && (spec.env.len() != 1
            || !spec
                .env
                .get(crate::attach::MCP_SNAPSHOT_ENV)
                .is_some_and(|value| valid_mcp_snapshot(value)))
    {
        return Err("request_workspace accepts only a bounded MCP enabled-server snapshot".into());
    }
    Ok(())
}

/// Allow only the supported extension's v1 names and identities onto the
/// otherwise fixed planning request; never accept server definitions or creds.
fn valid_mcp_snapshot(value: &str) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Snapshot {
        version: u8,
        servers: Vec<Server>,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Server {
        name: String,
        identity: String,
    }
    value.len() <= 16 * 1024
        && serde_json::from_str::<Snapshot>(value).is_ok_and(|snapshot| {
            snapshot.version == 1
                && snapshot.servers.len() <= 256
                && snapshot.servers.into_iter().all(|server| {
                    !server.name.trim().is_empty()
                        && !server.name.chars().any(char::is_control)
                        && server.identity.len() == 16
                        && server
                            .identity
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
        })
}

/// Fill unset launch fields: explicit dispatch → the caller's persisted
/// selection → `[defaults]` config → harness default (owner).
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
            // A worker's default child shares the caller's exact managed
            // workspace when one exists. `Shared` is placement, not an
            // implicit join by the child's cwd; explicit `Join` has separate
            // project-subtree authorization below.
            Some(record) if record.role != Role::Director => Some(WorkspaceReq::Shared),
            // The director's shared data directory is not a workspace to
            // inherit: its children (and the owner's) take the config default.
            _ => config.workspace.map(workspace_request),
        };
    }
    if spec.mcp.is_none() {
        spec.mcp = parent
            .and_then(|record| record.spec.mcp.clone())
            .or_else(|| config.mcp.clone())
            .or(Some(demi_protocol::agent::McpSel::Inherit));
    }
}

fn workspace_request(workspace: crate::config::DefaultWorkspace) -> WorkspaceReq {
    use crate::config::DefaultWorkspace;
    match workspace {
        DefaultWorkspace::Isolated => WorkspaceReq::Isolated { base: None },
        DefaultWorkspace::Shared | DefaultWorkspace::Inherit => WorkspaceReq::Shared,
    }
}

/// Lines of the harness's stderr kept in an interrupted agent's reason.
const STDERR_TAIL: usize = 20;
/// Bytes read from the end of the stderr log for that tail.
const STDERR_TAIL_MAX_BYTES: u64 = 16 << 10;

/// How launch `n`, whose process is gone, ended. A requested stop (`stop`,
/// its terminal lifecycle) holds only when the harness exited, judged by its
/// exit receipt's existence (`exited`). Any other end was unrequested:
/// `exited` when clean, else `interrupted` with the [`crash_reason`]; the
/// caller records the run status an interruption cut short.
pub(crate) fn conclude_launch(
    agent_dir: &Path,
    n: u32,
    exited: bool,
    stop: Option<Lifecycle>,
    exit: Option<&ExitReceipt>,
) -> Lifecycle {
    match stop {
        Some(lifecycle) if exited => lifecycle,
        _ => match crash_reason(agent_dir, n, exit) {
            None => Lifecycle::Exited,
            reason => Lifecycle::Interrupted { reason },
        },
    }
}

/// Why launch `n` ended abnormally: its exit code or signal (or a missing
/// exit record) plus the tail of `stderr.<n>.log`. None for a clean exit.
pub(crate) fn crash_reason(agent_dir: &Path, n: u32, exit: Option<&ExitReceipt>) -> Option<String> {
    let head = match exit {
        None => "the harness ended without a proved exit".to_owned(),
        Some(e) => match (e.code, e.signal.as_deref()) {
            (Some(0), _) => return None,
            (Some(code), _) => format!("exit code {code}"),
            (None, Some(sig)) => format!("killed by {sig}"),
            (None, None) => format!("ended abnormally: {}", serde_json::json!(e.other)),
        },
    };
    // Read at most STDERR_TAIL_MAX_BYTES, not the whole log (which may be arbitrarily large).
    let stderr = (|| -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(agent_dir.join(crate::paths::stderr_log(n)))?;
        let start = file.metadata()?.len().saturating_sub(STDERR_TAIL_MAX_BYTES);
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        file.take(STDERR_TAIL_MAX_BYTES).read_to_end(&mut tail)?;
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
    crate::paths::private_dir(&cfg.paths.runtime)?;
    crate::util::private_dirs(&cfg.paths.state)?;
    crate::util::private_dirs(&cfg.paths.state.join("agents"))?;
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
    let result = rt.block_on(async move {
        let mut terminated =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .map_err(ctx("register SIGTERM"))?;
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
        let (artifacts, viewer) = crate::artifacts::Artifacts::open(&cfg, &reg).await;
        let d = Arc::new(Daemon {
            cfg,
            reg,
            bus: broadcast::channel(EVENT_BROADCAST_CAPACITY).0,
            notifications,
            push: Arc::default(),
            agents: Mutex::new(HashMap::new()),
            admission: Mutex::new(()),
            shutdown: watch::channel(false).0,
            cache_gate: AsyncMutex::new(()),
            director_lock: AsyncMutex::new(()),
            repo_locks: Mutex::default(),
            started: Instant::now(),
            deliveries: crate::delivery::Router::default(),
            panels: Default::default(),
            artifacts,
        });
        tokio::select! {
            biased;
            _ = terminated.recv() => {
                d.begin_shutdown();
                d.await_shutdown().await;
                let _ = std::fs::remove_file(&sock);
                return Ok(());
            }
            result = d.reconcile() => result?,
        }
        let viewer = viewer
            .map(|listener| tokio::spawn(crate::artifacts::Artifacts::serve(d.clone(), listener)));
        d.push.start(&d);
        d.push.check(&d, Instant::now());
        // Queued intents are explicit pending requests, not interrupted turns.
        d.drain_queue();
        // A periodic drain admits queued work after a [limits] edit (the
        // drain re-reads config.toml) or any slot release no event reported.
        let drainer = d.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(drainer.cfg.recheck(QUEUE_RECHECK)).await;
                drainer.drain_queue();
                drainer.push.check(&drainer, Instant::now());
                #[cfg(feature = "integration-test-support")]
                if let Some(checks) = &drainer.cfg.test_checks
                    && drainer.push.publications_finished()
                {
                    (checks.after_push_drain)();
                }
            }
        });
        crate::delivery::start(d.clone());
        // Retention is metadata-driven and never reads finished logs. Sweep
        // once on startup, then hourly; protect every unresolved writer/active lease.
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
                tokio::time::sleep(RETENTION_SWEEP_INTERVAL).await;
            }
        });
        eprintln!("demid: ready on {}", sock.display());
        let mut shutdown = d.shutdown_signal();
        tokio::select! {
            biased;
            _ = terminated.recv() => d.begin_shutdown(),
            _ = crate::server::serve(d.clone(), listener) => d.begin_shutdown(),
            _ = shutdown.wait_for(|closing| *closing) => {},
        }
        // Keep existing connection writers scheduled for the shutdown RPC reply,
        // even if there are no actors to drain.
        tokio::join!(
            d.await_shutdown(),
            tokio::time::sleep(Duration::from_millis(50)),
            async {
                if let Some(viewer) = viewer {
                    let _ = viewer.await;
                }
            }
        );
        let _ = std::fs::remove_file(&sock);
        Ok(())
    });
    rt.shutdown_timeout(Duration::from_millis(100));
    result
}

#[cfg(test)]
mod crash_tests {
    use super::crash_reason;
    use demi_protocol::attach::ExitReceipt;
    use serde_json::{Value, json};

    fn receipt(value: Value) -> ExitReceipt {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_clean_exit_is_no_crash_and_a_crash_keeps_its_stderr_tail() {
        let dir = tempfile::tempdir().unwrap();
        let clean = receipt(json!({"code": 0}));
        assert_eq!(crash_reason(dir.path(), 1, Some(&clean)), None);
        let nonzero = receipt(json!({"code": 2}));
        assert_eq!(
            crash_reason(dir.path(), 1, Some(&nonzero)).as_deref(),
            Some("exit code 2")
        );
        let error_only = receipt(json!({"error": "legacy failure"}));
        assert_eq!(
            crash_reason(dir.path(), 1, Some(&error_only)).as_deref(),
            Some("ended abnormally: {\"error\":\"legacy failure\"}")
        );
        let lines: Vec<String> = (0..25).map(|n| format!("line {n}")).collect();
        std::fs::write(dir.path().join("stderr.1.log"), lines.join("\n\n")).unwrap();
        let signalled = receipt(json!({"code": null, "signal": "SIGSEGV"}));
        let reason = crash_reason(dir.path(), 1, Some(&signalled)).unwrap();
        assert_eq!(
            reason,
            format!("killed by SIGSEGV\n{}", lines[5..].join("\n"))
        );
        assert!(
            crash_reason(dir.path(), 1, None)
                .unwrap()
                .starts_with("the harness ended without")
        );
        std::fs::write(dir.path().join("stderr.1.log"), "x".repeat(1 << 20)).unwrap();
        let failure = receipt(json!({"code": 1}));
        let reason = crash_reason(dir.path(), 1, Some(&failure)).unwrap();
        assert_eq!(reason.len(), "exit code 1\n".len() + (16 << 10));
    }
}

#[cfg(test)]
#[path = "integration_tests.rs"]
mod integration_tests;

#[cfg(test)]
#[path = "test_support.rs"]
pub(crate) mod test_support;

#[cfg(test)]
mod tests {
    use super::test_support::{daemon, director_record, record, scratch_daemon};
    use super::*;
    use demi_protocol::daemon::StopMode;
    use demi_protocol::ids::Timestamp;
    use serde_json::json;

    #[tokio::test]
    async fn peer_director_creation_persists_seed_origin_and_uses_a_distinct_root() {
        let (_temp, mut d) = scratch_daemon();
        Arc::get_mut(&mut d).unwrap().cfg.limits =
            Arc::new(crate::config::LiveLimits::fixed(crate::config::Limits {
                max_running: std::num::NonZeroU32::new(1).unwrap(),
                ..crate::config::Limits::default()
            }));
        let primary = director_record("primary".into());
        d.reg.insert_agent(&primary).unwrap();
        assert_eq!(d.reg.primary_director().unwrap().unwrap().id, primary.id);
        let mut busy = record(AgentId("busy".into()));
        busy.lifecycle = Lifecycle::Running;
        busy.run_status = RunStatus::Thinking;
        d.reg.insert_agent(&busy).unwrap();

        let peer = d
            .create_director(
                "Review".into(),
                Some("Review the implementation".into()),
                Origin::Director,
                Vec::new(),
            )
            .await
            .unwrap();
        let row = d.reg.require_agent(&peer.id).unwrap();
        assert_eq!(row.role, Role::Director);
        assert_eq!(row.parent_id, None);
        assert_eq!(row.depth, 0);
        assert_eq!(row.name, "Review");
        assert_eq!(row.spec.task.as_deref(), Some("Review the implementation"));
        assert_eq!(row.spec.origin, Some(Origin::Director));
        assert_ne!(row.cwd, primary.cwd);
        assert!(row.cwd.is_dir());
        assert_eq!(row.lifecycle, Lifecycle::Queued, "peer honors max_running");
        let (_, _, intent) = d
            .reg
            .queue()
            .unwrap()
            .into_iter()
            .find(|(id, _, _)| id == &peer.id)
            .unwrap();
        assert_eq!(intent.prompt.unwrap().origin, Origin::Director);
        assert_eq!(d.reg.primary_director().unwrap().unwrap().id, primary.id);

        let duplicate = d
            .create_director("Review".into(), None, Origin::Human, Vec::new())
            .await
            .unwrap_err();
        assert!(duplicate.contains("already in use"), "{duplicate}");
        assert!(!duplicate.contains(&peer.id.0));
        assert!(!duplicate.contains(&primary.id.0));
        assert_eq!(
            d.reg
                .agents()
                .unwrap()
                .iter()
                .filter(|a| a.is_root_director())
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn only_peer_directors_can_be_removed_and_history_pruning_is_protected() {
        let (_temp, d) = scratch_daemon();
        let primary = director_record("primary".into());
        let cwd = d.cfg.paths.data.join("directors/peer-cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::write(cwd.join("kept"), "not recursively deleted").unwrap();
        let session = d.cfg.paths.data.join("pi-sessions/peer.jsonl");
        std::fs::create_dir_all(session.parent().unwrap()).unwrap();
        std::fs::write(&session, "harness-owned history").unwrap();
        let mut peer = director_record("peer".into());
        peer.cwd = cwd.clone();
        peer.spec.cwd = cwd.clone();
        peer.session_ref = demi_protocol::agent::SessionRef::Pi {
            session_file: session.clone(),
        };
        let mut child = record(AgentId("child".into()));
        child.parent_id = Some(peer.id.clone());
        child.spec.parent_id = child.parent_id.clone();
        d.reg.insert_agent(&primary).unwrap();
        d.reg.primary_director().unwrap();
        d.reg.insert_agent(&peer).unwrap();
        assert!(
            d.remove(&primary.id, RemoveWorkspace::Keep)
                .await
                .unwrap_err()
                .contains("primary director cannot be removed")
        );
        d.reg.insert_agent(&child).unwrap();
        assert!(
            d.remove(&peer.id, RemoveWorkspace::Keep)
                .await
                .unwrap_err()
                .contains("still has children")
        );
        d.remove(&child.id, RemoveWorkspace::Keep).await.unwrap();

        let agent_dir = d.cfg.paths.agent_dir(&peer.id);
        std::fs::create_dir_all(&agent_dir).unwrap();
        d.reg.insert_launch(&peer.id, 1).unwrap();
        for file in [
            crate::paths::events_log(1),
            crate::paths::stderr_log(1),
            crate::paths::exit_json(1),
            crate::paths::launch_json(1),
        ] {
            std::fs::write(agent_dir.join(file), "known launch artifact").unwrap();
        }
        d.remove(&peer.id, RemoveWorkspace::Keep).await.unwrap();

        assert!(d.reg.agent(&primary.id).unwrap().is_some());
        assert!(d.reg.agent(&peer.id).unwrap().is_none());
        assert!(
            cwd.join("kept").is_file(),
            "unknown cwd contents are retained"
        );
        assert!(session.is_file(), "Pi session files are never deleted");
        for file in [
            crate::paths::events_log(1),
            crate::paths::stderr_log(1),
            crate::paths::exit_json(1),
            crate::paths::launch_json(1),
        ] {
            assert!(
                !agent_dir.join(file).exists(),
                "known launch artifacts are pruned"
            );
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
            ("DEMI_HEADLESS".into(), "stale".into()),
            ("DEMI_PARENT_ID".into(), "spoof-parent".into()),
        ]);
        let cache = temp.path().canonicalize().unwrap().join("cache");
        crate::util::private_dirs(&cache.join("scratch")).unwrap();
        crate::util::private_dirs(&cache.join("tmp")).unwrap();
        let places = crate::config::Places {
            cache: Some(cache.clone()),
            ..Default::default()
        };
        let env = crate::attach::env(&cfg, &rec, true, &places, false).unwrap();
        assert_eq!(env["DEMI_CACHE_DIR"], cache.display().to_string());
        assert_eq!(
            env["CARGO_TARGET_DIR"],
            cache.join("target").display().to_string()
        );
        assert_eq!(env["FROM_DISPATCH"], "config");
        assert_eq!(env["DEMI_AGENT_ID"], "A1");
        assert_eq!(env["DEMI_HEADLESS"], "1");
        assert_eq!(env["DEMI_PARENT_ID"], "");
        // No cache: no DEMI_CACHE_DIR (the shim removes an inherited one) and
        // no variable that needs it.
        let env = crate::attach::env(&cfg, &rec, true, &Default::default(), false).unwrap();
        assert!(!env.contains_key("DEMI_CACHE_DIR"));
        assert!(!env.contains_key("CARGO_TARGET_DIR"));
        assert_eq!(env["PLAIN"], "x");

        rec.parent_id = Some(AgentId("actual-parent".into()));
        let env = crate::attach::env(&cfg, &rec, false, &Default::default(), false).unwrap();
        assert_eq!(env["DEMI_HEADLESS"], "");
        assert_eq!(env["DEMI_PARENT_ID"], "actual-parent");
    }

    #[tokio::test]
    async fn spawn_budgets_remain_rejected_without_recording_an_agent() {
        let (temp, d) = scratch_daemon();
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
            Some(WorkspaceReq::Shared),
            "a worker's default child shares its caller-owned workspace"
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

        // Configured `inherit` shares the dispatching agent's managed
        // workspace; only an explicit Join carries a workspace id.
        let inherit_default = Defaults {
            workspace: Some(DefaultWorkspace::Inherit),
            ..Defaults::default()
        };
        let mut joined: SpawnSpec =
            serde_json::from_value(json!({"role":"worker", "cwd":"/repo"})).unwrap();
        resolve_launch_fields(&mut joined, Some(&parent), &inherit_default);
        assert_eq!(joined.workspace, Some(WorkspaceReq::Shared));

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

        // An isolated worker's default child shares its workspace, whatever
        // the parent's dispatch base or the configured default.
        for config in [&Defaults::default(), &isolated_default] {
            assert_eq!(
                child(&parent, plain.clone(), config),
                Some(WorkspaceReq::Shared)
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
        // A worker that explicitly joined a workspace shares its resolved
        // membership with default children.
        let mut joined = parent.clone();
        joined.spec.workspace = Some(WorkspaceReq::Join {
            workspace_id: WorkspaceId("joined-ws".into()),
        });
        joined.workspace_id = Some(WorkspaceId("joined-ws".into()));
        assert_eq!(
            child(&joined, plain.clone(), &Defaults::default()),
            Some(WorkspaceReq::Shared)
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

    #[test]
    fn explicit_join_is_limited_to_creator_subtree_and_project_lead() {
        let (_temp, d) = scratch_daemon();
        let mut director = record(AgentId("director".into()));
        director.role = Role::Director;
        director.spec.role = Role::Director;
        director.depth = 0;
        let mut lead = record(AgentId("lead".into()));
        lead.parent_id = Some(director.id.clone());
        lead.spec.parent_id = lead.parent_id.clone();
        lead.workspace_id = Some(WorkspaceId("lead-ws".into()));
        let mut child = record(AgentId("child".into()));
        child.parent_id = Some(lead.id.clone());
        child.workspace_id = Some(WorkspaceId("child-ws".into()));
        let mut sibling = record(AgentId("sibling".into()));
        sibling.parent_id = Some(lead.id.clone());
        sibling.workspace_id = Some(WorkspaceId("sibling-ws".into()));
        let mut outsider = record(AgentId("outsider".into()));
        outsider.workspace_id = Some(WorkspaceId("other-ws".into()));
        for agent in [&director, &lead, &child, &sibling, &outsider] {
            d.reg.insert_agent(agent).unwrap();
        }
        let workspace =
            |id: &str, creator_id: Option<AgentId>, project_lead_id: Option<AgentId>| {
                WorkspaceRecord {
                    id: WorkspaceId(id.into()),
                    repo_root: "/repo".into(),
                    path: format!("/managed/{id}").into(),
                    jj_name: format!("demi-{id}"),
                    base: "trunk()".into(),
                    base_commit: Some("a".repeat(40)),
                    colocated: Some(false),
                    source_root: Some("/repo".into()),
                    creator_id,
                    project_lead_id,
                    owned: true,
                    state: WorkspaceState::Active,
                }
            };
        let lead_ws = workspace("lead-ws", Some(lead.id.clone()), Some(lead.id.clone()));
        let child_ws = workspace("child-ws", Some(child.id.clone()), Some(lead.id.clone()));
        let sibling_ws = workspace(
            "sibling-ws",
            Some(sibling.id.clone()),
            Some(lead.id.clone()),
        );
        let other_ws = workspace(
            "other-ws",
            Some(outsider.id.clone()),
            Some(outsider.id.clone()),
        );
        for ws in [&lead_ws, &child_ws, &sibling_ws, &other_ws] {
            d.reg.insert_workspace(ws).unwrap();
        }

        assert!(d.can_join_workspace(Some(&lead), &child_ws).is_ok());
        assert!(d.can_join_workspace(Some(&child), &child_ws).is_ok());
        assert!(d.can_join_workspace(Some(&sibling), &child_ws).is_err());
        assert!(d.can_join_workspace(Some(&lead), &other_ws).is_err());
        assert!(d.can_join_workspace(None, &other_ws).is_ok());
        assert!(d.can_join_workspace(Some(&director), &child_ws).is_ok());
        assert!(d.can_join_workspace(Some(&director), &other_ws).is_err());
        let legacy_ws = workspace("legacy-ws", None, None);
        assert!(
            d.can_join_workspace(Some(&director), &legacy_ws)
                .unwrap_err()
                .contains("no recorded project lineage")
        );
        assert!(d.can_join_workspace(None, &legacy_ws).is_ok());
        assert!(d.can_join_workspace(Some(&lead), &sibling_ws).is_ok());
    }

    #[tokio::test]
    async fn an_unmatched_explicit_join_is_refused_without_cwd_fallback() {
        let (_temp, d) = scratch_daemon();
        let mut spec: SpawnSpec = serde_json::from_value(serde_json::json!({
            "role":"worker",
            "cwd":"/unused"
        }))
        .unwrap();
        spec.workspace = Some(WorkspaceReq::Join {
            workspace_id: WorkspaceId("missing-workspace".into()),
        });
        let mut agent = record(AgentId("joiner".into()));
        spec.parent_id = None;
        agent.spec = spec;
        agent.cwd = "/unused".into();
        let error = d
            .resolve_placement(&mut agent, None, &mut Vec::new())
            .await
            .unwrap_err();
        assert!(
            error.contains("unknown workspace missing-workspace"),
            "{error}"
        );
        assert!(agent.workspace_id.is_none());
        assert_eq!(agent.cwd, PathBuf::from("/unused"));
    }

    #[test]
    fn cwd_cannot_grant_workspace_membership_or_escape_through_symlinks() {
        let (temp, d) = scratch_daemon();
        let root = temp.path().join("managed");
        let workspace_path = root.join("project");
        let external = temp.path().join("outside");
        std::fs::create_dir_all(&workspace_path).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        std::fs::create_dir(workspace_path.join("inside")).unwrap();
        std::os::unix::fs::symlink(&external, workspace_path.join("escape")).unwrap();
        let workspace = WorkspaceRecord {
            id: WorkspaceId("project".into()),
            repo_root: "/repo".into(),
            path: workspace_path.clone(),
            jj_name: "demi-project".into(),
            base: "trunk()".into(),
            base_commit: Some("a".repeat(40)),
            colocated: Some(false),
            source_root: Some("/repo".into()),
            creator_id: Some(AgentId("lead".into())),
            project_lead_id: Some(AgentId("lead".into())),
            owned: true,
            state: WorkspaceState::Active,
        };
        d.reg.insert_workspace(&workspace).unwrap();
        assert!(
            d.reject_workspace_symlink_escape(
                &workspace_path.join("escape"),
                &std::fs::canonicalize(&external).unwrap(),
            )
            .unwrap_err()
            .contains("symlink escape")
        );
        assert!(
            d.reject_cwd_only_membership(
                &std::fs::canonicalize(workspace_path.join("inside")).unwrap()
            )
            .unwrap_err()
            .contains("select workspace=join")
        );
        assert!(
            d.reject_cwd_only_membership(&std::fs::canonicalize(&external).unwrap())
                .is_ok()
        );
    }

    #[tokio::test]
    async fn reconcile_preserves_stop_intent_but_unproved_writer_still_blocks() {
        for mode in [StopMode::Park, StopMode::Kill] {
            for proved in [true, false] {
                let (_temp, d) = scratch_daemon();
                let mut rec = record(AgentId("receipt".into()));
                rec.lifecycle = Lifecycle::Running;
                rec.run_status = RunStatus::Thinking;
                d.reg.insert_agent(&rec).unwrap();
                d.reg.insert_launch(&rec.id, 7).unwrap();
                d.reg.set_stop_intent(&rec.id, Some(mode)).unwrap();
                let dir = d.cfg.paths.agent_dir(&rec.id);
                std::fs::create_dir_all(&dir).unwrap();
                let lock = writer::acquire(&dir).unwrap();
                writer::arm(&lock, &dir, "headless-7").unwrap();
                if proved {
                    writer::resolve(&lock, &dir, "headless-7", Proof::Reaped).unwrap();
                }
                drop(lock);

                d.reconcile().await.unwrap();

                let updated = d.reg.require_agent(&rec.id).unwrap();
                let expected = if mode == StopMode::Park {
                    Lifecycle::Parked { auto: None }
                } else {
                    Lifecycle::Stopped(StopReason::User)
                };
                assert_eq!(updated.lifecycle, expected);
                assert_eq!(d.writer_busy(&rec.id), Ok(!proved));
                assert_eq!(updated.stop_intent.is_none(), proved);
            }
        }
    }

    #[tokio::test]
    async fn reconcile_keeps_rate_limit_during_its_park_cleanup() {
        for lifecycle in [
            Lifecycle::Running,
            Lifecycle::Stopped(StopReason::RateLimited { resets_at: None }),
        ] {
            let (_temp, d) = scratch_daemon();
            let mut rec = record(AgentId("limited".into()));
            rec.lifecycle = lifecycle;
            rec.run_status = RunStatus::RateLimited;
            d.reg.insert_agent(&rec).unwrap();
            d.reg
                .set_stop_intent(&rec.id, Some(StopMode::Park))
                .unwrap();
            d.reconcile().await.unwrap();
            assert_eq!(
                d.reg.require_agent(&rec.id).unwrap().lifecycle,
                Lifecycle::Stopped(StopReason::RateLimited { resets_at: None })
            );
        }
    }

    #[tokio::test]
    async fn reconcile_never_treats_cleanup_exit_as_natural_and_keeps_pending_prompt_status() {
        let (_temp, d) = scratch_daemon();
        let mut rec = record(AgentId("pending".into()));
        rec.lifecycle = Lifecycle::Running;
        rec.run_status = RunStatus::Idle;
        rec.last_status_before_interrupt = Some(RunStatus::Thinking);
        d.reg.insert_agent(&rec).unwrap();
        d.reg.insert_launch(&rec.id, 1).unwrap();
        let dir = d.cfg.paths.agent_dir(&rec.id);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = writer::acquire(&dir).unwrap();
        writer::arm(&lock, &dir, "headless-1").unwrap();
        writer::resolve(&lock, &dir, "headless-1", Proof::Reaped).unwrap();
        drop(lock);
        std::fs::write(dir.join(crate::paths::exit_json(1)), r#"{"code":0}"#).unwrap();

        d.reconcile().await.unwrap();

        let updated = d.reg.require_agent(&rec.id).unwrap();
        assert!(matches!(updated.lifecycle, Lifecycle::Interrupted { .. }));
        assert_eq!(
            updated.last_status_before_interrupt,
            Some(RunStatus::Thinking)
        );
        assert!(d.existing_handle(&rec.id).is_none());
    }

    #[tokio::test]
    async fn finished_launches_create_no_replay_tasks_or_resident_history() {
        let (_temp, d) = scratch_daemon();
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
    async fn removing_a_failed_workspace_without_a_directory_clears_its_intent() {
        let (_temp, d) = scratch_daemon();
        let mut rec = record(AgentId("NO-WORKSPACE-DIR".into()));
        let workspace = WorkspaceRecord {
            id: WorkspaceId("no-workspace-dir".into()),
            repo_root: d.cfg.paths.data.clone(),
            path: d.cfg.paths.workspaces().join("repo/no-workspace-dir"),
            jj_name: "demi-no-workspace-dir".into(),
            base: "trunk()".into(),
            base_commit: None,
            colocated: None,
            source_root: Some(d.cfg.paths.data.clone()),
            creator_id: Some(rec.id.clone()),
            project_lead_id: Some(rec.id.clone()),
            owned: false,
            state: WorkspaceState::Failed,
        };
        rec.workspace_id = Some(workspace.id.clone());
        d.reg.insert_agent(&rec).unwrap();
        d.reg.insert_workspace(&workspace).unwrap();
        assert!(!workspace.path.exists());

        let result = d.remove(&rec.id, RemoveWorkspace::Keep).await.unwrap();

        assert_eq!(result.workspace_path, None);
        assert_eq!(result.workspace_id, Some(workspace.id.clone()));
        assert_eq!(
            d.reg.workspace(&workspace.id).unwrap().unwrap().state,
            WorkspaceState::Forgotten
        );
        assert!(d.reg.agent(&rec.id).unwrap().is_none());
    }

    #[tokio::test]
    async fn removing_a_stopped_queued_workspace_without_a_directory_clears_its_intent() {
        let (_temp, d) = scratch_daemon();
        let mut rec = record(AgentId("QUEUED-NO-WORKSPACE-DIR".into()));
        let workspace = WorkspaceRecord {
            id: WorkspaceId("queued-no-workspace-dir".into()),
            repo_root: d.cfg.paths.data.clone(),
            path: d
                .cfg
                .paths
                .workspaces()
                .join("repo/queued-no-workspace-dir"),
            jj_name: "demi-queued-no-workspace-dir".into(),
            base: "trunk()".into(),
            base_commit: Some("a".repeat(40)),
            colocated: None,
            source_root: Some(d.cfg.paths.data.clone()),
            creator_id: Some(rec.id.clone()),
            project_lead_id: Some(rec.id.clone()),
            owned: false,
            state: WorkspaceState::Creating,
        };
        rec.workspace_id = Some(workspace.id.clone());
        d.reg.insert_agent(&rec).unwrap();
        d.reg.insert_workspace(&workspace).unwrap();

        let result = d.remove(&rec.id, RemoveWorkspace::Keep).await.unwrap();

        assert_eq!(result.workspace_path, None);
        assert_eq!(
            d.reg.workspace(&workspace.id).unwrap().unwrap().state,
            WorkspaceState::Forgotten
        );
        assert!(d.reg.agent(&rec.id).unwrap().is_none());
    }

    #[tokio::test]
    async fn removal_never_deletes_a_workspace_outside_the_owned_root() {
        let (temp, d) = scratch_daemon();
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
                source_root: Some(outside.clone()),
                creator_id: Some(rec.id.clone()),
                project_lead_id: Some(rec.id.clone()),
                owned: true,
                state: WorkspaceState::Active,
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
    async fn launch_rechecks_workspace_under_the_forget_lock() {
        let (_temp, d) = scratch_daemon();
        let mut rec = record(AgentId("RACING-LAUNCH".into()));
        let owner = d.cfg.paths.data.join("owner");
        let linked = d.cfg.paths.data.join("linked");
        std::fs::create_dir_all(owner.join(".jj/repo")).unwrap();
        std::fs::create_dir_all(linked.join(".jj")).unwrap();
        std::fs::write(linked.join(".jj/repo"), "../../owner/.jj/repo").unwrap();
        let ws = crate::registry::WorkspaceRecord {
            id: WorkspaceId("racing-forget".into()),
            repo_root: linked, // older rows could name a linked source
            path: d.cfg.paths.workspaces().join("repo/racing-forget"),
            jj_name: "racing-forget".into(),
            base: "trunk()".into(),
            base_commit: None,
            colocated: None,
            source_root: None,
            creator_id: Some(rec.id.clone()),
            project_lead_id: Some(rec.id.clone()),
            owned: true,
            state: WorkspaceState::Active,
        };
        std::fs::create_dir_all(&ws.path).unwrap();
        d.reg.insert_workspace(&ws).unwrap();
        rec.workspace_id = Some(ws.id.clone());
        rec.cwd = ws.path.clone();
        let forget_lock = d.repo_lock(&owner.canonicalize().unwrap()).await;
        let waiting = d.lock_launch_workspace(&rec);
        tokio::pin!(waiting);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut waiting)
                .await
                .is_err()
        );
        d.reg.forget_workspace(&ws.id).unwrap();
        drop(forget_lock);
        assert!(
            waiting
                .await
                .unwrap_err()
                .contains("workspace is forgotten")
        );
    }

    #[tokio::test]
    async fn free_lock_without_proof_vetoes_remove_forget_and_launch() {
        let (_temp, d) = scratch_daemon();
        let mut rec = record(AgentId("UNPROVED".into()));
        let ws = crate::registry::WorkspaceRecord {
            id: WorkspaceId("protected".into()),
            repo_root: d.cfg.paths.data.clone(),
            path: d.cfg.paths.workspaces().join("repo/protected"),
            jj_name: "protected".into(),
            base: "trunk()".into(),
            base_commit: None,
            colocated: None,
            source_root: Some(d.cfg.paths.data.clone()),
            creator_id: Some(rec.id.clone()),
            project_lead_id: Some(rec.id.clone()),
            owned: true,
            state: WorkspaceState::Active,
        };
        rec.workspace_id = Some(ws.id.clone());
        rec.cwd = ws.path.clone();
        d.reg.insert_agent(&rec).unwrap();
        d.reg.insert_workspace(&ws).unwrap();
        std::fs::create_dir_all(&ws.path).unwrap();
        let dir = d.cfg.paths.agent_dir(&rec.id);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = writer::try_lock(&dir).unwrap();
        writer::arm(&lock, &dir, "headless-1").unwrap();
        drop(lock);
        assert!(!writer::held(&dir).unwrap());
        assert!(d.remove(&rec.id, RemoveWorkspace::Keep).await.is_err());
        assert!(
            d.forget_workspace(&ws, true, None)
                .await
                .unwrap_err()
                .contains("still used")
        );
        assert!(matches!(
            d.reserve_attach(&rec.id, None),
            Err(crate::agent::AttachBeginError::NotAdmitted(message))
                if message.contains("not been proved")
        ));
        assert!(
            d.submit(&rec.id, None, &mut LaunchIntent::default(), true)
                .unwrap_err()
                .contains("not been proved")
        );
        assert!(ws.path.is_dir());
    }

    #[tokio::test]
    async fn removal_and_retention_refuse_active_leases_and_live_shim_locks() {
        let (_temp, d) = scratch_daemon();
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
            .open(dir.join(crate::paths::SHIM_LOCK))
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
        assert!(dir.join(crate::paths::SHIM_LOCK).exists());
    }
}
