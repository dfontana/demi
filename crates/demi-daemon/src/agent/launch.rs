use super::ring::Ring;
use super::{Actor, PI_EXITED_BEFORE_REPLY, Stdio};
use crate::admission::{LaunchIntent, Prompt};
use crate::journal::Journal;
use crate::paths::{events_log, launch_json, stderr_log};
use crate::registry::{AgentRecord, WorkspaceRecord, WorkspaceState};
use crate::util::{Result, canonicalize_or_keep, ctx};
use crate::{attach, guard, workspace};
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Driver;
use demi_protocol::agent::{Lifecycle, RunStatus, WorkspaceReq};
use demi_protocol::attach::LeaseState;
use demi_protocol::daemon::Disposition;
use demi_protocol::ids::{Cursor, WorkspaceId};
use demi_protocol::transcript::Transcript;
use serde_json::json;
use std::path::PathBuf;
use std::process::Stdio as Pipe;
use tokio::process::Command;
use tokio::time::{Duration, timeout};

/// Queued intents always keep every prompt. Only an immediately admitted
/// send retains its last prompt for the caller's correlated receipt.
#[derive(Clone, Copy)]
pub(super) enum LaunchPrompts {
    All,
    RetainLast,
}

impl LaunchPrompts {
    fn for_immediate_launch(self, mut intent: LaunchIntent) -> LaunchIntent {
        if matches!(self, Self::RetainLast) {
            if intent.followups.is_empty() {
                intent.prompt = None;
            } else {
                intent.followups.pop();
            }
        }
        intent
    }
}

impl Actor {
    async fn prepare_workspace(&mut self) -> Result<()> {
        let rec = self.record()?;
        match &rec.spec.workspace {
            Some(WorkspaceReq::Isolated { base }) => {
                self.create_workspace(&rec, base.clone()).await?
            }
            Some(WorkspaceReq::Join { workspace_id }) => {
                let ws = self
                    .d
                    .reg
                    .workspace(workspace_id)?
                    .ok_or_else(|| format!("unknown workspace {workspace_id}"))?;
                if !ws.state.is_active() {
                    return Err(format!("workspace is {}", ws.state));
                }
                // A cwd inside the workspace keeps its place (a subdirectory);
                // any other cwd starts at the workspace root.
                let cwd = crate::util::relative_within(&rec.cwd, &ws.path)
                    .filter(|rel| !rel.as_os_str().is_empty())
                    .map_or_else(|| ws.path.clone(), |rel| ws.path.join(rel));
                self.d.reg.set_cwd(&self.id, &cwd, Some(workspace_id))?;
            }
            Some(WorkspaceReq::Shared) | None => {}
        }
        Ok(())
    }

    pub(super) async fn execute_launch(&mut self, intent: LaunchIntent) -> Result<()> {
        self.d.require_open()?;
        // A queued stop can cancel a reservation before this command arrives.
        if self.record()?.lifecycle != Lifecycle::Starting {
            return Ok(());
        }
        if intent.prepare {
            self.prepare_workspace().await?;
        }
        self.refresh_stale_workspace().await?;
        self.launch().await?;
        let followups = intent.followups;
        if let Some(Prompt { text, mode, origin }) = intent.prompt {
            // Delayed admission must do the same dynamic slash preflight as
            // an immediate send; attach-only commands never become model text.
            // No prompt has been submitted yet on this fresh launch. A refused
            // preflight must not strand its row in Starting forever.
            if text.trim_start().starts_with('/') {
                self.set_run_status(RunStatus::Idle)?;
                self.d.publish_row(&self.id);
            }
            self.send_running_staged(text, mode, origin, Disposition::Sent)
                .await;
        } else {
            self.set_run_status(RunStatus::Idle)?;
            self.d.publish_row(&self.id);
        }
        // Messages sent while queued (or held by a queued stop) follow in
        // order, with their senders' modes, as if they had arrived just
        // after the launch prompt.
        for Prompt { text, mode, origin } in followups {
            self.send_running_staged(text, mode, origin, Disposition::Sent)
                .await;
        }
        Ok(())
    }

    pub(super) async fn relaunch(&mut self, prompt: Option<Prompt>) -> Result<bool> {
        let rec = self.record()?;
        let repo = self.d.writer_repo(&rec).await?;
        let intent = LaunchIntent {
            prepare: self.d.reg.latest_launch(&self.id)?.is_none() && rec.workspace_id.is_none(),
            prompt,
            followups: Vec::new(),
        };
        self.submit_launch(repo.as_deref(), intent, LaunchPrompts::All)
            .await
    }

