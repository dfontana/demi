use super::ring::Ring;
use super::send::InputPolicy;
use super::{Actor, PI_EXITED_BEFORE_REPLY, Stdio};
use crate::admission::{LaunchIntent, Prompt};
use crate::journal::Journal;
use crate::paths::{events_log, launch_json, stderr_log};
use crate::registry::WorkspaceState;
use crate::util::{Result, ctx};
use crate::{attach, guard, workspace};
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Driver;
use demi_protocol::agent::{Lifecycle, RunStatus, WorkspaceReq};
use demi_protocol::attach::LeaseState;
use demi_protocol::daemon::Disposition;
use demi_protocol::ids::Cursor;
use demi_protocol::transcript::Transcript;
use serde_json::json;
use std::path::PathBuf;
use std::process::Stdio as Pipe;
use tokio::process::Command;
use tokio::time::{Duration, timeout};

/// Queued intents always keep every prompt. Only an immediately admitted
/// send retains its last prompt for the caller's correlated receipt.
pub(super) enum LaunchPrompts {
    All,
    RetainLast { resume_notice: Option<String> },
}

impl LaunchPrompts {
    fn take_sender_prompt(self, intent: &mut LaunchIntent) -> Option<String> {
        let Self::RetainLast { resume_notice } = self else {
            return None;
        };
        if intent.followups.pop().is_none() {
            intent.prompt = None;
        }
        resume_notice
    }
}

impl Actor {
    async fn prepare_workspace(&mut self) -> Result<()> {
        let rec = self.record()?;
        let workspace_id = match &rec.spec.workspace {
            Some(WorkspaceReq::Isolated { .. }) => Some(
                rec.workspace_id
                    .as_ref()
                    .ok_or("isolated dispatch has no persisted workspace plan")?,
            ),
            Some(WorkspaceReq::Join { workspace_id }) => {
                if rec.workspace_id.as_ref() != Some(workspace_id) {
                    return Err(format!(
                        "join workspace {workspace_id} does not match persisted placement"
                    ));
                }
                Some(workspace_id)
            }
            Some(WorkspaceReq::Shared) | None => rec.workspace_id.as_ref(),
        };
        let Some(workspace_id) = workspace_id else {
            return Ok(());
        };
        let workspace = self
            .d
            .reg
            .workspace(workspace_id)?
            .ok_or_else(|| format!("unknown workspace {workspace_id}"))?;
        match workspace.state {
            WorkspaceState::Creating
                if matches!(&rec.spec.workspace, Some(WorkspaceReq::Isolated { .. })) =>
            {
                let source = workspace
                    .source_root
                    .as_ref()
                    .ok_or("workspace plan has no persisted source root")?
                    .clone();
                let base_commit = workspace
                    .base_commit
                    .as_ref()
                    .ok_or("workspace plan has no dispatch-time pinned base")?
                    .clone();
                if base_commit.len() != 40
                    || !base_commit
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                {
                    return Err("workspace plan has an invalid pinned commit ID".into());
                }
                let plan = workspace::Plan {
                    repo: workspace.repo_root.clone(),
                    path: workspace.path.clone(),
                    name: workspace.jj_name.clone(),
                    // `base_commit` is resolved before this launch is ever
                    // admitted. Never resolve the original revset here.
                    base: base_commit.clone(),
                };
                workspace::validate_create_path(&self.d.cfg.paths.workspaces(), &plan)
                    .map_err(|e| format!("workspace path: {e}"))?;
                let _repo_lock = self.d.repo_lock(&workspace.repo_root).await;
                self.d.verify_creation_source(&source).await?;
                let (jj, plan_for_create, source_for_create) =
                    (self.d.cfg.jj.clone(), plan.clone(), source.clone());
                let created = tokio::task::spawn_blocking(move || {
                    jj.create_from(&plan_for_create, &source_for_create)
                })
                .await
                .map_err(ctx("workspace create task"))?
                .map_err(|e| format!("workspace: {e}"));
                match created {
                    Ok(created) if created.base_commit == base_commit => self
                        .d
                        .reg
                        .set_workspace_created(workspace_id, &base_commit, created.colocated)?,
                    Ok(created) => {
                        self.d
                            .reg
                            .set_workspace_state(workspace_id, WorkspaceState::Failed)?;
                        return Err(format!(
                            "workspace: created from {}, not pinned base {}",
                            created.base_commit, base_commit
                        ));
                    }
                    Err(error) => {
                        self.d
                            .reg
                            .set_workspace_state(workspace_id, WorkspaceState::Failed)?;
                        return Err(error);
                    }
                }
            }
            // The stale and launch guards verify Active placement before use.
            WorkspaceState::Active => {}
            state => return Err(format!("workspace is {state}")),
        }
        Ok(())
    }

