use super::control::PendingControl;
use super::ring::Ring;
use super::send::InputPolicy;
use super::{Actor, PI_EXITED_BEFORE_REPLY, Stdio};
use crate::admission::{LaunchIntent, Prompt};
use crate::journal::Journal;
use crate::paths::{events_log, launch_json, stderr_log};
use crate::registry::{AgentRecord, WorkspaceState};
use crate::util::{Result, ctx};
use crate::{attach, guard, workspace};
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Driver;
use demi_protocol::agent::{Lifecycle, RunStatus, WorkspaceReq};
use demi_protocol::attach::LeaseState;
use demi_protocol::daemon::{Disposition, UnparkResult};
use demi_protocol::ids::Cursor;
use demi_protocol::project::valid_project_model;
use demi_protocol::transcript::Transcript;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::process::Stdio as Pipe;
use tokio::process::Command;
use tokio::time::{Duration, timeout};

#[derive(Clone, Copy, PartialEq)]
enum Startup {
    Normal,
    Fresh,
    FileOpening,
}

/// Queued intents always keep every prompt. Only an immediately admitted
/// send retains its last prompt for the caller's correlated receipt.
pub(super) enum LaunchPrompts {
    All,
    /// Exact creation prompt, validated as input rather than a command.
    Opening,
    /// Wake without taking held owner input. Used by external delivery
    /// and explicit Tree Unpark; neither is a Send or Resume.
    PreserveHeld,
    /// The committed conversation's first writer needs a real Pi state
    /// receipt, not only successful execution of the guard's program.
    Fresh,
    RetainLast {
        resume_notice: Option<String>,
    },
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
                let pin = workspace
                    .base_commit
                    .as_ref()
                    .ok_or("workspace plan has no dispatch-time pinned base")?
                    .clone();
                let plan = workspace::Plan::from(&workspace);
                let _repo_lock = self.d.repo_lock(&workspace.repo_root).await;
                workspace::validate_create_path(&self.d.cfg.paths.workspaces(), &plan)
                    .map_err(|e| format!("workspace path: {e}"))?;
                // `jj workspace add` can snapshot its command checkout,
                // even with a pinned base. Capacity may have deferred this
                // effect until after a transfer, so re-admit the exact source.
                let _source_permits = self
                    .d
                    .admit_creation_source(&source, &workspace.repo_root, rec.parent_id.as_ref())
                    .await?;
                if let Some((_, repository)) = self.d.bound_project(&rec.id)? {
                    self.d
                        .require_bound_creation_source(
                            &repository,
                            rec.parent_id.as_ref(),
                            &source,
                            &workspace.repo_root,
                        )
                        .await?;
                }
                let jj = self.d.cfg.jj.clone();
                match tokio::task::spawn_blocking(move || jj.create_from(&plan, &source, &pin))
                    .await
                    .map_err(ctx("workspace create task"))?
                {
                    Ok(colocated) => self.d.reg.set_workspace_created(workspace_id, colocated)?,
                    Err(error) => {
                        self.d
                            .reg
                            .set_workspace_state(workspace_id, WorkspaceState::Failed)?;
                        return Err(format!("workspace: {error}"));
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
        // A queued stop can cancel a reservation before this command arrives.
        let rec = self.record()?;
        if rec.lifecycle != Lifecycle::Starting {
            return Ok(());
        }
        let reserved_opening = matches!(prompts, LaunchPrompts::Opening);
        let fresh = matches!(prompts, LaunchPrompts::Fresh);
        let resume_notice = prompts.take_sender_prompt(&mut intent);
        // Until this returns, no task or held prompt has been submitted. A
        // refused launch and a failed workspace preflight have the same retry boundary.
        let start = async {
            self.d.require_open()?;
            // A Resume can reclaim the exact verified text after a queued
            // stop or an unsuccessful launch which consumed a generation.
            let opening = reserved_opening || self.d.reg.matches_opening(&self.id, &intent)?;
            let files = intent.prompt.as_ref().and_then(|p| p.files.as_ref());
            if intent.followups.iter().any(|p| p.files.is_some()) || files.is_some() && !opening {
                return Err("Project files no longer match the original opening".into());
            }
            let startup = if let Some(files) = files {
                // An immediate, explicit Resume of held input did not pass
                // through the FIFO. Pin its boundary through native admission too.
                if self.launch_coordination.is_none() {
                    self.launch_coordination = Some(
                        self.d
                            .reg
                            .coordination
                            .pending_launch(&self.d.reg, &self.id)?
                            .ok_or("Project authority is changing; no files sent")?,
                    );
                }
                self.check_opening_target(&rec, files)?;
                Startup::FileOpening
            } else if fresh {
                Startup::Fresh
            } else {
                Startup::Normal
            };
            self.prepare_workspace().await?;
            self.prepare_workspace_for_turn().await?;
            self.launch_with_probe(startup).await?;
            let file_text = if files.is_some() {
                Some(self.project_file_prompt(&intent).await?)
            } else {
                None
            };
            // A promptless launch is idle. Also publish idle before the first slash
            // preflight so refusal can't strand the row in Starting.
            if !opening
                && intent
                    .prompt
                    .as_ref()
                    .is_none_or(|p| p.text.trim_start().starts_with('/'))
            {
                self.set_run_status(RunStatus::Idle)?;
                self.d.publish_row(&self.id);
            }
            Ok::<_, String>((opening, file_text))
        };
        let (opening, file_text) = match start.await {
            Ok(prepared) => prepared,
            // File-bearing input is already held for the entire startup
            // probe. Appending it here would duplicate an explicit retry.
            Err(error) if intent.has_file_opening() => return Err(error),
            Err(error) => {
                // The synchronous sender retries its own text. Keep only the
                // original interruption notice, which Failed won't regenerate.
                if let Some(text) = resume_notice {
                    intent.merge_held(vec![Prompt {
                        files: None,
                        text,
                        mode: demi_protocol::daemon::SendMode::Auto,
                        origin: demi_protocol::meta::Origin::Demi,
                    }]);
                }
                let _gate = self.d.admission.lock().unwrap();
                self.d.hold_unstarted(&rec, intent, true).map_err(|hold| {
                    format!("{error}; could not preserve unsubmitted prompts: {hold}")
                })?;
                return Err(error);
            }
        };
        if opening {
            self.stage_project_opening(intent, file_text);
        } else {
            for prompt in intent.prompt.into_iter().chain(intent.followups) {
                self.send_running(prompt, Disposition::Sent, None, InputPolicy::Staged);
            }
        }
        Ok(())
    }

    pub(super) fn stage_project_opening(
        &mut self,
        mut intent: LaunchIntent,
        file_text: Option<String>,
    ) {
        use demi_protocol::meta::Origin;
        let Some(prompt) = intent.prompt.take() else {
            return;
        };
        self.opening_input = std::iter::once(Some(prompt.clone()))
            .chain(
                intent
                    .followups
                    .iter()
                    .map(|p| (p.origin == Origin::Human).then(|| p.clone())),
            )
            .collect();
        if let Some(text) = file_text {
            if let Err(error) = self.write_control_in(
                HarnessCommand::SendIdle {
                    text,
                    origin: Origin::Human,
                    attachment_prompt_excerpt: super::attachments::attachment_excerpt(&prompt.text),
                },
                PendingControl::ProjectOpening {
                    index: 0,
                    files: true,
                },
                InputPolicy::Staged,
            ) {
                self.opening_admission_failed(Some(0), &error);
                return;
            }
        } else {
            self.send_project_opening(prompt);
        }
        for (i, prompt) in intent.followups.into_iter().enumerate() {
            if self.d.closing() || self.transport_error.is_some() {
                // The actor will hold the ordered, unwritten Human subset.
                break;
            }
            let index = (prompt.origin == Origin::Human).then_some(i + 1);
            self.send_running_input(prompt, Disposition::Sent, None, InputPolicy::Staged, index);
        }
    }

    /// A capacity-queued relaunch owns its complete intent. Only an explicit
    /// Send or Resume claims earlier held input; an unattended wake does not.
    pub(super) async fn relaunch(
        &mut self,
        rec: &AgentRecord,
        mut intent: LaunchIntent,
        prompts: LaunchPrompts,
    ) -> Result<bool> {
        let repo = self.d.writer_repo(rec).await?;
        let take_held = !matches!(prompts, LaunchPrompts::PreserveHeld | LaunchPrompts::Fresh);
        if !self
            .d
            .submit(&self.id, repo.as_deref(), &mut intent, take_held)?
        {
            return Ok(false);
        }
        if let Err(error) = self.execute_launch(intent, prompts).await {
            self.fail(error.clone());
            return Err(error);
        }
        Ok(true)
    }

    pub(super) async fn unpark(&mut self) -> Result<UnparkResult> {
        let rec = self.record()?;
        let admitted = self
            .relaunch(&rec, LaunchIntent::default(), LaunchPrompts::PreserveHeld)
            .await?;
        Ok(if admitted {
            UnparkResult::Started
        } else {
            // Admission keeps the empty intent separate from held text. A
            // later explicit Send may add work to it just like any queue item.
            UnparkResult::Queued
        })
    }

    fn launch_driver(&self, launch: u32, cwd: PathBuf) -> Box<dyn Driver> {
        let cfg = &self.d.cfg;
        let mut driver = cfg.harness.driver(self.id.clone(), launch, cwd);
        driver.set_rate_limit_patterns(&cfg.rate_limit.patterns);
        driver
    }

    pub(super) async fn launch(&mut self) -> Result<()> {
        self.launch_with_probe(Startup::Normal).await
    }

    /// Persist launch n+1, then start a guard with pipes owned by this actor.
    async fn launch_with_probe(&mut self, startup: Startup) -> Result<()> {
        let fresh = startup != Startup::Normal;
        let rec = self.record()?;
        let required_model = attach::explicit_project_model(&self.d, &rec)?.map(str::to_owned);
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
        attach::prepare_writer_cwd(&self.d, &rec)?;

        if self.d.writer_busy(&self.id)? {
            return Err(
                "another writer owns the agent's session or has not proved it stopped".into(),
            );
        }
        let n = self.launch + 1;
        let rotated = self.check_conversation_writer(&rec)?;
        let argv = attach::argv(&self.d, &rec, true)?;
        if fresh || rotated {
            super::fresh::require_session_argv(&rec, &argv)?;
        }
        let places = crate::cache::places(&self.d, &rec).await?;
        let mut env = attach::writer_env(&self.d, &rec, true, &places).await?;
        let required_mcp = env
            .get(demi_protocol::env::PROJECT_MCP)
            .map(|raw| format!("{:x}", Sha256::digest(raw.as_bytes())));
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
        self.protection.new_launch();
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
            if fresh {
                super::fresh::require_blank_destination(&rec.session_ref)?;
            }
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
        self.d.reg.clear_live(&self.id);
        if let Some(expected) = required_mcp {
            self.confirm_project_mcp(&expected).await?;
        }
        if startup != Startup::FileOpening
            && let Some(expected) = required_model.as_deref()
        {
            // No queued, held, opening or direct input can be staged until
            // this writer confirms its selection. On failure execute_launch
            // keeps provably unwritten input in the existing held batch.
            self.confirm_launch_model(expected).await?;
        }
        if fresh || rotated {
            let sample = self.confirm_fresh_startup(&rec.session_ref).await?;
            if startup == Startup::FileOpening {
                if !sample.quiescent {
                    return Err("Pi did not confirm an idle opening session; no files sent".into());
                }
                if let Some(expected) = required_model.as_deref() {
                    self.check_launch_model(expected, sample.model.as_deref())?;
                }
            }
        }
        self.rpc_live
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.set_run_status(RunStatus::Starting)?;
        self.set_lifecycle(Lifecycle::Running);
        // Defaults need no exact assertion; keep the normal nonblocking
        // probe so the row can still display the actual model and thinking.
        if required_model.is_none()
            && !fresh
            && !rotated
            && let Err(error) = self.write_cmd(HarnessCommand::GetState).await
        {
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

    /// Session-start confirmation comes directly from the compatible MCP
    /// extension. No dependence on bridge registration or hook ordering;
    /// no input (including held files) is staged before this gate opens.
    pub(super) async fn confirm_project_mcp(&mut self, expected: &str) -> Result<()> {
        let failure = "Project MCP not confirmed; check the compatible Pi extension and original server definitions, then Resume; no prompt sent";
        let mut shutdown = self.d.shutdown_signal();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            tokio::select! {
                biased;
                () = async { let _ = shutdown.wait_for(|closing| *closing).await; } => {
                    return Err("demid is shutting down".into());
                }
                _ = tokio::time::sleep_until(deadline) => return Err(failure.into()),
                event = super::next_pipe(&mut self.conn) => self.pipe_event(event).await,
            }
            if self.transport_error.is_some()
                || !self.conn.as_ref().is_some_and(Stdio::accepts_input)
            {
                return Err(failure.into());
            }
            if let Some(actual) = self
                .codec
                .as_ref()
                .and_then(|codec| codec.project_mcp_digest())
            {
                if actual != expected {
                    return Err(failure.into());
                }
                return self.d.require_open();
            }
        }
    }

    pub(super) async fn confirm_launch_model(&mut self, expected: &str) -> Result<()> {
        let (reply, mut receipt) = tokio::sync::oneshot::channel();
        let failure =
            || format!("project writer did not confirm requested model {expected}; no prompt sent");
        self.write_control(HarnessCommand::GetState, PendingControl::LaunchModel(reply))
            .await
            .map_err(|_| failure())?;
        let mut shutdown = self.d.shutdown_signal();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let actual = loop {
            tokio::select! {
                biased;
                () = async { let _ = shutdown.wait_for(|closing| *closing).await; } => {
                    return Err("demid is shutting down".into());
                }
                response = &mut receipt => break response.ok().and_then(Result::ok).ok_or_else(failure)?,
                _ = tokio::time::sleep_until(deadline) => return Err(failure()),
                event = super::next_pipe(&mut self.conn) => {
                    self.pipe_event(event).await;
                    if self.transport_error.is_some() || !self.conn.as_ref().is_some_and(Stdio::accepts_input) {
                        return Err(failure());
                    }
                }
            }
        };
        self.check_launch_model(expected, actual.as_deref())
    }

    fn check_launch_model(&self, expected: &str, actual: Option<&str>) -> Result<()> {
        if actual == Some(expected) {
            self.d.require_open()
        } else {
            let actual = actual
                .filter(|id| valid_project_model(id))
                .unwrap_or("no exact provider/model ID");
            Err(format!(
                "project writer selected {actual}, not requested model {expected}; no prompt sent"
            ))
        }
    }

    /// Load only the metadata required to handle a command. No old process
    /// or journal is ever treated as a live stream.
    pub(super) fn load_dormant(&mut self) -> Result<()> {
        self.status = self.record()?.run_status;
        let conversation = self.d.reg.conversation(&self.id)?;
        self.launch = conversation.launch;
        if conversation.generation != 0 && conversation.launch < conversation.first_launch {
            // Rotation committed but no new writer has started. The active
            // ring must never fall back to the previous launch's cursor.
            self.set_conversation_floor(conversation.first_launch);
        }
        Ok(())
    }
}