    /// Admission persists/merges the complete intent before prompt ownership
    /// differs for an immediate send. Workspace planning stays with callers:
    /// send uses the actor's launch number, relaunch queries the registry.
    pub(super) async fn submit_launch(
        &mut self,
        repo: Option<&std::path::Path>,
        mut intent: LaunchIntent,
        prompts: LaunchPrompts,
    ) -> Result<bool> {
        if !self.d.submit(&self.id, repo, &mut intent)? {
            return Ok(false);
        }
        if let Err(error) = self
            .execute_launch(prompts.for_immediate_launch(intent))
            .await
        {
            self.fail(error.clone());
            return Err(error);
        }
        Ok(true)
    }

    /// Intent first: the workspace row and the agent's new cwd are written
    /// before `jj workspace add` runs.
    async fn create_workspace(&mut self, rec: &AgentRecord, base: Option<String>) -> Result<()> {
        let cwd = rec.cwd.clone();
        let source = self
            .jj(move |jj| jj.repo_root(&cwd))
            .await?
            .map_err(|e| e.to_string())?;

        // A nested dispatch is identified by the Demi-provided parent id and
        // the actual jj workspace containing its cwd. Never infer it from a
        // path alone: ordinary dispatches in the owner's checkout stay normal.
        let nested = if let Some(parent_id) = &rec.spec.parent_id
            && let Some(parent) = self.d.reg.agent(parent_id)?
            && let Some(workspace_id) = &parent.workspace_id
        {
            self.d
                .reg
                .workspace(workspace_id)?
                .filter(|ws| canonicalize_or_keep(&source) == canonicalize_or_keep(&ws.path))
        } else {
            None
        };
        let repo = nested
            .as_ref()
            .map_or_else(|| source.clone(), |parent| parent.repo_root.clone());
        let command_workspace = nested
            .as_ref()
            .map_or_else(|| source.clone(), |parent| parent.path.clone());
        let freeze_parent = nested.as_ref().filter(|_| base.is_none());
        let initial_base = if freeze_parent.is_some() {
            workspace::PARENT_REVSET
        } else {
            base.as_deref().unwrap_or(workspace::DEFAULT_BASE)
        };
        let ws_id = WorkspaceId(self.id.0.to_lowercase());
        // Held until `workspace add` finishes: two dispatches whose names
        // slug alike must not both pick the same free name (jj would merge
        // the concurrent adds into one workspace).
        let _repo_lock = self.d.repo_lock(&repo).await;
        let names_repo = repo.clone();
        let mut existing = self
            .jj(move |jj| jj.workspace_names(&names_repo))
            .await?
            .map_err(|e| format!("workspace: {e}"))?;
        existing.extend(self.d.reg.workspace_jj_names()?);
        let mut plan = workspace::plan(
            &self.d.cfg.paths.workspaces(),
            &repo,
            &ws_id.0,
            workspace::jj_name(&rec.name, &self.id.0, &existing),
            Some(initial_base),
        );
        self.d.reg.insert_workspace(&WorkspaceRecord {
            id: ws_id.clone(),
            repo_root: repo,
            path: plan.path.clone(),
            jj_name: plan.name.clone(),
            base: plan.base.clone(),
            base_commit: None,
            colocated: None,
            owned: false,
            state: WorkspaceState::Creating,
        })?;
        self.d.reg.set_cwd(&self.id, &plan.path, Some(&ws_id))?;

        if let Some(parent) = freeze_parent {
            let parent_path = parent.path.clone();
            let frozen = self.jj(move |jj| jj.freeze_parent(&parent_path)).await?;
            if let Err(e) = &frozen
                && e.is_stale()
            {
                self.d.mark_workspace_stale(&parent.id);
            }
            let frozen = frozen.map_err(|e| e.to_string());
            match frozen {
                Ok(base_commit) => {
                    plan.base = base_commit.clone();
                    self.d.reg.set_workspace_base(&ws_id, &base_commit)?;
                }
                Err(e) => {
                    self.d
                        .reg
                        .set_workspace_state(&ws_id, WorkspaceState::Failed)?;
                    return Err(format!("workspace: snapshot parent: {e}"));
                }
            }
        }

        let created = self
            .jj(move |jj| jj.create_from(&plan, &command_workspace))
            .await?;
        match created {
            Ok(c) => self
                .d
                .reg
                .set_workspace_created(&ws_id, &c.base_commit, c.colocated),
            Err(e) => {
                self.d
                    .reg
                    .set_workspace_state(&ws_id, WorkspaceState::Failed)?;
                Err(format!("workspace: {e}"))
            }
        }
    }

    fn launch_driver(&self, launch: u32, cwd: PathBuf) -> Box<dyn Driver> {
        let cfg = &self.d.cfg;
        let mut driver = cfg.harness.driver(self.id.clone(), launch, cwd);
        driver.set_rate_limit_patterns(&cfg.rate_limit.patterns);
        driver
    }

