use super::{Actor, DIRECTOR_ATTACH_REFUSAL, KILL_GRACE, PARK_GRACE, Stopping, answer};
use crate::util::Result;
use demi_protocol::agent::{AutoPark, Lifecycle, Role, RunStatus, StopReason};
use demi_protocol::daemon::StopMode;
use tokio::sync::oneshot;
use tokio::time::Instant;

impl Actor {
    pub(super) async fn retire_director(&mut self, reply: oneshot::Sender<Result<()>>) {
        match self.director_retirement() {
            Ok(true) => self.stop(StopMode::Kill, None, Some(reply), false).await,
            result => {
                let _ = reply.send(result.map(|_| ()));
            }
        }
    }

    /// `Ok(true)` when the director must be killed before replacement,
    /// `Ok(false)` when it is already gone.
    fn director_retirement(&self) -> Result<bool> {
        let rec = self.record()?;
        if rec.role != Role::Director {
            return Err("agent is not a director".into());
        }
        let lease_active = self
            .d
            .reg
            .lease(&self.id)
            .map_err(|error| format!("cannot verify director attach state: {error}"))?
            .is_some_and(|lease| lease.active());
        if lease_active || rec.lifecycle == Lifecycle::Attached {
            return Err(DIRECTOR_ATTACH_REFUSAL.into());
        }
        if self.stopping.is_some() {
            return Err("director is already stopping".into());
        }
        if self.conn.is_some() {
            let busy = self.compacting()
                || self.compaction_queued != 0
                || self.status.is_starting_or_mid_turn()
                || self.awaiting_input
                || self
                    .codec
                    .as_ref()
                    .is_some_and(|codec| codec.is_busy() || codec.has_open_requests());
            if busy {
                return Err(
                    "director is busy or has an open question; interrupt or let it settle before `demi agent director recreate`".into(),
                );
            }
            return Ok(true);
        }
        if self.d.writer_busy(&self.id)? {
            return Err("director has an unresolved writer; refusing replacement".into());
        }
        // Cancel a not-yet-admitted director before replacing it, too.
        Ok(matches!(
            rec.lifecycle,
            Lifecycle::Queued | Lifecycle::Starting
        ))
    }

    pub(super) async fn stop(
        &mut self,
        mode: StopMode,
        auto_park: Option<AutoPark>,
        reply: Option<oneshot::Sender<Result<()>>>,
        guarded_park: bool,
    ) {
        if mode == StopMode::Park {
            if crate::panel::fenced(&self.d, &self.id).unwrap_or(true) {
                answer(
                    reply,
                    Err(
                        "panel job in progress or outcome unknown; settle or stop its writer"
                            .into(),
                    ),
                );
                return;
            }
            match self.record() {
                Ok(record) if record.role == Role::Director => {
                    answer(
                        reply,
                        Err("directors never park; use `demi agent stop --kill <director>` only when you intend to stop one".into()),
                    );
                    return;
                }
                Ok(_) => {}
                Err(error) => {
                    answer(reply, Err(error));
                    return;
                }
            }
        }
        if self.conn.is_none() {
            match self.d.cancel_queued(&self.id, mode) {
                Ok(true) => {
                    self.d.drain_queue();
                    answer(reply, Ok(()));
                    return;
                }
                Err(e) => {
                    answer(reply, Err(e));
                    return;
                }
                Ok(false) => {}
            }
            // Killing a parked agent marks it stopped. A later `send` or
            // `resume` still relaunches it.
            if mode == StopMode::Kill
                && self
                    .record()
                    .is_ok_and(|r| matches!(r.lifecycle, Lifecycle::Parked { .. }))
            {
                self.set_lifecycle(Lifecycle::Stopped(StopReason::User));
            }
            answer(reply, Ok(()));
            return;
        }
        if mode == StopMode::Kill {
            self.d.panels.revoke(&self.id, self.launch);
        }
        if let Some(s) = self.stopping.as_mut() {
            if let Some(reply) = reply {
                s.replies.push(reply);
            }
            // A kill overrides a park in progress.
            if mode == StopMode::Kill && s.mode == StopMode::Park {
                s.mode = StopMode::Kill;
                s.terminal_lifecycle = None;
                s.escalated = true;
                s.deadline = Instant::now() + KILL_GRACE;
                self.persist_stop(Some(StopMode::Kill));
                self.abort_input(super::AGENT_STOPPING);
                self.stop_writer();
            }
            return;
        }
        if let Some(info) = &auto_park {
            if let Err(error) = self.persist_auto_park(info) {
                eprintln!(
                    "demid: {}: cannot persist auto-park intent: {error}",
                    self.id
                );
                answer(reply, Err(error));
                return;
            }
        } else {
            self.persist_stop(Some(mode));
        }
        let (replies, tree_park_reply) = if guarded_park {
            (Vec::new(), reply)
        } else {
            (reply.into_iter().collect(), None)
        };
        let mut s = Stopping {
            mode,
            replies,
            tree_park_reply,
            deadline: Instant::now() + PARK_GRACE,
            escalated: false,
            terminal_lifecycle: auto_park.map(|auto| Lifecycle::Parked { auto: Some(auto) }),
        };
        match mode {
            StopMode::Park => {
                // Only idle and starting may close stdin without an
                // interrupt; rate-limited and error statuses still need one.
                let busy = self.compacting()
                    || !matches!(self.status, RunStatus::Idle | RunStatus::Starting);
                let dialogs = self.codec.as_ref().is_some_and(|c| c.has_open_requests());
                if busy || dialogs {
                    let _ = self.interrupt(None, false).await;
                } else {
                    self.close_stdin().await;
                    s.escalated = true;
                }
            }
            StopMode::Kill => {
                self.abort_input(super::AGENT_STOPPING);
                self.stop_writer();
                s.escalated = true;
                s.deadline = Instant::now() + KILL_GRACE;
            }
        }
        self.stopping = Some(s);
    }

    pub(super) async fn stop_timeout(&mut self) {
        let Some(s) = self.stopping.as_mut() else {
            return;
        };
        if s.escalated {
            s.deadline = Instant::now() + KILL_GRACE;
            self.abort_input(super::AGENT_STOPPING);
            self.stop_writer();
        } else {
            s.escalated = true;
            s.deadline = Instant::now() + PARK_GRACE;
            self.close_stdin().await;
        }
    }

    pub(super) async fn close_stdin(&mut self) {
        if let Some(conn) = self.conn.as_mut() {
            conn.close_input();
        }
    }

    /// A normalized adapter outcome, not a Pi wire record. Persist the
    /// terminal reason and stop intent before the settled process is parked.
    pub(super) fn begin_rate_limit_stop(&mut self) {
        if self.stopping.is_some() {
            return;
        }
        self.d.panels.revoke(&self.id, self.launch);
        let terminal_lifecycle = Lifecycle::Stopped(StopReason::RateLimited { resets_at: None });
        self.set_lifecycle(terminal_lifecycle.clone());
        self.persist_stop(Some(StopMode::Park));
        self.stopping = Some(Stopping {
            mode: StopMode::Park,
            replies: Vec::new(),
            tree_park_reply: None,
            deadline: Instant::now() + PARK_GRACE,
            escalated: false,
            terminal_lifecycle: Some(terminal_lifecycle),
        });
    }
}
