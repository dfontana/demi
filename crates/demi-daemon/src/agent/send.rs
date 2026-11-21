use super::control::PendingControl;
use super::launch::LaunchPrompts;
use crate::admission::{LaunchIntent, Prompt};
use crate::daemon::RESUME_MESSAGE;
use crate::registry::AgentRecord;
use crate::util::Result;
use demi_adapters::command::HarnessCommand;
use demi_protocol::agent::{Lifecycle, RunStatus, StopReason};
use demi_protocol::control::{CommandAction, CommandSource};
use demi_protocol::daemon::{Disposition, SendMode};
use demi_protocol::meta::Origin;
use demi_shim::ShimRequest;
use tokio::sync::oneshot;

use super::{
    AGENT_NOT_RUNNING, AGENT_STOPPING, Actor, Clearing, DELIVERY_ACK_REFUSAL,
    SHIM_CONNECTION_FAILED, answer,
};
use demi_protocol::control::AgentCommand;

impl Actor {
    /// Cancel dialogs, clear the queue and abort; `reply` gets the cleared
    /// texts once the harness reports them (or none if it exits first).
    pub(super) async fn interrupt(
        &mut self,
        reply: Option<oneshot::Sender<Result<Vec<String>>>>,
    ) -> Result<()> {
        self.clear_queue(HarnessCommand::Interrupt, false, reply)
            .await
    }

    /// Write `command` and park `reply` until the harness reports the
    /// cleared texts; `requeue` marks them for the editor.
    pub(super) async fn clear_queue(
        &mut self,
        command: HarnessCommand,
        requeue: bool,
        reply: Option<oneshot::Sender<Result<Vec<String>>>>,
    ) -> Result<()> {
        match self.write_cmd(command).await {
            Ok(()) => {
                self.receipts
                    .clearing
                    .push_back(Clearing { reply, requeue });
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
            } else if self.ready_for_new_turn() {
                self.refresh_stale_workspace().await?;
            }
            let text = self.with_stale_note(text);
            let codec = self.codec.as_mut().ok_or(AGENT_NOT_RUNNING)?;
            let encoded = codec.encode(&HarnessCommand::Send {
                text,
                mode: SendMode::FollowUp,
                origin: Origin::Demi,
            })?;
            if encoded.lines.len() != 1 {
                return Err("delivery requires one correlated send".into());
            }
            let line = encoded.lines.into_iter().next().unwrap();
            let [id] =
                <[String; 1]>::try_from(encoded.response_ids).map_err(|_| DELIVERY_ACK_REFUSAL)?;
            Ok((id, line))
        }
        .await;
        match ready {
            Ok((id, line)) => {
                self.receipts.delivery.insert(id.clone(), reply);
                self.awaiting_input = true;
                if !self
                    .req(ShimRequest::Write { line: Some(line) }, Some(id.clone()))
                    .await
                {
                    self.receipts.delivery.remove(&id);
                }
            }
            Err(e) => {
                let _ = reply.send(Err(e));
            }
        }
    }

    pub(super) async fn write_cmd(&mut self, cmd: HarnessCommand) -> Result<()> {
        self.write_tagged(cmd, None).await
    }

    pub(super) async fn write_tagged(
        &mut self,
        cmd: HarnessCommand,
        tag: Option<String>,
    ) -> Result<()> {
        let (Some(codec), true) = (self.codec.as_mut(), self.conn.is_some()) else {
            return Err(AGENT_NOT_RUNNING.into());
        };
        let encoded = codec.encode(&cmd)?;
        if matches!(cmd, HarnessCommand::Send { .. }) {
            self.awaiting_input = true;
        }
        for line in encoded.lines {
            if !self
                .req(ShimRequest::Write { line: Some(line) }, tag.clone())
                .await
            {
                return Err(SHIM_CONNECTION_FAILED.into());
            }
        }
        Ok(())
    }

    fn validate_prompt(&self, text: &str) -> Result<()> {
        match &self.commands {
            Some(commands) => self.validate_prompt_with_commands(text, commands),
            None => self.d.cfg.harness.validate_prompt(text),
        }
    }