    /// Persist launch n+1, then start a guard with pipes owned by this actor.
    pub(super) async fn launch(&mut self) -> Result<()> {
        let rec = self.record()?;
        let workspace_guard = self.d.lock_launch_workspace(&rec).await?;
        self.fail_controls(PI_EXITED_BEFORE_REPLY);
        let cfg = &self.d.cfg;
        let agent_dir = cfg.paths.agent_dir(&self.id);
        crate::util::private_dirs(&agent_dir)?;

        if self.d.writer_busy(&self.id)? {
            return Err(
                "another writer owns the agent's session or has not proved it stopped".into(),
            );
        }
        let n = self.launch + 1;
        let argv = attach::argv(cfg, &rec, true)?;
        let places = crate::cache::places(&self.d, &rec)?;
        let env = attach::env(cfg, &rec, true, &places);
        let unset = attach::unset(cfg, &places, &env);
        let env: Vec<_> = env.into_iter().collect();
        let manifest = json!({
            "argv": argv,
            "env": env.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            "cwd": rec.cwd,
        });
        crate::writer::write_atomic(
            &agent_dir.join(launch_json(n)),
            format!("{manifest}\n").as_bytes(),
        )
        .map_err(ctx("launch manifest"))?;

        // Persist intent before any external launch. Failed attempts still
        // consume their launch number.
        self.d.reg.insert_launch(&self.id, n)?;
        self.launch = n;
        let journal =
            Journal::create(&agent_dir.join(events_log(n))).map_err(ctx("launch journal"))?;
        // Keep the launch artifact path; only the bounded tail will be saved.
        crate::writer::write_atomic(&agent_dir.join(stderr_log(n)), b"")
            .map_err(ctx("launch stderr"))?;
        self.d
            .reg
            .set_last_status_before_interrupt(&self.id, None)?;
        self.pending_prompts.clear();
        self.idle_since = None;
        self.awaiting_input = false;
        self.checking_idle = false;
        self.commands = None;
        self.transport_error = None;
        self.transcript = Transcript::default();
        self.last_seq = 0;
        self.last_at = None;
        self.cursor = None;
        self.tick_for = None;
        self.want_stats = false;
        self.want_diffstat = false;
        self.stats_at = None;
        *self.ring.lock().unwrap() = Ring::starting_after(Some(Cursor {
            launch: n,
            seq: 0,
            idx: 0,
        }));

        let (program, args) = argv.split_first().ok_or("empty harness command")?;
        let mut cmd = Command::new(program);
        for name in unset {
            cmd.env_remove(name);
        }
        cmd.args(args)
            .current_dir(&rec.cwd)
            .envs(env)
            .stdin(Pipe::piped())
            .stdout(Pipe::piped())
            .stderr(Pipe::piped());
        let mut shutdown = self.d.shutdown_signal();
        let guard::GuardedProcess {
            mut child,
            lifeline,
            ready,
        } = {
            let _gate = self.d.admission.lock().unwrap();
            self.d.require_open()?;
            guard::spawn(cmd, &agent_dir, &format!("headless-{n}"))
                .map_err(ctx("start writer guard"))?
        };
        drop(workspace_guard);
        let mut conn = Stdio::new(
            journal,
            child.stdin.take().expect("piped guard stdin"),
            child.stdout.take().expect("piped guard stdout"),
            child.stderr.take().expect("piped guard stderr"),
        );
        conn.child = Some(child);
        conn.lifeline = Some(lifeline);
        self.conn = Some(conn);
        let ready = tokio::select! {
            _ = shutdown.wait_for(|closing| *closing) => return Err("demid is shutting down".into()),
            ready = timeout(Duration::from_secs(5), ready.wait()) => {
                ready.map_err(ctx("writer guard readiness")).and_then(|res| res.map_err(ctx("writer guard readiness")))
            }
        };
        if let Err(error) = ready {
            self.fail_transport(error.clone());
            return Err(error);
        }
        self.d.require_open()?;
        self.codec = Some(self.launch_driver(n, rec.cwd));
        self.owner_prompt = None;
        self.rpc_live
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.set_run_status(RunStatus::Starting)?;
        self.set_lifecycle(Lifecycle::Running);
        // Learn the harness's actual model/thinking (its defaults when the
        // launch chose none). Until it answers, the row shows the selection.
        self.d.reg.clear_live(&self.id);
        if let Err(error) = self.write_cmd(HarnessCommand::GetState).await {
            eprintln!("demid: {}: state probe: {error}", self.id);
        }
        if self
            .d
            .reg
            .lease(&self.id)?
            .is_some_and(|l| l.status.state == LeaseState::Resuming)
        {
            self.hydrate().await?;
        }
        Ok(())
    }

    /// Load only the metadata required to handle a command. No old process
    /// or journal is ever treated as a live stream.
    pub(super) fn load_dormant(&mut self) -> Result<()> {
        self.status = self.record()?.run_status;
        self.launch = self.d.reg.latest_launch(&self.id)?.map_or(0, |l| l.n);
        Ok(())
    }
}
