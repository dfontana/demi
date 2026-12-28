use super::{Actor, AttachBeginError, AttachBeginReply, AttachReleaseError};
use crate::attach;
use crate::attach::{Lease, ReturnProof};
use crate::registry::AgentRecord;
use crate::util::Result;
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Idle;
use demi_protocol::agent::{Lifecycle, Role, RunStatus, StopReason};
use demi_protocol::attach::{AttachResult, AttachStatus, LeaseState};

const UNPROVEN: &str = "no durable proof that the interactive writer did not start or was reaped; attach lease retained";

enum Admit {
    Reply(AttachResult),
    Proceed(Box<AgentRecord>, bool),
}

impl Actor {
    pub(super) fn save_attach(&self) -> Result<()> {
        if let Some(l) = &self.attach.lease {
            self.d.reg.save_lease(&self.id, l)?;
        }
        self.d.publish_row(&self.id);
        Ok(())
    }

    pub(super) async fn attach_begin(&mut self, force: bool, reply: AttachBeginReply) {
        if let Err(e) = self.d.require_open() {
            let _ = reply.send(Err(AttachBeginError::NotAdmitted(e)));
            return;
        }
        let (rec, reserved) = match self.attach_admit().await {
            Ok(Admit::Reply(result)) => {
                let _ = reply.send(Ok(result));
                return;
            }
            Ok(Admit::Proceed(rec, reserved)) => (*rec, reserved),
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        // Intent is committed before interrupt, stdin close, or zmx spawn.
        let committed = attach::prepare_writer_cwd(&self.d, &rec)
            .and_then(|()| attach::argv(&self.d, &rec, false).map(|_| ()))
            .and_then(|()| {
                self.attach.lease = Some(Lease::new(&self.d.cfg, &rec, force));
                self.save_attach().inspect_err(|_| self.attach.lease = None)
            });
        if let Err(e) = committed {
            if reserved {
                self.set_lifecycle(rec.lifecycle);
            }
            let _ = reply.send(Err(AttachBeginError::Unconfirmed(e)));
            return;
        }
        self.attach.replies.push(reply);
        // A dormant attach has no input to close. For a live harness, only
        // mark this after its receipt/idle gate, not on an unsolicited exit.
        self.attach.closed = self.conn.is_none();
        self.checking_idle = false;
        if force
            && self.conn.is_some()
            && let Err(e) = self.interrupt(None, false).await
        {
            self.attach_failed(e);
        }
        self.attach_poll().await;
    }

    /// Every refusal and the admission reservation that precede an attach's
    /// committed lease.
    async fn attach_admit(&mut self) -> std::result::Result<Admit, AttachBeginError> {
        use AttachBeginError::NotAdmitted;
        let rec = self.record().map_err(NotAdmitted)?;
        self.check_conversation_writer(&rec).map_err(NotAdmitted)?;
        attach::explicit_project_model(&self.d, &rec).map_err(NotAdmitted)?;
        let agent_id = self.id.0.clone();
        if let Some(l) = &self.attach.lease {
            if l.status.state == LeaseState::Attached {
                return Ok(Admit::Reply(l.result(&self.d.cfg, &rec)));
            }
            if l.active() {
                let name = self.record().map_or_else(|_| self.id.0.clone(), |r| r.name);
                return Err(NotAdmitted(if l.status.state == LeaseState::Releasing {
                    format!(
                        "an attach to {name} is already waiting for its turn to settle; \
                         run `demi repair attach --id {agent_id} --release` to cancel it"
                    )
                } else {
                    format!(
                        "{name} is returning from an attach; run `demi repair attach --id {agent_id}` again in a moment"
                    )
                }));
            }
        }
        if self.stopping.is_some() {
            return Err(NotAdmitted("agent is stopping".into()));
        }
        // Refuse every failed agent (send/resume refuse only a failed
        // workspace and otherwise relaunch): a failed attach would turn it
        // into a parked one and erase why it failed.
        if let Lifecycle::Failed { message } = &rec.lifecycle {
            let (name, reason) = (&rec.name, message.lines().next().unwrap_or(""));
            let workspace = rec
                .workspace_id
                .as_ref()
                .map(|w| self.d.reg.workspace(w))
                .transpose()
                .map_err(NotAdmitted)?
                .flatten()
                .map(|w| w.state)
                .filter(|state| !state.is_active());
            return Err(NotAdmitted(match workspace {
                // send/resume refuse this too: there is nothing to relaunch.
                Some(state) => format!(
                    "{name} failed: {reason}; its workspace is {state}. If you intend to discard an eligible workspace, use `demi agent remove <agent>` and dispatch again"
                ),
                None => format!(
                    "{name} failed: {reason}; `demi message send` or `demi agent resume` relaunches it, then attach with ID: `demi repair attach --id {}`",
                    self.id.0
                ),
            }));
        }
        // Refuse a changed MCP issuer or repository before closing a healthy
        // RPC writer; the actual attach launch verifies again after release.
        let bound = self
            .d
            .reg
            .project_repository(&rec.id)
            .map_err(NotAdmitted)?;
        crate::mcp::project_handoff(&self.d, &rec, bound.as_ref())
            .await
            .map_err(NotAdmitted)?;
        let reserved = self.conn.is_none();
        if reserved
            && matches!(
                rec.lifecycle,
                Lifecycle::Parked { .. } | Lifecycle::Stopped(_)
            )
            && self
                .d
                .reg
                .latest_launch(&self.id)
                .map_err(NotAdmitted)?
                .is_none()
        {
            // An unstarted dispatch may not have a prepared workspace. Its
            // original task is still in the spec and idle handback would
            // consume the first launch without delivering that task.
            return Err(NotAdmitted(format!(
                "{} has never launched; run `demi agent resume <agent>` before attaching",
                rec.name
            )));
        }
        if reserved {
            let repo = self.d.writer_repo(&rec).await.map_err(NotAdmitted)?;
            self.d.reserve_attach(&self.id, repo.as_deref())?;
        }
        Ok(Admit::Proceed(Box::new(rec), reserved))
    }

    /// A fresh RPC return with no prompt is idle, whether or not hydration
    /// worked. Do not race a send already queued behind hydration.
    pub(super) fn idle_after_hydrate(&mut self) {
        let runtime = self.runtime();
        if runtime.status == RunStatus::Starting && !runtime.awaiting_input && !runtime.driver_busy
        {
            let _ = self.set_run_status(RunStatus::Idle);
        }
    }

    pub(super) fn attach_failed(&mut self, message: String) {
        self.finish_failed_attach(message, false);
    }

    fn finish_failed_attach(&mut self, message: String, no_spawn: bool) {
        let no_writer_lifecycle = match self.record() {
            Ok(record) if record.role == Role::Worker => Lifecycle::Parked { auto: None },
            Ok(_) | Err(_) => Lifecycle::Stopped(StopReason::User),
        };
        if let Some(l) = &mut self.attach.lease {
            l.status.state = LeaseState::Failed;
            l.status.notice = Some(message.clone());
            if let Err(e) = self.d.reg.save_lease_with_proof(&self.id, l, no_spawn) {
                eprintln!("demid: lease persistence failed: {e}");
            }
        }
        self.d.publish_row(&self.id);
        self.set_lifecycle(if self.conn.is_some() {
            Lifecycle::Running
        } else {
            no_writer_lifecycle
        });
        for r in self.attach.replies.drain(..) {
            let _ = r.send(Err(AttachBeginError::Unconfirmed(message.clone())));
        }
    }

    pub(super) async fn attach_poll(&mut self) {
        if self.d.closing() {
            return;
        }
        let Some(mut l) = self.attach.lease.clone() else {
            return;
        };
        match l.status.state {
            LeaseState::Releasing => {
                let runtime = self.runtime();
                if runtime.connected {
                    if runtime.attach_idle_candidate() && !self.attach.closed {
                        let idle = self.codec.as_ref().map(|c| c.idle());
                        if idle == Some(Idle::Confirmed) {
                            self.attach.closed = true;
                            self.close_stdin().await;
                        } else if !self.checking_idle && idle != Some(Idle::AwaitingReceipts) {
                            self.checking_idle = true;
                            if let Err(e) = self.write_cmd(HarnessCommand::GetState).await {
                                self.attach_failed(e);
                            }
                        }
                    }
                    return;
                }
                if !self.attach.closed {
                    self.attach_failed(
                        "the headless harness exited before confirming idle for attach".into(),
                    );
                    return;
                }
                let rec = match self.record() {
                    Ok(r) => r,
                    Err(e) => {
                        self.attach_failed(e);
                        return;
                    }
                };
                let workspace_guard = match self.d.lock_launch_workspace(&rec).await {
                    Ok(guard) => guard,
                    Err(e) => {
                        self.attach_failed(e);
                        return;
                    }
                };
                if let Err(e) = attach::prepare_writer_cwd(&self.d, &rec) {
                    self.attach_failed(e);
                    return;
                }
                let places = match crate::cache::places(&self.d, &rec).await {
                    Ok(places) => places,
                    Err(e) => {
                        self.attach_failed(e);
                        return;
                    }
                };
                match attach::arm(&self.d.cfg, &self.id, &l) {
                    Ok(true) => {}
                    Ok(false) => return,
                    Err(e) => {
                        self.attach_failed(e);
                        return;
                    }
                }
                // The RPC writer is gone with positive proof, so its saved tail is final.
                l.since = self.d.cfg.harness.entry_tail(&rec.session_ref);
                // Commit the attached lease and lifecycle before external creation.
                // Reconcile watches this exact name if demid dies inside zmx create.
                l.status.state = LeaseState::Attached;
                self.attach.lease = Some(l.clone());
                if let Err(e) = self.save_attach() {
                    // No create was attempted. Invalidate the prepared argv/exact
                    // authority if possible, even if the registry write was uncertain.
                    let _ = attach::revoke(&self.d.cfg, &self.id, &l);
                    self.attach_failed(e);
                    return;
                }
                // The durable active lease protects the workspace from now on.
                drop(workspace_guard);
                if let Err(e) = attach::create(&self.d, &rec, &l, &places).await {
                    match attach::exists(&self.d.cfg, &l.status.zmx_session).await {
                        Ok(true) => self.attach_notice(&l, e),
                        Ok(false)
                            if attach::revoke(&self.d.cfg, &self.id, &l)
                                == Ok(ReturnProof::NoSpawn) =>
                        {
                            self.finish_failed_attach(e, true);
                            return;
                        }
                        gone_or_unknown => {
                            let notice = match gone_or_unknown {
                                Err(probe) => format!("{e}; {probe}; attach lease retained"),
                                _ => e,
                            };
                            self.attach_notice(&l, notice.clone());
                            for r in self.attach.replies.drain(..) {
                                let _ = r.send(Err(AttachBeginError::Unconfirmed(notice.clone())));
                            }
                            // Keep the exact lease until the watcher can both observe
                            // disappearance and revoke the generation under flock.
                            // In particular, zmx create can report an error after launch.
                            return;
                        }
                    }
                }
                for r in self.attach.replies.drain(..) {
                    let _ = r.send(Ok(l.result(&self.d.cfg, &rec)));
                }
            }
            LeaseState::Attached => {
                match attach::exists(&self.d.cfg, &l.status.zmx_session).await {
                    Ok(true) => return,
                    Err(e) => {
                        self.attach_notice(&l, e);
                        return;
                    }
                    Ok(false) => {}
                }
                match attach::revoke(&self.d.cfg, &self.id, &l) {
                    Ok(ReturnProof::Busy) => return,
                    Ok(ReturnProof::NoSpawn) => {
                        self.finish_failed_attach(l.status.notice.unwrap_or_else(|| {
                            "the interactive harness did not start; attach authority revoked".into()
                        }), true);
                        return;
                    }
                    Ok(ReturnProof::Unproven) => {
                        self.attach_notice(&l, UNPROVEN.into());
                        return;
                    }
                    Err(e) => {
                        self.attach_notice(&l, e);
                        return;
                    }
                    Ok(ReturnProof::Reaped) => {}
                }
                if self.d.closing() {
                    return;
                }
                // Continue on Demi's exact session, even if Pi switched sessions.
                let mut returning = l.clone();
                returning.status.state = LeaseState::Resuming;
                returning.status.notice = (!returning.exit.is_file())
                    .then(|| "the interactive harness was reaped but has no exit details".into());
                self.attach.lease = Some(returning);
                if let Err(e) = self.save_attach() {
                    // Retry the transition, still without a new writer.
                    self.attach_notice(&l, e);
                    return;
                }
                // No task, resume message or replay. Start one idle RPC writer.
                if let Err(e) = self.launch().await {
                    if self.conn.is_some() {
                        self.fail_transport(e.clone());
                    }
                    self.attach_failed(e);
                }
                // The logged hydration response completes the lease, not
                // merely exec readiness.
            }
            LeaseState::Resuming => {
                // A daemon restart fails this phase before creating a dormant
                // actor. Only the current launch may finish hydration here.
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

    fn attach_notice(&mut self, lease: &Lease, message: String) {
        if self.attach.lease.as_ref().is_some_and(|current| {
            current.status.state == lease.status.state
                && current.status.notice.as_ref() == Some(&message)
        }) {
            return;
        }
        let mut lease = lease.clone();
        lease.status.notice = Some(message);
        self.attach.lease = Some(lease);
        if let Err(e) = self.save_attach() {
            eprintln!("demid: lease persistence failed: {e}");
        }
    }

    /// Ends an active lease and parks workers (stopping directors), but not
    /// while an interactive writer could still be alive.
    pub(super) async fn attach_release(
        &mut self,
    ) -> std::result::Result<AttachStatus, AttachReleaseError> {
        let Some(l) = self.attach.lease.clone().filter(Lease::active) else {
            return Err(AttachReleaseError::NoActiveLease);
        };
        // A wait that has not closed stdin is only intent: cancelling it
        // leaves the RPC harness running under Demi, its turn untouched.
        if l.status.state == LeaseState::Releasing && self.attach.closed {
            return Err(AttachReleaseError::TooLate);
        }
        if l.status.state == LeaseState::Releasing && self.conn.is_some() {
            self.attach_failed("attach cancelled by the owner before the turn settled".into());
            return self
                .attach
                .lease
                .as_ref()
                .map(|l| l.status.clone())
                .ok_or(AttachReleaseError::LeaseLost);
        }
        let agent_id = self.id.0.clone();
        let locked = || AttachReleaseError::SessionLocked {
            agent_id: agent_id.clone(),
        };
        if self.conn.is_some() {
            return Err(locked());
        }
        let mut no_spawn = false;
        if l.status.state == LeaseState::Attached {
            // Refuse if listed; an inconclusive zmx probe is only advisory
            // here. The lock and generation proof decide whether a stuck
            // lease can safely be ended without launching RPC.
            if attach::exists(&self.d.cfg, &l.status.zmx_session).await == Ok(true) {
                return Err(AttachReleaseError::ZmxSessionLive {
                    session: l.status.zmx_session,
                });
            }
            match attach::revoke(&self.d.cfg, &self.id, &l)
                .map_err(AttachReleaseError::ProofUnavailable)?
            {
                ReturnProof::Busy => return Err(locked()),
                ReturnProof::Unproven => {
                    self.attach_notice(&l, UNPROVEN.into());
                    return Err(AttachReleaseError::ProofUnavailable(UNPROVEN.into()));
                }
                ReturnProof::NoSpawn => no_spawn = true,
                ReturnProof::Reaped => {}
            }
        } else if self
            .d
            .writer_busy(&self.id)
            .map_err(AttachReleaseError::ProofUnavailable)?
        {
            return Err(locked());
        }
        self.attach.awaiting_hydrate = false;
        let notice = match self.record() {
            Ok(record) if record.role == Role::Worker => "released by the owner; parked",
            Ok(_) | Err(_) => "released by the owner; director stopped",
        };
        self.finish_failed_attach(notice.into(), no_spawn);
        self.attach
            .lease
            .as_ref()
            .map(|l| l.status.clone())
            .ok_or(AttachReleaseError::LeaseLost)
    }

    /// Append what followed the lease's tail; a session with nothing saved
    /// before the attach is read whole.
    pub(super) async fn hydrate(&mut self) -> Result<()> {
        let since = self.d.reg.lease(&self.id)?.and_then(|l| l.since);
        self.attach.awaiting_hydrate = true;
        self.write_cmd(HarnessCommand::Hydrate { since }).await
    }
}
