use super::*;

impl Actor {
    /// Cancel dialogs, clear the queue and abort; `reply` gets the cleared
    /// texts once the harness reports them (or none if it exits first).
    pub(super) async fn interrupt(
        &mut self,
        reply: Option<oneshot::Sender<Result<Vec<String>>>>,
    ) -> Result<()> {
        match self.write_cmd(AgentCommand::Interrupt).await {
            Ok(()) => {
                self.clearing.push_back(Clearing {
                    reply,
                    requeue: false,
                });
                Ok(())
            }
            Err(e) => {
                if let Some(r) = reply {
                    let _ = r.send(Err(e.clone()));
                }
                Err(e)
            }
        }
    }

    pub(super) async fn deliver(&mut self, text: String, reply: oneshot::Sender<Result<()>>) {
        let ready = async {
            if self.stopping.is_some() {
                return Err(AGENT_STOPPING.into());
            }
            if self.conn.is_none() {
                if !matches!(self.record()?.lifecycle, Lifecycle::Parked { .. }) {
                    return Err("parent is not running or parked".into());
                }
                // The delivery row remains pending while its parent's idle
                // relaunch queues; do not store/replay a second prompt intent.
                if !self.relaunch(None).await? {
                    return Err("parent relaunch queued for capacity".into());
                }
            } else if self.settled() {
                self.refresh_stale_workspace().await?;
            }
            let text = self.with_stale_note(text);
            let codec = self.codec.as_mut().ok_or(AGENT_NOT_RUNNING)?;
            let encoded = codec.encode(&AgentCommand::Send {
                text,
                mode: SendMode::FollowUp,
                origin: Origin::Demi,
            })?;
            if encoded.lines.len() != 1 {
                return Err("delivery requires one correlated send".into());
            }
            let line = encoded.lines.into_iter().next().unwrap();
            let id = delivery_response_id(&encoded.response_ids, || codec.send_id(&line))
                .ok_or(DELIVERY_ACK_REFUSAL)?;
            Ok((id, line))
        }
        .await;
        match ready {
            Ok((id, line)) => {
                self.notification_prompts.insert(id.clone());
                self.delivery_receipts.insert(id.clone(), reply);
                self.awaiting_input = true;
                if !self
                    .req(ShimRequest::Write { line: Some(line) }, Some(id.clone()))
                    .await
                {
                    self.delivery_receipts.remove(&id);
                    self.notification_prompts.remove(&id);
                }
            }
            Err(e) => {
                let _ = reply.send(Err(e));
            }
        }
    }

    pub(super) async fn write_cmd(&mut self, cmd: AgentCommand) -> Result<()> {
        self.write_tagged(cmd, None).await
    }

    pub(super) async fn write_tagged(
        &mut self,
        cmd: AgentCommand,
        tag: Option<String>,
    ) -> Result<()> {
        let (Some(codec), true) = (self.codec.as_mut(), self.conn.is_some()) else {
            return Err(AGENT_NOT_RUNNING.into());
        };
        let encoded = codec.encode(&cmd)?;
        if matches!(cmd, AgentCommand::Send { .. }) {
            self.notification_prompts
                .extend(encoded.response_ids.iter().cloned());
            self.awaiting_input = true;
        }
        for line in encoded.lines {
            if !self
                .req(ShimRequest::Write { line: Some(line) }, tag.clone())
                .await
            {
                for id in &encoded.response_ids {
                    self.notification_prompts.remove(id);
                }
                return Err(SHIM_CONNECTION_FAILED.into());
            }
        }
        Ok(())
    }

    pub(super) fn validate_prompt_with_commands(
        &self,
        text: &str,
        commands: &[CommandInfo],
    ) -> Result<()> {
        let name = text
            .trim_start()
            .strip_prefix('/')
            .and_then(|body| body.split_ascii_whitespace().next())
            .unwrap_or_default();
        if let Some(command) = commands.iter().find(|command| command.name == name)
            && command.source != CommandSource::Builtin
        {
            return if command.action == CommandAction::AttachOnly {
                Err(format!(
                    "Pi command `/{name}` needs Pi's TUI; attach with `space a`"
                ))
            } else {
                Ok(())
            };
        }
        self.d.cfg.harness.validate_prompt(text)
    }