    pub(super) async fn execute_launch(
        &mut self,
        mut intent: LaunchIntent,
        prompts: LaunchPrompts,
    ) -> Result<()> {
        self.d.require_open()?;
        // A queued stop can cancel a reservation before this command arrives.
        let rec = self.record()?;
        if rec.lifecycle != Lifecycle::Starting {
            return Ok(());
        }
        self.prepare_workspace().await?;
        let resume_notice = prompts.take_sender_prompt(&mut intent);
        if let Err(error) = self.prepare_workspace_for_turn().await {
            // The synchronous sender retries its own text. Keep only the
            // original interruption notice, which Failed won't regenerate.
            if let Some(text) = resume_notice {
                intent.merge_held(vec![Prompt {
                    text,
                    mode: demi_protocol::daemon::SendMode::Auto,
                    origin: demi_protocol::meta::Origin::Demi,
                }]);
            }
            let _gate = self.d.admission.lock().unwrap();
            self.d.hold_unstarted(&rec, intent, true)?;
            return Err(error);
        }
        self.launch().await?;
        // A promptless launch is idle. Also publish idle before the first slash
        // preflight so refusal can't strand the row in Starting.
        if intent
            .prompt
            .as_ref()
            .is_none_or(|p| p.text.trim_start().starts_with('/'))
        {
            self.set_run_status(RunStatus::Idle)?;
            self.d.publish_row(&self.id);
        }
        for prompt in intent.prompt.into_iter().chain(intent.followups) {
            self.send_running(prompt, Disposition::Sent, None, InputPolicy::Staged);
        }
        Ok(())
    }

    pub(super) async fn relaunch_for_delivery(&mut self) -> Result<bool> {
        let rec = self.record()?;
        let repo = self.d.writer_repo(&rec).await?;
        if !self.d.submit_for_delivery(&self.id, repo.as_deref())? {
            return Ok(false);
        }
        self.launch_admitted(
            LaunchIntent {
                prompt: None,
                followups: Vec::new(),
            },
            LaunchPrompts::All,
        )
        .await
    }

    pub(super) async fn relaunch(&mut self, prompt: Option<Prompt>) -> Result<bool> {
        let rec = self.record()?;
        let repo = self.d.writer_repo(&rec).await?;
        let intent = LaunchIntent {
            prompt,
            followups: Vec::new(),
        };
        self.submit_launch(repo.as_deref(), intent, LaunchPrompts::All)
            .await
    }

    /// Admission persists/merges the complete intent before prompt ownership
    /// differs for an immediate send. Placement always comes from the same
    /// durable dispatch decision, not the producer of this launch intent.
    pub(super) async fn submit_launch(
        &mut self,
        repo: Option<&std::path::Path>,
        mut intent: LaunchIntent,
        prompts: LaunchPrompts,
    ) -> Result<bool> {
        if !self.d.submit(&self.id, repo, &mut intent)? {
            return Ok(false);
        }
        self.launch_admitted(intent, prompts).await
    }

    async fn launch_admitted(
        &mut self,
        intent: LaunchIntent,
        prompts: LaunchPrompts,
    ) -> Result<bool> {
        if let Err(error) = self.execute_launch(intent, prompts).await {
            self.fail(error.clone());
            return Err(error);
        }
        Ok(true)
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
        let pending_board = self.d.reg.has_pending_board_grant(&self.id)?;
        let board_store = if pending_board {
            self.d.verified_board_store(&rec.cwd).await?
        } else {
            None
        };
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
        let places = crate::cache::places(&self.d, &rec).await?;
        let mut env = attach::env(cfg, &rec, true, &places)?;
        self.d.artifacts.stage_env(&rec.id, &mut env).await;
        env.insert(demi_protocol::env::PANEL_LAUNCH.into(), n.to_string());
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
        if pending_board {
            self.d
                .reg
                .commit_repo_board_grant(&rec.id, board_store.as_ref())?;
        }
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
