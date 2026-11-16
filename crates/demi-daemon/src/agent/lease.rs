use super::*;

impl Actor {
    pub(super) fn save_attach(&self) -> Result<()> {
        if let Some(l) = &self.attach.lease {
            self.d.reg.save_lease(&self.id, l)?;
        }
        self.d.publish_row(&self.id);
        Ok(())
    }

    pub(super) async fn attach_begin(
        &mut self,
        force: bool,
        reply: oneshot::Sender<Result<AttachResult>>,
    ) {
        // A create may have completed after its client timed out or demid died.
        // Recover that exact lease/name instead of creating another TUI.
        if let Some(l) = &self.attach.lease
            && l.status.state == LeaseState::Failed
            && self.conn.is_none()
            && attach::exists(&self.d.cfg, &l.status.zmx_session).await == Ok(true)
        {
            if let Some(l) = &mut self.attach.lease {
                l.status.state = LeaseState::Attached;
            }
            let _ = self.save_attach();
            self.set_lifecycle(Lifecycle::Attached);
        }
        if let Some(l) = &self.attach.lease {
            if l.status.state == LeaseState::Attached {
                let _ = reply.send(self.record().map(|r| l.result(&self.d.cfg, &r)));
                return;
            }
            if l.active() {
                let name = self.record().map_or_else(|_| self.id.0.clone(), |r| r.name);
                let _ = reply.send(Err(if l.status.state == LeaseState::Releasing {
                    format!(
                        "an attach to {name} is already waiting for its turn to settle; \
                         run `demi attach --release {name}` to cancel it"
                    )
                } else {
                    format!("{name} is returning from an attach; run `demi attach {name}` again in a moment")
                }));
                return;
            }
        }
        if self.stopping.is_some() {
            let _ = reply.send(Err("agent is stopping".into()));
            return;
        }
        let rec = match self.record() {
            Ok(r) => r,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        // Refuse every failed agent (send/resume refuse only a failed
        // workspace and otherwise relaunch): a failed attach would turn it
        // into a parked one and erase why it failed.
        if let Lifecycle::Failed { message } = &rec.lifecycle {
            let (name, reason) = (&rec.name, message.lines().next().unwrap_or(""));
            let workspace = match rec
                .workspace_id
                .as_ref()
                .map(|w| self.d.reg.workspace(w))
                .transpose()
            {
                Ok(workspace) => workspace
                    .flatten()
                    .map(|w| w.state)
                    .filter(|state| !state.is_active()),
                Err(e) => {
                    let _ = reply.send(Err(e));
                    return;
                }
            };
            let _ = reply.send(Err(match workspace {
                // send/resume refuse this too: there is nothing to relaunch.
                Some(state) => format!(
                    "{name} failed: {reason}; its workspace is {state}, so `demi remove {name}` and dispatch it again"
                ),
                None => format!(
                    "{name} failed: {reason}; `demi send` or `demi resume` relaunches it, then attach"
                ),
            }));
            return;
        }
        let reserved = self.conn.is_none();
        if reserved
            && matches!(
                rec.lifecycle,
                Lifecycle::Parked { .. } | Lifecycle::Stopped(_)
            )
        {
            match self.d.reg.latest_launch(&self.id) {
                Ok(None) => {
                    // A cancelled queued dispatch has never prepared its
                    // workspace. Attaching now would run in the source cwd.
                    let _ = reply.send(Err(format!(
                        "{} has never launched; run `demi resume {}` before attaching",
                        rec.name, rec.name
                    )));
                    return;
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                    return;
                }
                Ok(Some(_)) => {}
            }
        }
        if reserved {
            let admission = match self.d.writer_repo(&rec).await {
                Ok(repo) => self.d.reserve_attach(&self.id, repo.as_deref()),
                Err(e) => Err(e),
            };
            if let Err(e) = admission {
                let _ = reply.send(Err(e));
                return;
            }
        }
        let dir = self.d.cfg.paths.agent_dir(&self.id);
        if let Err(e) = crate::util::private_dirs(&dir)
            .and_then(|()| attach::argv(&self.d.cfg, &rec, false).map(|_| ()))
        {
            if reserved {
                self.set_lifecycle(rec.lifecycle.clone());
            }
            let _ = reply.send(Err(e));
            return;
        }
        // Intent is committed before interrupt, stdin close, or zmx spawn.
        self.attach.lease = match Lease::new(&self.d.cfg, &rec, force) {
            Ok(lease) => Some(lease),
            Err(e) => {
                if reserved {
                    self.set_lifecycle(rec.lifecycle);
                }
                let _ = reply.send(Err(e));
                return;
            }
        };
        if let Err(e) = self.save_attach() {
            self.attach.lease = None;
            if reserved {
                self.set_lifecycle(rec.lifecycle);
            }
            let _ = reply.send(Err(e));
            return;
        }
        self.attach.attach_replies.push(reply);
        self.attach.attach_closed = false;
        self.checking_idle = false;
        if force
            && self.conn.is_some()
            && let Err(e) = self.interrupt(None).await
        {
            self.attach_failed(e);
        }
        self.attach_poll().await;
    }

    /// A fresh RPC return with no prompt is idle, whether or not hydration
    /// worked. Do not race a send already queued behind hydration.
    pub(super) fn idle_after_hydrate(&mut self) {
        if self.status == RunStatus::Starting
            && !self.awaiting_input
            && !self.codec.as_ref().is_some_and(|c| c.is_busy())
        {
            let _ = self.set_run_status(RunStatus::Idle);
        }
    }

    pub(super) fn attach_failed(&mut self, message: String) {
        let no_writer_lifecycle = match self.record() {
            Ok(record) if record.role == Role::Worker => Lifecycle::Parked { auto: None },
            Ok(_) | Err(_) => Lifecycle::Stopped(StopReason::User),
        };
        if let Some(l) = &mut self.attach.lease {
            l.status.state = LeaseState::Failed;
            l.status.notice = Some(message.clone());
        }
        if let Err(e) = self.save_attach() {
            eprintln!("demid: lease persistence failed: {e}");
        }
        self.set_lifecycle(if self.conn.is_some() {
            Lifecycle::Running
        } else {
            no_writer_lifecycle
        });
        for r in self.attach.attach_replies.drain(..) {
            let _ = r.send(Err(message.clone()));
        }
    }

    pub(super) async fn attach_poll(&mut self) {
        let Some(mut l) = self.attach.lease.clone() else {
            return;
        };
        match l.status.state {
            LeaseState::Releasing => {
                if self.conn.is_some() {
                    let candidate = matches!(self.status, RunStatus::Idle | RunStatus::Starting)
                        && !self.awaiting_input;
                    if candidate && !self.attach.attach_closed {
                        let idle = self.codec.as_ref().map(|c| c.idle());
                        if idle == Some(Idle::Confirmed) {
                            self.attach.attach_closed = true;
                            self.close_stdin().await;
                        } else if !self.checking_idle && idle != Some(Idle::AwaitingReceipts) {
                            self.checking_idle = true;
                            if let Err(e) = self.write_cmd(AgentCommand::GetState).await {
                                self.attach_failed(e);
                            }
                        }
                    }
                    return;
                }
                if shim::alive(&self.d.cfg.paths.agent_dir(&self.id)) {
                    return;
                }
                let rec = match self.record() {
                    Ok(r) => r,
                    Err(e) => {
                        self.attach_failed(e);
                        return;
                    }
                };
                // The RPC writer is gone, so its saved tail is final.
                l.since = self.d.cfg.harness.entry_tail(&rec.session_ref);
                // Claim the attached phase before external creation. Reconcile checks
                // this exact unique name if demid dies anywhere inside zmx create.
                l.status.state = LeaseState::Attached;
                self.attach.lease = Some(l.clone());
                if let Err(e) = self.save_attach() {
                    self.attach_failed(e);
                    return;
                }
                self.set_lifecycle(Lifecycle::Attached);
                let created = match crate::cache::places(&self.d, &rec) {
                    Ok(places) => attach::create(&self.d.cfg, &rec, &l, &places).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = created {
                    match attach::exists(&self.d.cfg, &l.status.zmx_session).await {
                        Ok(false) => {
                            self.attach_failed(e);
                            return;
                        }
                        Ok(true) => {
                            l.status.notice = Some(e);
                            self.attach.lease = Some(l.clone());
                            let _ = self.save_attach();
                        }
                        Err(probe) => {
                            // Unknown is NOT dead: retain lease; never start another writer.
                            l.status.notice = Some(format!("{e}; {probe}; lease retained"));
                            self.attach.lease = Some(l);
                            let _ = self.save_attach();
                            for r in self.attach.attach_replies.drain(..) {
                                let _ =
                                    r.send(Err("zmx state unknown; attach lease retained".into()));
                            }
                            return;
                        }
                    }
                }
                for r in self.attach.attach_replies.drain(..) {
                    let _ = r.send(Ok(l.result(&self.d.cfg, &rec)));
                }
            }
            LeaseState::Attached => {
                match attach::exists(&self.d.cfg, &l.status.zmx_session).await {
                    Ok(true) => {
                        self.set_lifecycle(Lifecycle::Attached);
                        return;
                    }
                    Err(e) => {
                        if l.status.notice.as_ref() != Some(&e) {
                            l.status.notice = Some(e);
                            self.attach.lease = Some(l);
                            let _ = self.save_attach();
                        }
                        return;
                    }
                    Ok(false) => {}
                }
                // The helper holds shim.lock while the interactive harness runs.
                if shim::alive(&self.d.cfg.paths.agent_dir(&self.id)) {
                    return;
                }
                l.status.state = LeaseState::Resuming;
                // Demi continues the session it launched, even if the owner
                // switched sessions in Pi (DESIGN §8).
                l.status.notice = (!l.exit.is_file())
                    .then(|| "the interactive harness left no exit receipt".to_owned());
                self.attach.lease = Some(l);
                if let Err(e) = self.save_attach() {
                    self.attach_failed(e);
                    return;
                }
                // No task, no resume message, no replay. Only reconnect idle RPC.
                if let Err(e) = self.launch().await {
                    self.attach_failed(e);
                }
                // The logged hydration response completes the lease, not
                // merely the shim readiness line.
            }
            LeaseState::Resuming => {
                // A daemon restart during return never initiates work. The existing
                // RPC shim (if any) is reconciled, otherwise leave the agent parked.
                if self.conn.is_some() {
                    if !self.attach.awaiting_hydrate
                        && let Err(e) = self.hydrate().await
                    {
                        self.attach_failed(e);
                    }
                } else {
                    self.attach_failed(
                        "daemon restarted during RPC return; parked without resuming work".into(),
                    );
                }
            }
            _ => {}
        }
    }

    /// Ends an active lease and parks workers (stopping directors), unless a
    /// harness holds the session lock or the zmx session is still live.
    pub(super) async fn attach_release(
        &mut self,
    ) -> std::result::Result<AttachStatus, AttachReleaseError> {
        let Some(l) = self.attach.lease.clone().filter(Lease::active) else {
            return Err(AttachReleaseError::NoActiveLease);
        };
        // A wait that has not closed stdin is only intent: cancelling it
        // leaves the RPC harness running under Demi, its turn untouched.
        if l.status.state == LeaseState::Releasing && self.conn.is_some() {
            if self.attach.attach_closed {
                return Err(AttachReleaseError::TooLate);
            }
            self.attach_failed("attach cancelled by the owner before the turn settled".into());
            return self
                .attach
                .lease
                .as_ref()
                .map(|l| l.status.clone())
                .ok_or_else(|| AttachReleaseError::Other("lease lost".into()));
        }
        if self.conn.is_some() || shim::alive(&self.d.cfg.paths.agent_dir(&self.id)) {
            let name = self.record().map_or_else(|_| self.id.0.clone(), |r| r.name);
            return Err(AttachReleaseError::SessionLocked(format!(
                "a harness still holds the agent's session lock; if Pi is attached, quit it from `demi attach {name}`, otherwise the handoff is still finishing: retry in a moment"
            )));
        }
        // The lock is what guards the session; a zmx probe error alone
        // doesn't keep the lease.
        if attach::exists(&self.d.cfg, &l.status.zmx_session).await == Ok(true) {
            return Err(AttachReleaseError::ZmxSessionLive(format!(
                "zmx session {} is live; attach and quit Pi first",
                l.status.zmx_session
            )));
        }
        self.attach.awaiting_hydrate = false;
        let notice = match self.record() {
            Ok(record) if record.role == Role::Worker => "released by the owner; parked",
            Ok(_) | Err(_) => "released by the owner; director stopped",
        };
        self.attach_failed(notice.into());
        self.attach
            .lease
            .as_ref()
            .map(|l| l.status.clone())
            .ok_or_else(|| AttachReleaseError::Other("lease lost".into()))
    }

    /// Append what followed the lease's tail; a session with nothing saved
    /// before the attach is read whole.
    pub(super) async fn hydrate(&mut self) -> Result<()> {
        let since = self.d.reg.lease(&self.id)?.and_then(|l| l.since);
        self.attach.awaiting_hydrate = true;
        self.write_cmd(AgentCommand::Hydrate { since }).await
    }
}