    /// A send to a stopped agent relaunches it; one interrupted mid-turn
    /// gets the resume message ahead of the text, as `resume` would send.
    pub(super) async fn send(
        &mut self,
        mut text: String,
        mode: SendMode,
        origin: Origin,
        reply: oneshot::Sender<Result<Disposition>>,
    ) {
        let mut held = Vec::new();
        let result = async {
            if self.stopping.is_some() {
                return Err(AGENT_STOPPING.into());
            }
            let mut disposition = Disposition::Sent;
            if self.conn.is_none() {
                if let Some(commands) = &self.commands {
                    self.validate_prompt_with_commands(&text, commands)?;
                } else {
                    self.d.cfg.harness.validate_prompt(&text)?;
                }
                let rec = self.record()?;
                match rec.lifecycle {
                    Lifecycle::Attached => return Err("the agent is attached".into()),
                    Lifecycle::Queued => {
                        // Held in the durable intent and delivered after
                        // admission; the sender is told it queued.
                        let prompt = Prompt {
                            text: text.clone(),
                            mode,
                            origin,
                        };
                        if self.d.add_queued_prompt(&self.id, prompt)? {
                            return Ok(Disposition::Queued);
                        }
                        return Err(
                            "the agent left the queue while the message was sent; send it again"
                                .into(),
                        );
                    }
                    Lifecycle::Starting => return Err("the agent is still starting".into()),
                    _ => {}
                }
                // A cancelled, never-launched dispatch still owes its
                // original task: it goes first (as `resume` would send it),
                // then any held messages (`merge_held`), then this text.
                let resume = self.resume_text(&rec);
                let task = (self.launch == 0)
                    .then(|| rec.spec.task.clone())
                    .flatten()
                    .filter(|_| resume.is_none());
                if let Some(resume) = resume {
                    text = format!("{resume}\n\n{text}");
                }
                let own = Prompt {
                    text: text.clone(),
                    mode,
                    origin,
                };
                let repo = self.d.writer_repo(&rec).await?;
                let mut intent = match task {
                    Some(task) => LaunchIntent {
                        prepare: rec.workspace_id.is_none(),
                        prompt: Some(Prompt {
                            text: task,
                            mode: SendMode::Auto,
                            origin: Origin::Demi,
                        }),
                        followups: vec![own],
                    },
                    None => LaunchIntent {
                        prepare: self.launch == 0 && rec.workspace_id.is_none(),
                        prompt: Some(own),
                        followups: Vec::new(),
                    },
                };
                if !self.d.submit(&self.id, repo.as_deref(), &mut intent)? {
                    return Ok(Disposition::Queued);
                }
                // Immediate sends retain their caller until Pi's receipt. A
                // queued send is durable and runs through execute_launch later.
                // Held messages merged ahead of this one (`merge_held`) are
                // delivered by the launch; this send's own text came last.
                if intent.followups.is_empty() {
                    intent.prompt = None;
                } else {
                    intent.followups.pop();
                }
                if let Err(error) = self.execute_launch(intent).await {
                    self.fail(error.clone());
                    return Err(error);
                }
                disposition = Disposition::Relaunched;
            } else {
                if self.settled() {
                    // This send starts a new turn: never update mid-turn.
                    self.refresh_stale_workspace().await?;
                }
                // Messages a queued stop held (an attach since then launched
                // without them) go ahead of this one, in their own modes.
                held = self.d.take_held_prompts(&self.id)?;
            }
            Ok::<_, String>(disposition)
        }
        .await;
        match result {
            Err(error) => {
                let _ = reply.send(Err(error));
            }
            Ok(Disposition::Queued) => {
                let _ = reply.send(Ok(Disposition::Queued));
            }
            Ok(disposition) => {
                for Prompt { text, mode, origin } in held {
                    self.send_running(text, mode, origin, Disposition::Sent, None)
                        .await;
                }
                self.send_running(text, mode, origin, disposition, Some(reply))
                    .await
            }
        }
    }

