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
use demi_protocol::meta::{Origin, ProjectResultProvenance};
use std::sync::atomic::Ordering;
use tokio::sync::oneshot;

use super::stdio::InputError;
use super::{
    AGENT_NOT_RUNNING, AGENT_STOPPING, Actor, Clearing, DELIVERY_ACK_REFUSAL, StagedInput,
    WriteTag, answer,
};
use demi_protocol::control::AgentCommand;

/// Input already accepted by admission may wait in the actor FIFO for pipe capacity.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InputPolicy {
    Direct,
    Staged,
}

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

    pub(super) async fn deliver(
        &mut self,
        text: String,
        provenance: Option<ProjectResultProvenance>,
        reply: oneshot::Sender<Result<()>>,
    ) {
        let ready = async {
            if self.stopping.is_some() {
                return Err(AGENT_STOPPING.into());
            }
            if self.conn.is_none() {
                let rec = self.record()?;
                if !matches!(rec.lifecycle, Lifecycle::Parked { .. }) {
                    return Err("parent is not running or parked".into());
                }
                // The delivery row remains pending while its parent's idle
                // relaunch queues; do not store/replay a second prompt intent.
                if !self
                    .relaunch(&rec, LaunchIntent::default(), LaunchPrompts::Delivery)
                    .await?
                {
                    return Err("parent relaunch queued for capacity".into());
                }
            } else if self.compacting() || self.draining_compaction_queue() {
                return Err("agent is compacting or draining queued owner input".into());
            } else if self.ready_for_new_turn() {
                self.prepare_workspace_for_turn().await?;
            }
            let codec = self.codec.as_mut().ok_or(AGENT_NOT_RUNNING)?;
            let command = match provenance {
                Some(provenance) => HarnessCommand::DeliverProjectResult { text, provenance },
                None => HarnessCommand::Send {
                    text,
                    mode: SendMode::FollowUp,
                    origin: Origin::Demi,
                },
            };
            let encoded = codec.encode(&command)?;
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
                if let Err(error) = self.queue_lines(
                    vec![line],
                    Some(WriteTag::Delivery(id.clone())),
                    Some(&id),
                    InputPolicy::Direct,
                    None,
                ) {
                    self.write_receipt(WriteTag::Delivery(id), Err(error));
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
        tag: Option<WriteTag>,
    ) -> Result<()> {
        let (Some(codec), true) = (self.codec.as_mut(), self.conn.is_some()) else {
            return Err(AGENT_NOT_RUNNING.into());
        };
        let encoded = codec.encode(&cmd)?;
        let prompt = if matches!(&cmd, HarnessCommand::Send { .. }) {
            encoded.response_ids.first().map(String::as_str)
        } else {
            None
        };
        let policy = if matches!(&cmd, HarnessCommand::Interrupt | HarnessCommand::Dequeue)
            && self.has_staged_input()
        {
            InputPolicy::Staged
        } else {
            InputPolicy::Direct
        };
        self.queue_lines(encoded.lines, tag, prompt, policy, None)
    }

    fn has_staged_input(&self) -> bool {
        !self.staged_input.is_empty() || self.staged_waiting.is_some()
    }

    pub(super) fn queue_lines(
        &mut self,
        lines: Vec<String>,
        mut tag: Option<WriteTag>,
        prompt: Option<&str>,
        policy: InputPolicy,
        barrier_after: Option<String>,
    ) -> Result<()> {
        self.d.require_open()?;
        let conn = self.conn.as_ref().ok_or(AGENT_NOT_RUNNING)?;
        let has_staged = self.has_staged_input();
        let front = has_staged
            && self.staged_waiting.is_some()
            && prompt.is_some()
            && matches!(tag.as_ref(), Some(WriteTag::Control(_)));
        let stage = policy != InputPolicy::Direct || (has_staged && prompt.is_some());
        if !stage {
            if has_staged {
                return Err(InputError::Full.message().into());
            }
            conn.check_input(&lines).map_err(|error| error.message())?;
        } else {
            for line in &lines {
                conn.validate_input(std::slice::from_ref(line))
                    .map_err(|error| error.message())?;
            }
            let request = match tag.as_ref() {
                Some(WriteTag::Answer(native)) => self
                    .receipts
                    .answers
                    .get(native)
                    .map(|r| r.request_id.clone()),
                _ => None,
            };
            let count = lines.len();
            let mut staged: Vec<_> = lines
                .into_iter()
                .enumerate()
                .map(|(i, line)| StagedInput {
                    line,
                    tag: if i + 1 == count { tag.take() } else { None },
                    prompt: if i == 0 {
                        prompt.map(str::to_owned)
                    } else {
                        None
                    },
                    request: request.clone(),
                    barrier_after: if i + 1 == count {
                        barrier_after.clone()
                    } else {
                        None
                    },
                })
                .collect();
            if front {
                while let Some(input) = staged.pop() {
                    self.staged_input.push_front(input);
                }
                self.staged_waiting = None;
            } else {
                self.staged_input.extend(staged);
            }
            self.conn.as_mut().unwrap().set_external_staged(
                !self.staged_input.is_empty() || self.staged_waiting.is_some(),
            );
            return Ok(());
        }
        if let Some(id) = prompt {
            if self.pending_prompts.is_empty() {
                // An interrupted pending prompt may have reached the harness
                // even before its first status event comes back.
                self.d
                    .reg
                    .set_last_status_before_interrupt(&self.id, Some(RunStatus::Thinking))?;
            }
            self.pending_prompts.insert(id.to_owned());
            self.awaiting_input = true;
        }
        let request = match tag.as_ref() {
            Some(WriteTag::Answer(native)) => self
                .receipts
                .answers
                .get(native)
                .map(|r| r.request_id.clone()),
            _ => None,
        };
        let count = lines.len();
        for (i, line) in lines.into_iter().enumerate() {
            let record = match self
                .conn
                .as_mut()
                .unwrap()
                .journal
                .append(super::Dir::In, line.into_bytes())
            {
                Ok(record) => record,
                Err(error) => {
                    let error = format!("append launch journal: {error}");
                    self.fail_transport(error.clone());
                    return Err(error);
                }
            };
            self.reduce_input(&record, request.as_ref());
            let line_tag = if i + 1 == count { tag.take() } else { None };
            self.conn.as_mut().unwrap().push(record.body, line_tag);
        }
        Ok(())
    }

    pub(super) fn release_staged_barrier_if_done(&mut self) {
        if let Some(id) = self.staged_waiting.as_ref()
            && !self.receipts.controls.contains_key(id)
        {
            self.staged_waiting = None;
            if let Some(conn) = self.conn.as_mut() {
                conn.set_external_staged(!self.staged_input.is_empty());
            }
        }
    }

    /// Pump the accepted actor FIFO into the bounded pipe. It runs on the
    /// ordinary actor turn, never by recursively consuming pipe events.
    pub(super) fn pump_staged_input(&mut self) {
        if self.staged_waiting.is_some() {
            return;
        }
        while let Some(input) = self.staged_input.front() {
            let check = self
                .conn
                .as_ref()
                .ok_or(InputError::Closed)
                .and_then(|conn| conn.check_staged_input(&input.line));
            match check {
                Ok(()) => {}
                Err(InputError::Full) => break,
                Err(error) => {
                    self.discard_staged_input(error.message());
                    break;
                }
            }
            let input = self.staged_input.pop_front().unwrap();
            if let Some(id) = input.prompt.as_deref() {
                if self.pending_prompts.is_empty()
                    && let Err(error) = self
                        .d
                        .reg
                        .set_last_status_before_interrupt(&self.id, Some(RunStatus::Thinking))
                {
                    if let Some(tag) = input.tag {
                        self.write_receipt(tag, Err(error.to_string()));
                    }
                    self.discard_staged_input("could not persist pending prompt");
                    break;
                }
                self.pending_prompts.insert(id.to_owned());
                self.awaiting_input = true;
            }
            let record = match self
                .conn
                .as_mut()
                .unwrap()
                .journal
                .append(super::Dir::In, input.line.into_bytes())
            {
                Ok(record) => record,
                Err(error) => {
                    let error = format!("append launch journal: {error}");
                    if let Some(tag) = input.tag {
                        self.write_receipt(tag, Err(error.clone()));
                    }
                    self.discard_staged_input(&error);
                    self.fail_transport(error);
                    break;
                }
            };
            self.reduce_input(&record, input.request.as_ref());
            self.conn.as_mut().unwrap().push(record.body, input.tag);
            if let Some(id) = input.barrier_after {
                self.staged_waiting = Some(id);
                break;
            }
        }
        if let Some(conn) = self.conn.as_mut() {
            conn.set_external_staged(
                !self.staged_input.is_empty() || self.staged_waiting.is_some(),
            );
        }
    }

    fn discard_staged_input(&mut self, reason: &str) {
        self.staged_waiting = None;
        let tags: Vec<_> = self
            .staged_input
            .drain(..)
            .filter_map(|input| input.tag)
            .collect();
        for tag in tags {
            self.write_receipt(tag, Err(reason.into()));
        }
        if let Some(conn) = self.conn.as_mut() {
            conn.set_external_staged(false);
        }
    }

    pub(super) fn prompt_received(&mut self, id: &str) {
        if self.pending_prompts.remove(id) && self.pending_prompts.is_empty() {
            self.awaiting_input = false;
            if let Err(error) = self.d.reg.set_last_status_before_interrupt(&self.id, None) {
                eprintln!("demid: {}: pending prompt: {error}", self.id);
            }
        }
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
        self.d.panels.check_prompt(&self.id, text)?;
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
                    "Pi command `/{name}` needs Pi's TUI; attach with `space o a`"
                ))
            } else {
                Ok(())
            };
        }
        self.d.cfg.harness.validate_prompt(text)
    }

    /// Keep confirmed owner input in the durable held list. Only this
    /// writer's suffix may run automatically; existing held input remains
    /// bound to a later explicit send/resume.
    fn queue_for_compaction(&mut self, prompt: Prompt) -> Result<()> {
        if prompt.origin != Origin::Human || prompt.text.trim_start().starts_with('/') {
            return Err("agent is compacting or draining queued input; only ordinary owner messages can queue".into());
        }
        if !self.receipts.clearing.is_empty() {
            return Err(
                "the agent is clearing its queue; wait for the reply before sending".into(),
            );
        }
        self.d.require_open()?;
        self.validate_prompt(&prompt.text)?;
        // Validate the same transport limits as a direct prompt before
        // acknowledging durable acceptance. This encoding is not written.
        let encoded =
            self.codec
                .as_mut()
                .ok_or(AGENT_NOT_RUNNING)?
                .encode(&HarnessCommand::Send {
                    text: prompt.text.clone(),
                    mode: prompt.mode,
                    origin: prompt.origin,
                })?;
        self.conn
            .as_ref()
            .ok_or(AGENT_NOT_RUNNING)?
            .validate_input(&encoded.lines)
            .map_err(|error| error.message())?;
        let mut held = self.d.reg.held_prompts(&self.id)?;
        held.push(prompt);
        self.d.reg.set_held_prompts(&self.id, &held)?;
        self.compaction_queued += 1;
        self.update_compaction_queue_preview(&held);
        self.d.publish_row(&self.id);
        Ok(())
    }

    fn update_compaction_queue_preview(&self, held: &[Prompt]) {
        let active = held
            .len()
            .checked_sub(self.compaction_queued)
            .map_or(&[][..], |start| &held[start..]);
        self.d.reg.set_live_compaction_queue(&self.id, active);
    }

    pub(super) async fn dequeue(&mut self, reply: oneshot::Sender<Result<Vec<String>>>) {
        if self.compaction_queued != 0 {
            // Don't clear Pi's queue here: returning its foreign messages
            // would require submitting prompts while Pi may still be compacting.
            let _ = reply.send(self.take_compaction_queue());
        } else if self.compacting() {
            let _ = reply.send(Err(
                "Pi is still compacting; wait before editing its native queue".into(),
            ));
        } else {
            let _ = self
                .clear_queue(HarnessCommand::Dequeue, true, Some(reply))
                .await;
        }
    }

    pub(super) fn hold_compaction_queue(&mut self, reason: &str) {
        if std::mem::take(&mut self.compaction_queued) != 0 {
            self.update_compaction_queue_preview(&[]);
            self.d.publish_row(&self.id);
            eprintln!(
                "demid: {}: holding unsent compaction queue: {reason}",
                self.id
            );
        }
    }

    pub(super) fn hold_refused_compaction_prompt(&mut self, prompt: Prompt, reason: &str) {
        let result = (|| -> Result<()> {
            let mut held = self.d.reg.held_prompts(&self.id)?;
            let start = held
                .len()
                .checked_sub(self.compaction_queued)
                .ok_or("compaction queue changed")?;
            held.insert(start, prompt);
            self.d.reg.set_held_prompts(&self.id, &held)?;
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!(
                "demid: {}: could not restore refused compaction input: {error}",
                self.id
            );
        }
        if self.compaction_queued == 0 {
            self.d.publish_row(&self.id);
        } else {
            self.hold_compaction_queue(reason);
        }
    }

    pub(super) fn take_compaction_queue(&mut self) -> Result<Vec<String>> {
        if self.compaction_queued == 0 {
            return Ok(Vec::new());
        }
        let mut held = self.d.reg.held_prompts(&self.id)?;
        let start = held
            .len()
            .checked_sub(self.compaction_queued)
            .ok_or("compaction queue changed")?;
        let texts = held.drain(start..).map(|p| p.text).collect();
        self.d.reg.set_held_prompts(&self.id, &held)?;
        self.compaction_queued = 0;
        self.update_compaction_queue_preview(&held);
        self.d.publish_row(&self.id);
        Ok(texts)
    }

    pub(super) async fn pump_compaction_queue(&mut self) {
        if self.compaction_queued == 0
            || !self.rpc_live.load(Ordering::Relaxed)
            || self.stopping.is_some()
            || self.attach.awaiting_hydrate
            || self
                .attach
                .lease
                .as_ref()
                .is_some_and(|lease| lease.active())
            || !self.receipts.clearing.is_empty()
            || !matches!(self.status, RunStatus::Idle | RunStatus::Error)
            || !self.new_turn_barriers_clear()
            || crate::panel::fenced(&self.d, &self.id).unwrap_or(true)
        {
            return;
        }
        if let Err(error) = self.dispatch_compaction_prompt().await {
            self.hold_compaction_queue(&error);
            eprintln!("demid: {}: compaction queue dispatch: {error}", self.id);
        }
    }

    async fn dispatch_compaction_prompt(&mut self) -> Result<()> {
        self.d.require_open()?;
        self.prepare_workspace_for_turn().await?;
        let mut held = self.d.reg.held_prompts(&self.id)?;
        let start = held
            .len()
            .checked_sub(self.compaction_queued)
            .ok_or("compaction queue changed")?;
        let prompt = held.remove(start);
        self.validate_prompt(&prompt.text)?;
        let command = HarnessCommand::Send {
            text: prompt.text.clone(),
            mode: prompt.mode,
            origin: prompt.origin,
        };
        // Persist the dequeue before the first possible pipe write. If the
        // write/receipt is ambiguous, never reinsert or retry this head.
        self.d.reg.set_held_prompts(&self.id, &held)?;
        self.compaction_queued -= 1;
        self.update_compaction_queue_preview(&held);
        let result = self.write_control_in(
            command,
            PendingControl::CompactionPrompt(prompt.clone()),
            InputPolicy::Direct,
        );
        if result.is_err() {
            // A prompt is one line: synchronous validation/journaling
            // errors happen before it can enter the pipe's write queue.
            held.insert(start, prompt);
            self.d.reg.set_held_prompts(&self.id, &held)?;
        }
        self.d.publish_row(&self.id);
        result
    }

    /// A send to a stopped agent relaunches it; one interrupted mid-turn
    /// gets the resume message ahead of the text, as `resume` would send.
    pub(super) async fn send(
        &mut self,
        mut prompt: Prompt,
        reply: oneshot::Sender<Result<Disposition>>,
    ) {
        let mut held = Vec::new();
        let result = async {
            self.d.panels.check_prompt(&self.id, &prompt.text)?;
            if self.stopping.is_some() {
                return Err(AGENT_STOPPING.into());
            }
            let mut disposition = Disposition::Sent;
            if self.conn.is_some() && (self.compacting() || self.draining_compaction_queue()) {
                self.queue_for_compaction(prompt.clone())?;
                return Ok(Disposition::Queued);
            }
            if self.conn.is_none() {
                self.validate_prompt(&prompt.text)?;
                let rec = self.record()?;
                match rec.lifecycle {
                    Lifecycle::Attached => return Err("the agent is attached".into()),
                    Lifecycle::Queued => {
                        // Held in the durable intent and delivered after
                        // admission; the sender is told it queued.
                        if self.d.add_queued_prompt(&self.id, prompt.clone())? {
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
                if let Some(resume) = &resume {
                    prompt.text = format!("{resume}\n\n{}", prompt.text);
                }
                let intent = match task {
                    Some(task) => LaunchIntent {
                        prompt: Some(Prompt {
                            text: task,
                            mode: SendMode::Auto,
                            origin: Origin::Demi,
                        }),
                        followups: vec![prompt.clone()],
                    },
                    None => LaunchIntent {
                        prompt: Some(prompt.clone()),
                        followups: Vec::new(),
                    },
                };
                if !self
                    .relaunch(
                        &rec,
                        intent,
                        LaunchPrompts::RetainLast {
                            resume_notice: resume,
                        },
                    )
                    .await?
                {
                    return Ok(Disposition::Queued);
                }
                disposition = Disposition::Relaunched;
            } else {
                if self.ready_for_new_turn() {
                    // Snapshot only between turns, never during an active turn.
                    self.prepare_workspace_for_turn().await?;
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
                let policy = if disposition == Disposition::Relaunched || !held.is_empty() {
                    InputPolicy::Staged
                } else {
                    InputPolicy::Direct
                };
                for p in held {
                    self.send_running(p, Disposition::Sent, None, InputPolicy::Staged);
                }
                self.send_running(prompt, disposition, Some(reply), policy);
            }
        }
    }

    pub(super) fn send_running(
        &mut self,
        prompt: Prompt,
        disposition: Disposition,
        reply: Option<oneshot::Sender<Result<Disposition>>>,
        policy: InputPolicy,
    ) {
        if let Err(e) = self.d.panels.check_prompt(&self.id, &prompt.text) {
            answer(reply, Err(e));
            return;
        }
        if policy == InputPolicy::Direct && self.has_staged_input() {
            answer(reply, Err(InputError::Full.message().into()));
            return;
        }
        if prompt.text.trim_start().starts_with('/') && self.commands.is_none() {
            let pending = PendingControl::SendPreflight {
                prompt,
                disposition,
                reply,
            };
            if let Err(error) = self.write_control_in(HarnessCommand::GetCommands, pending, policy)
            {
                eprintln!("demid: {}: send preflight: {error}", self.id);
            }
        } else {
            if let Err(error) = self.validate_prompt(&prompt.text) {
                answer(reply, Err(error));
                return;
            }
            let pending = PendingControl::Prompt { reply, disposition };
            let Prompt { text, mode, origin } = prompt;
            if let Err(error) =
                self.write_control_in(HarnessCommand::Send { text, mode, origin }, pending, policy)
            {
                eprintln!("demid: {}: send: {error}", self.id);
            }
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
    pub(super) async fn resume(&mut self, repair: bool) -> Result<()> {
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
        if repair && matches!(rec.lifecycle, Lifecycle::Interrupted { .. }) {
            crate::recovery::targeted(&self.d, &rec, self.launch)?;
        }
        if crate::panel::fenced(&self.d, &self.id)? {
            return Err("panel job lacks settlement or exact writer proof".into());
        }
        let resume = self.resume_text(&rec).or_else(|| {
            // A cancelled, never-launched dispatch still has its original task.
            (self.launch == 0).then(|| rec.spec.task.clone()).flatten()
        });
        let intent = LaunchIntent {
            prompt: resume.map(|text| Prompt {
                text,
                mode: SendMode::Auto,
                origin: Origin::Demi,
            }),
            ..Default::default()
        };
        self.relaunch(&rec, intent, LaunchPrompts::All).await?;
        Ok(())
    }

    /// A settled status with a driver and no open dialogs allows diffstat
    /// capture and park completion. Unlike new-turn readiness, pending
    /// prompts/input and driver busy state do not block these actions.
    pub(super) fn ready_for_post_record_actions(&self) -> bool {
        self.status.is_settled()
            && !self.conn.as_ref().is_some_and(|conn| conn.input_pending())
            && self.codec.as_ref().is_some_and(|c| !c.has_open_requests())
    }

    /// Whether push notifications must treat this agent as busy
    /// (`commands_waiting`: its command queue is not empty). Broader than
    /// both readiness notions: it also covers pending writes.
    /// Telemetry only; it never changes lifecycle, admission or the codec.
    pub(super) fn busy_for_notifications(&self, commands_waiting: bool) -> bool {
        commands_waiting
            || self.compaction_queued != 0
            || self.compacting()
            || self.conn.as_ref().is_some_and(|c| c.input_pending())
            || self.stopping.is_some()
            || self.receipts.outstanding()
            || self.awaiting_input
            || self.attach.awaiting_hydrate
            || self.codec.as_ref().is_some_and(|codec| codec.is_busy())
    }

    /// Result and request pushes wait while a live harness runs, or is about
    /// to start, a run, so a burst of them reaches it as one new turn rather
    /// than one queued follow-up each (Pi drains follow-ups one per model
    /// call). A turn that ended in error takes a push like an idle one. With
    /// no live harness (parked) nothing is held: the push relaunches it.
    pub(super) fn holds_deliveries(&self, commands_waiting: bool) -> bool {
        if self.conn.is_none() {
            return false;
        }
        commands_waiting
            || self.compaction_queued != 0
            || self.compacting()
            || self.conn.as_ref().is_some_and(|c| c.input_pending())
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
                    PendingControl::Prompt { .. } | PendingControl::SendPreflight { .. } | PendingControl::CompactionPrompt(_)
                )
            })
    }

    fn draining_compaction_queue(&self) -> bool {
        self.compaction_queued != 0
            || self
                .receipts
                .controls
                .values()
                .any(|p| matches!(p, PendingControl::CompactionPrompt(_)))
    }

    /// No turn is running or waiting to start: the next prompt starts one.
    /// Unlike post-record actions, this waits for pending prompts/input and
    /// a non-busy driver, but permits an absent driver.
    pub(super) fn ready_for_new_turn(&self) -> bool {
        self.status.is_settled() && self.new_turn_barriers_clear()
    }

    fn new_turn_barriers_clear(&self) -> bool {
        !self.compacting()
            && !self.conn.as_ref().is_some_and(|conn| conn.input_pending())
            && !self.awaiting_input
            && self
                .codec
                .as_ref()
                .is_none_or(|c| !c.has_open_requests() && !c.is_busy())
            && !self.receipts.controls.values().any(|p| {
                matches!(
                    p,
                    PendingControl::Prompt { .. }
                        | PendingControl::SendPreflight { .. }
                        | PendingControl::CompactionPrompt(_)
                )
            })
    }
}
