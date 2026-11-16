use super::*;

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
        // A queued stop can cancel a reservation before this command arrives.
        if self.record()?.lifecycle != Lifecycle::Starting {
            return Ok(());
        }
        if intent.prepare {
            self.prepare_workspace().await?;
        }
        self.refresh_stale_workspace().await?;
        self.launch().await?;
        self.d
            .reg
            .set_last_status_before_interrupt(&self.id, None)?;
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
            self.send_running(text, mode, origin, Disposition::Sent, None)
                .await;
        } else {
            self.set_run_status(RunStatus::Idle)?;
            self.d.publish_row(&self.id);
        }
        // Messages sent while queued (or held by a queued stop) follow in
        // order, with their senders' modes, as if they had arrived just
        // after the launch prompt.
        for Prompt { text, mode, origin } in followups {
            self.send_running(text, mode, origin, Disposition::Sent, None)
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
        let jj = self.d.cfg.jj.clone();
        let cwd = rec.cwd.clone();
        let source = tokio::task::spawn_blocking(move || jj.repo_root(&cwd))
            .await
            .map_err(ctx("jj"))?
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
        let (jj, names_repo) = (self.d.cfg.jj.clone(), repo.clone());
        let mut existing = tokio::task::spawn_blocking(move || jj.workspace_names(&names_repo))
            .await
            .map_err(ctx("jj"))?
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
            let jj = self.d.cfg.jj.clone();
            let frozen = tokio::task::spawn_blocking(move || jj.freeze_parent(&parent_path))
                .await
                .map_err(ctx("jj"))?;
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

        let jj = self.d.cfg.jj.clone();
        let created =
            tokio::task::spawn_blocking(move || jj.create_from(&plan, &command_workspace))
                .await
                .map_err(ctx("jj"))?;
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

    /// Starts launch n+1 under a new shim and begins reading its log.
    pub(super) async fn launch(&mut self) -> Result<()> {
        let rec = self.record()?;
        if let Some(workspace_id) = &rec.workspace_id {
            let workspace = self
                .d
                .reg
                .workspace(workspace_id)?
                .ok_or_else(|| format!("unknown workspace {workspace_id}"))?;
            if !workspace.state.is_active() {
                return Err(format!("agent workspace is {}", workspace.state));
            }
        }
        self.fail_controls(PI_EXITED_BEFORE_REPLY);
        let cfg = &self.d.cfg;
        let agent_dir = cfg.paths.agent_dir(&self.id);
        crate::util::private_dirs(&agent_dir)?;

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
        std::fs::write(
            agent_dir.join(demi_shim::paths::launch_json(n)),
            format!("{manifest}\n"),
        )
        .map_err(ctx("launch manifest"))?;

        if shim::alive(&agent_dir) {
            return Err(
                "another writer (a shim or attached Pi) still holds the agent's session lock"
                    .into(),
            );
        }
        // Persist intent before any external launch. Failed attempts still
        // consume their launch number.
        self.d.reg.insert_launch(&self.id, n)?;
        self.launch = n;
        self.idle_since = None;
        self.codec = None;
        self.conn = None;
        self.commands = None;
        self.receipts.pending.clear();
        self.transcript = Transcript::default();
        *self.ring.lock().unwrap() = Ring::starting_after(Some(Cursor {
            launch: n,
            seq: 0,
            idx: 0,
        }));
        let sock = cfg.paths.shim_sock(&self.id);
        self.d.reg.set_launch_shim(&self.id, n, &sock, 0, 0)?;
        let (shim_cmd, id, cwd) = (cfg.shim.clone(), self.id.0.clone(), rec.cwd.clone());
        let dir = agent_dir.clone();
        let ready = tokio::task::spawn_blocking(move || {
            shim::spawn(&shim::Launch {
                shim: &shim_cmd,
                agent_dir: &dir,
                id: &id,
                n,
                cwd: &cwd,
                argv: &argv,
                env: &env,
                unset: &unset,
            })
        })
        .await
        .map_err(ctx("shim"))?;
        let ready = match ready {
            Ok(r) => r,
            Err(e) => {
                let _ = self
                    .d
                    .reg
                    .set_launch_exit(&self.id, n, &json!({"error": e}));
                return Err(e);
            }
        };
        let connected = async {
            self.d.reg.set_launch_shim(
                &self.id,
                n,
                &ready.sock,
                ready.shim_pid,
                ready.child_pid,
            )?;
            let mut conn = ShimConn::connect(&ready.sock).await?;
            conn.request(ShimRequest::Read { from: 1 }).await?;
            Ok::<_, String>(conn)
        }
        .await;
        let conn = match connected {
            Ok(c) => c,
            Err(e) => {
                // Don't leave a harness running that nobody reads.
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(ready.shim_pid),
                    nix::sys::signal::Signal::SIGKILL,
                );
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(ready.child_pid),
                    nix::sys::signal::Signal::SIGTERM,
                );
                let _ = self
                    .d
                    .reg
                    .set_launch_exit(&self.id, n, &json!({"error": e}));
                return Err(e);
            }
        };
        self.codec = Some(self.launch_driver(n, rec.cwd));
        self.conn = Some(conn);
        self.receipts.pending.push_back(None);
        self.last_seq = 0;
        self.replay_until = 0;
        self.set_run_status(RunStatus::Starting)?;
        self.set_lifecycle(Lifecycle::Running);
        // Learn the harness's actual model/thinking (its defaults when the
        // launch chose none). Until it answers, the row shows the selection.
        self.d.reg.clear_live(&self.id);
        if let Err(error) = self.write_cmd(AgentCommand::GetState).await {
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

    /// Finished history is query-only. Restore just the latest live codec;
    /// a dormant actor created for a command needs only the launch number.
    pub(super) async fn restore(&mut self, live: bool) -> Result<()> {
        let rec = self.record()?;
        self.status = rec.run_status;
        let Some(l) = self.d.reg.latest_launch(&self.id)? else {
            return Ok(());
        };
        self.launch = l.n;
        if !live {
            return Ok(());
        }
        self.codec = Some(self.launch_driver(l.n, rec.cwd));
        let sock = l
            .shim_sock
            .unwrap_or_else(|| self.d.cfg.paths.shim_sock(&self.id));
        let mut conn = ShimConn::connect(&sock).await?;
        conn.request(ShimRequest::Read { from: 1 }).await?;
        self.conn = Some(conn);
        self.receipts.pending.push_back(None);
        self.replay_until = l.last_seq;
        // Replayed records are not published again; the logs serve them.
        *self.ring.lock().unwrap() = Ring::starting_after(Some(Cursor {
            launch: l.n,
            seq: l.last_seq,
            idx: u32::MAX,
        }));
        let terminal_lifecycle = match &rec.lifecycle {
            Lifecycle::Stopped(StopReason::RateLimited { .. }) => Some(rec.lifecycle.clone()),
            _ => rec
                .stop_intent
                .as_ref()
                .and_then(|intent| intent.auto_park.clone())
                .map(|auto| Lifecycle::Parked { auto: Some(auto) }),
        };
        if let Some(mode) = rec
            .stop_intent
            .map(|intent| intent.mode)
            .or_else(|| terminal_lifecycle.as_ref().map(|_| StopMode::Park))
        {
            self.stopping = Some(Stopping {
                mode,
                replies: Vec::new(),
                deadline: Instant::now() + RESTORED_STOP,
                escalated: mode == StopMode::Kill,
                terminal_lifecycle,
            });
        }
        // Replay the logged hydration at its original boundary; never fetch
        // a new snapshot during restore (it can erase an in-flight prefix).
        // A state probe is safe once replay catches up: it refreshes the
        // row's model/thinking from the still-running harness.
        self.probe_state = self.stopping.is_none();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(text: &str, origin: Origin) -> Prompt {
        Prompt {
            text: text.into(),
            mode: SendMode::FollowUp,
            origin,
        }
    }

    #[test]
    fn launch_prompts_preserve_all_or_only_retain_the_last_after_held_merge() {
        for prepare in [false, true] {
            for original_task in [false, true] {
                for held in [false, true] {
                    let own = prompt("caller", Origin::Human);
                    let mut intent = LaunchIntent {
                        prepare,
                        prompt: Some(if original_task {
                            prompt("task", Origin::Demi)
                        } else {
                            own.clone()
                        }),
                        followups: if original_task { vec![own] } else { vec![] },
                    };
                    if held {
                        intent.merge_held(vec![
                            prompt("held one", Origin::Agent),
                            prompt("held two", Origin::Director),
                        ]);
                    }
                    let full = serde_json::to_value(&intent).unwrap();
                    assert_eq!(
                        serde_json::to_value(
                            LaunchPrompts::All.for_immediate_launch(intent.clone())
                        )
                        .unwrap(),
                        full
                    );
                    let mut expected = full;
                    if let Some(followups) = expected.get_mut("followups") {
                        let followups = followups.as_array_mut().unwrap();
                        assert_eq!(followups.pop().unwrap()["text"], "caller");
                        if followups.is_empty() {
                            expected.as_object_mut().unwrap().remove("followups");
                        }
                    } else {
                        assert_eq!(expected["prompt"]["text"], "caller");
                        expected["prompt"] = serde_json::Value::Null;
                    }
                    assert_eq!(
                        serde_json::to_value(
                            LaunchPrompts::RetainLast.for_immediate_launch(intent)
                        )
                        .unwrap(),
                        expected
                    );
                }
            }
            let empty = LaunchIntent {
                prepare,
                prompt: None,
                followups: vec![],
            };
            for prompts in [LaunchPrompts::All, LaunchPrompts::RetainLast] {
                assert_eq!(
                    serde_json::to_value(prompts.for_immediate_launch(empty.clone())).unwrap(),
                    serde_json::to_value(&empty).unwrap()
                );
            }
        }
    }
}