    pub(super) async fn send_running(
        &mut self,
        text: String,
        mode: SendMode,
        origin: Origin,
        disposition: Disposition,
        reply: Option<oneshot::Sender<Result<Disposition>>>,
    ) {
        if text.trim_start().starts_with('/') && self.commands.is_none() {
            let pending = PendingControl::SendPreflight {
                text,
                mode,
                origin,
                disposition,
                reply,
            };
            let _ = self.write_control(AgentCommand::GetCommands, pending).await;
        } else {
            let validation = if let Some(commands) = &self.commands {
                self.validate_prompt_with_commands(&text, commands)
            } else {
                self.d.cfg.harness.validate_prompt(&text)
            };
            if let Err(error) = validation {
                if let Some(reply) = reply {
                    let _ = reply.send(Err(error));
                }
                return;
            }
            let text = self.with_stale_note(text);
            let pending = PendingControl::Prompt { reply, disposition };
            let _ = self
                .write_control(AgentCommand::Send { text, mode, origin }, pending)
                .await;
        }
    }

    /// The resume message for an agent interrupted mid-turn (DESIGN §4).
    fn resume_text(&self, rec: &AgentRecord) -> Option<String> {
        let rate_limited = matches!(
            rec.lifecycle,
            Lifecycle::Stopped(StopReason::RateLimited { .. })
        );
        let Lifecycle::Interrupted { reason } = &rec.lifecycle else {
            return rate_limited.then(|| {
                RESUME_MESSAGE
                    .replace("{reason}", "the previous turn stopped on a rate limit")
                    .replace(
                        "{time}",
                        &crate::util::iso8601(self.last_at.unwrap_or(rec.created_at)),
                    )
            });
        };
        let mid_turn = rec
            .last_status_before_interrupt
            .is_some_and(|status| status.is_mid_turn());
        let why = reason
            .as_deref()
            .and_then(|r| r.lines().next())
            .map_or("its process ended".into(), |r| {
                format!("its process ended: {r}")
            });
        let when = self.last_at.unwrap_or(rec.created_at);
        mid_turn.then(|| {
            RESUME_MESSAGE
                .replace("{reason}", &why)
                .replace("{time}", &crate::util::iso8601(when))
        })
    }

    /// Relaunches a stopped agent. An agent cut off mid-turn gets the resume
    /// message (DESIGN §4 Resume); nothing is replayed.
    pub(super) async fn resume(&mut self) -> Result<()> {
        if self.conn.is_some() {
            // A rate-limit stop shows `stopped` before Pi has exited.
            return Err(if self.stopping.is_some() {
                AGENT_STOPPING.into()
            } else {
                "the agent is running".into()
            });
        }
        let rec = self.record()?;
        if matches!(
            rec.lifecycle,
            Lifecycle::Attached | Lifecycle::Queued | Lifecycle::Starting
        ) {
            return Err("the agent is not stopped".into());
        }
        let resume = self.resume_text(&rec).or_else(|| {
            // A cancelled, never-launched dispatch still has its original task.
            (self.launch == 0).then(|| rec.spec.task.clone()).flatten()
        });
        self.relaunch(resume.map(|text| Prompt {
            text,
            mode: SendMode::Auto,
            origin: Origin::Demi,
        }))
        .await?;
        Ok(())
    }

    /// No turn is running or waiting to start: the next prompt starts one.
    pub(super) fn settled(&self) -> bool {
        self.status.is_settled()
            && !self.awaiting_input
            && self
                .codec
                .as_ref()
                .is_none_or(|c| !c.has_open_requests() && !c.is_busy())
            && !self.pending_controls.values().any(|p| {
                matches!(
                    p,
                    PendingControl::Prompt { .. } | PendingControl::SendPreflight { .. }
                )
            })
    }
}