    pub(super) fn validate_prompt_with_commands(
        &self,
        text: &str,
        commands: &[AgentCommand],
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
                self.validate_prompt(&text)?;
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
                let intent = match task {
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
                if !self
                    .submit_launch(repo.as_deref(), intent, LaunchPrompts::RetainLast)
                    .await?
                {
                    return Ok(Disposition::Queued);
                }
                disposition = Disposition::Relaunched;
            } else {
                if self.ready_for_new_turn() {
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
            let _ = self
                .write_control(HarnessCommand::GetCommands, pending)
                .await;
        } else {
            if let Err(error) = self.validate_prompt(&text) {
                answer(reply, Err(error));
                return;
            }
            let text = self.with_stale_note(text);
            let pending = PendingControl::Prompt { reply, disposition };
            let _ = self
                .write_control(HarnessCommand::Send { text, mode, origin }, pending)
                .await;
        }
    }

    /// The resume message for an agent interrupted mid-turn (DESIGN §4).
    fn resume_text(&self, rec: &AgentRecord) -> Option<String> {
        let rate_limited = matches!(
            rec.lifecycle,
            Lifecycle::Stopped(StopReason::RateLimited { .. })
        );
        let (why, ready) = if let Lifecycle::Interrupted { reason } = &rec.lifecycle {
            let why = reason
                .as_deref()
                .and_then(|r| r.lines().next())
                .map_or("its process ended".into(), |r| {
                    format!("its process ended: {r}")
                });
            let mid_turn = rec
                .last_status_before_interrupt
                .is_some_and(|status| status.is_mid_turn());
            (why, mid_turn)
        } else {
            (
                "the previous turn stopped on a rate limit".into(),
                rate_limited,
            )
        };
        let when = self.last_at.unwrap_or(rec.created_at);
        ready.then(|| {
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

    /// A settled status with a driver and no open dialogs allows diffstat
    /// capture and park completion. Unlike new-turn readiness, pending
    /// prompts/input and driver busy state do not block these actions.
    pub(super) fn ready_for_post_record_actions(&self) -> bool {
        self.status.is_settled() && self.codec.as_ref().is_some_and(|c| !c.has_open_requests())
    }

    /// Whether push notifications must treat this agent as busy
    /// (`commands_waiting`: its command queue is not empty). Broader than
    /// both readiness notions: it also covers replay and a lost connection.
    /// Telemetry only; it never changes lifecycle, admission or the codec.
    pub(super) fn busy_for_notifications(&self, commands_waiting: bool) -> bool {
        !self.caught_up()
            || commands_waiting
            || self.stopping.is_some()
            || self.receipts.outstanding()
            || self.awaiting_input
            || self.attach.awaiting_hydrate
            || (self.codec.is_some() && self.conn.is_none())
            || self.codec.as_ref().is_some_and(|codec| codec.is_busy())
    }

    /// Result and request pushes wait while a live harness runs, or is about
    /// to start, a run, so a burst of them reaches it as one new turn rather
    /// than one queued follow-up each (Pi drains follow-ups one per model
    /// call). A turn that ended in error takes a push like an idle one. With
    /// no live harness (parked) nothing is held: the push relaunches it.
    pub(super) fn holds_deliveries(&self, caught_up: bool, commands_waiting: bool) -> bool {
        if self.conn.is_none() {
            return false;
        }
        !caught_up
            || commands_waiting
            || self.stopping.is_some()
            // Not a waiting_input status alone: an extension command's dialog
            // can close outside a run and leave it behind (open dialogs and
            // a running harness are checked below).
            || self.status.is_working()
            || self.status == RunStatus::Starting
            || self.awaiting_input
            || !self.receipts.delivery.is_empty()
            || self
                .codec
                .as_ref()
                .is_some_and(|c| c.has_open_requests() || c.is_busy())
            || self.receipts.controls.values().any(|p| {
                matches!(
                    p,
                    PendingControl::Prompt { .. } | PendingControl::SendPreflight { .. }
                )
            })
    }

    /// No turn is running or waiting to start: the next prompt starts one.
    /// Unlike post-record actions, this waits for pending prompts/input and
    /// a non-busy driver, but permits an absent driver.
    pub(super) fn ready_for_new_turn(&self) -> bool {
        self.status.is_settled()
            && !self.awaiting_input
            && self
                .codec
                .as_ref()
                .is_none_or(|c| !c.has_open_requests() && !c.is_busy())
            && !self.receipts.controls.values().any(|p| {
                matches!(
                    p,
                    PendingControl::Prompt { .. } | PendingControl::SendPreflight { .. }
                )
            })
    }
}
