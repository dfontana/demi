use super::*;

impl Actor {
    pub(super) async fn retire_director(&mut self, reply: oneshot::Sender<Result<()>>) {
        let rec = match self.record() {
            Ok(rec) => rec,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if rec.role != Role::Director {
            let _ = reply.send(Err("agent is not the global director".into()));
            return;
        }
        let lease_active = match self.d.reg.lease(&self.id) {
            Ok(lease) => lease.is_some_and(|lease| lease.active()),
            Err(error) => {
                let _ = reply.send(Err(format!("cannot verify director attach state: {error}")));
                return;
            }
        };
        if lease_active || rec.lifecycle == Lifecycle::Attached {
            let _ = reply.send(Err(DIRECTOR_ATTACH_REFUSAL.into()));
            return;
        }
        if self.stopping.is_some() {
            let _ = reply.send(Err("director is already stopping".into()));
            return;
        }
        if self.conn.is_some() {
            let busy = self.status.is_starting_or_mid_turn()
                || self.awaiting_input
                || self
                    .codec
                    .as_ref()
                    .is_some_and(|codec| codec.is_busy() || codec.has_open_requests());
            if busy {
                let _ = reply.send(Err(
                    "director is busy or has an open question; interrupt or let it settle before `demi director new`".into(),
                ));
                return;
            }
            self.stop(StopMode::Kill, None, Some(reply)).await;
            return;
        }
        if shim::alive(&self.d.cfg.paths.agent_dir(&self.id)) {
            let _ = reply.send(Err(
                "director has a live shim whose state is unavailable; refusing replacement".into(),
            ));
            return;
        }
        // Cancel a not-yet-admitted director before replacing it, too.
        if matches!(rec.lifecycle, Lifecycle::Queued | Lifecycle::Starting) {
            self.stop(StopMode::Kill, None, Some(reply)).await;
            return;
        }
        let _ = reply.send(Ok(()));
    }

    pub(super) async fn stop(
        &mut self,
        mode: StopMode,
        auto_park: Option<AutoPark>,
        reply: Option<oneshot::Sender<Result<()>>>,
    ) {
        if mode == StopMode::Park {
            match self.record() {
                Ok(record) if record.role == Role::Director => {
                    if let Some(reply) = reply {
                        let _ = reply.send(Err(
                            "directors never park; use `demi stop --kill` only when you intend to stop one".into(),
                        ));
                    }
                    return;
                }
                Ok(_) => {}
                Err(error) => {
                    if let Some(reply) = reply {
                        let _ = reply.send(Err(error));
                    }
                    return;
                }
            }
        }
        if self.conn.is_none() {
            match self.d.cancel_queued(&self.id, mode) {
                Ok(true) => {
                    self.d.drain_queue();
                    if let Some(reply) = reply {
                        let _ = reply.send(Ok(()));
                    }
                    return;
                }
                Err(e) => {
                    if let Some(reply) = reply {
                        let _ = reply.send(Err(e));
                    }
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
            if let Some(reply) = reply {
                let _ = reply.send(Ok(()));
            }
            return;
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
                self.signal(Signal::SIGTERM).await;
            }
            return;
        }
        if let Some(info) = &auto_park {
            if let Err(error) = self.persist_auto_park(info) {
                eprintln!(
                    "demid: {}: cannot persist auto-park intent: {error}",
                    self.id
                );
                if let Some(reply) = reply {
                    let _ = reply.send(Err(error));
                }
                return;
            }
        } else {
            self.persist_stop(Some(mode));
        }
        let mut s = Stopping {
            mode,
            replies: reply.into_iter().collect(),
            deadline: Instant::now() + PARK_GRACE,
            escalated: false,
            terminal_lifecycle: auto_park.map(|auto| Lifecycle::Parked { auto: Some(auto) }),
        };
        match mode {
            StopMode::Park => {
                let busy = self.status.needs_interrupt_before_park();
                let dialogs = self.codec.as_ref().is_some_and(|c| c.has_open_requests());
                if busy || dialogs {
                    let _ = self.interrupt(None).await;
                } else {
                    self.close_stdin().await;
                    s.escalated = true;
                }
            }
            StopMode::Kill => {
                self.signal(Signal::SIGTERM).await;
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
            self.signal(Signal::SIGKILL).await;
        } else {
            s.escalated = true;
            s.deadline = Instant::now() + PARK_GRACE;
            self.close_stdin().await;
        }
    }

    pub(super) async fn close_stdin(&mut self) {
        self.req(ShimRequest::CloseStdin, None).await;
    }

    async fn signal(&mut self, sig: Signal) {
        self.req(
            ShimRequest::Signal {
                sig: sig.into(),
                group: true,
            },
            None,
        )
        .await;
    }

    /// A normalized adapter outcome, not a Pi wire record. Persist the
    /// terminal reason and stop intent before the settled process is parked.
    pub(super) fn begin_rate_limit_stop(&mut self) {
        if self.stopping.is_some() {
            return;
        }
        let terminal_lifecycle = Lifecycle::Stopped(StopReason::RateLimited { resets_at: None });
        self.set_lifecycle(terminal_lifecycle.clone());
        self.persist_stop(Some(StopMode::Park));
        self.stopping = Some(Stopping {
            mode: StopMode::Park,
            replies: Vec::new(),
            deadline: Instant::now() + PARK_GRACE,
            escalated: false,
            terminal_lifecycle: Some(terminal_lifecycle),
        });
    }
}
