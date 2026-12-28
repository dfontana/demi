use super::control::PendingControl;
use super::launch::LaunchPrompts;
use crate::admission::{LaunchIntent, Prompt};
use crate::daemon::RESUME_MESSAGE;
use crate::recovery::ResumeError;
use crate::registry::AgentRecord;
use crate::util::Result;
use demi_adapters::command::HarnessCommand;
use demi_protocol::agent::{Lifecycle, RunStatus, StopReason};
use demi_protocol::control::{CommandAction, CommandSource};
use demi_protocol::daemon::{Disposition, InterruptResult, ResumeResult, SendMode, WriterReview};
use demi_protocol::meta::Origin;
use std::sync::atomic::Ordering;
use tokio::sync::oneshot;

use super::stdio::{InputError, InputLine, Stdio};
use super::{
    AGENT_NOT_RUNNING, AGENT_STOPPING, Actor, AdmissionRejection, Clearing, DELIVERY_ACK_REFUSAL,
    DeliverySource, WriteTag, answer,
};
use demi_protocol::control::AgentCommand;

/// Input already accepted by admission may wait in the actor FIFO for pipe capacity.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InputPolicy {
    Direct,
    Staged,
}

#[derive(Debug)]
pub enum SendProbe {
    Ready,
    Blocked,
    Unavailable,
}

impl Actor {
    /// Passive sample of the same gate used by Send; no native RPC or input.
    pub(super) fn send_probe(&self, launch: u32) -> SendProbe {
        let runtime = self.runtime();
        if launch != self.launch
            || self.d.closing()
            || !self.rpc_live.load(Ordering::Relaxed)
            || runtime.writer_in_transition()
            || !runtime.driver_present
            || !self.conn.as_ref().is_some_and(Stdio::accepts_input)
        {
            return SendProbe::Unavailable;
        }
        if runtime.compaction_blocks_live_send() {
            return SendProbe::Blocked;
        }
        if !matches!(
            runtime.status,
            RunStatus::Idle | RunStatus::Thinking | RunStatus::Tool
        ) || runtime.native_dialog
            || !self.receipts.clearing.is_empty()
            || self.has_staged_input()
        {
            return SendProbe::Unavailable;
        }
        SendProbe::Ready
    }

    /// Cancel dialogs, clear the queue and abort. The reply is Pi's cleared
    /// texts, not the abort's outcome. Tree requires an actual queue receipt.
    pub(super) async fn interrupt(
        &mut self,
        reply: Option<oneshot::Sender<Result<InterruptResult>>>,
        guarded_interrupt: bool,
    ) -> Result<()> {
        self.clear_queue(HarnessCommand::Interrupt, false, reply, guarded_interrupt)
    }

    /// Queue the command and park its caller until the matching clear receipt.
    /// Interrupt can include dialog cancellations and an abort, but only the
    /// clear's reply supplies queue contents.
    fn clear_queue(
        &mut self,
        command: HarnessCommand,
        requeue: bool,
        reply: Option<oneshot::Sender<Result<InterruptResult>>>,
        guarded_interrupt: bool,
    ) -> Result<()> {
        let admitted = (|| {
            let (Some(codec), true) = (self.codec.as_mut(), self.conn.is_some()) else {
                return Err(AGENT_NOT_RUNNING.into());
            };
            let encoded = codec.encode(&command)?;
            let id = encoded
                .response_ids
                .into_iter()
                .next()
                .ok_or("queue clear requires a correlated receipt")?;
            let policy = if self.has_staged_input() {
                InputPolicy::Staged
            } else {
                InputPolicy::Direct
            };
            self.queue_lines(encoded.lines, None, None, policy, None)?;
            Ok::<_, String>(id)
        })();
        match admitted {
            Ok(id) => {
                if !requeue {
                    self.end_review();
                    self.receipts.reviews.clear();
                }
                self.receipts.clearing.insert(
                    id,
                    Clearing {
                        reply,
                        requeue,
                        guarded_interrupt,
                    },
                );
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
        source: Option<DeliverySource>,
        receipt: super::DeliveryReceipt,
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
                    .relaunch(&rec, LaunchIntent::default(), LaunchPrompts::PreserveHeld)
                    .await?
                {
                    return Err("parent relaunch queued for capacity".into());
                }
            } else {
                let runtime = self.runtime();
                if runtime.compaction_blocks_live_send() {
                    return Err("agent is compacting or draining queued owner input".into());
                }
                if runtime.ready_for_new_turn() {
                    self.prepare_workspace_for_turn().await?;
                }
            }
            let codec = self.codec.as_mut().ok_or(AGENT_NOT_RUNNING)?;
            let command = match source {
                Some(DeliverySource::ProjectResult(provenance)) => {
                    HarnessCommand::DeliverProjectResult { text, provenance }
                }
                Some(DeliverySource::Coordination(notice)) => {
                    HarnessCommand::DeliverCoordinationNotice { text, notice }
                }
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
                self.receipts.delivery.insert(id.clone(), receipt);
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
                let _ = receipt.reply.send(Err(e));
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
        self.queue_lines(encoded.lines, tag, prompt, InputPolicy::Direct, None)
    }

    fn has_staged_input(&self) -> bool {
        self.conn.as_ref().is_some_and(Stdio::has_staged_input)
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
        let has_staged = conn.has_staged_input();
        let stage = policy == InputPolicy::Staged || (has_staged && prompt.is_some());
        // A slash preflight removes its own receipt before staging the
        // validated prompt. A new Send cannot claim a still-pending barrier.
        let completes_preflight = prompt.is_some()
            && matches!(tag.as_ref(), Some(WriteTag::Control(_)))
            && conn
                .staged_barrier()
                .is_some_and(|id| !self.receipts.controls.contains_key(id));
        if stage {
            // Accepted input can exceed the combined pipe budget, but every
            // line must fit before the batch becomes part of the actor FIFO.
            for line in &lines {
                conn.validate_input(std::slice::from_ref(line))
                    .map_err(|error| error.message())?;
            }
        } else {
            if has_staged {
                return Err(InputError::Full.message().into());
            }
            // A direct command reserves capacity for the whole batch before
            // tracking the prompt or adding even one line to the journal.
            conn.check_input(&lines).map_err(|error| error.message())?;
            if lines.is_empty() {
                return self.track_pending_prompt(prompt.map(str::to_owned));
            }
        }
        let request = match tag.as_ref() {
            Some(WriteTag::Answer(native)) => self
                .receipts
                .answers
                .get(native)
                .map(|r| r.request_id.clone()),
            _ => None,
        };
        // The possible-consumption marker precedes the first frame, and the
        // write receipt belongs to the last frame of the command.
        let count = lines.len();
        let mut prompt_id = prompt.map(str::to_owned);
        let mut barrier_after = barrier_after.filter(|_| stage);
        let mut inputs = lines.into_iter().enumerate().map(|(i, line)| InputLine {
            line,
            tag: if i + 1 == count { tag.take() } else { None },
            prompt: if i == 0 { prompt_id.take() } else { None },
            request: request.clone(),
            barrier_after: if i + 1 == count {
                barrier_after.take()
            } else {
                None
            },
        });
        if !stage {
            return inputs.try_for_each(|input| self.transfer_input(input, InputPolicy::Direct));
        }
        self.conn
            .as_mut()
            .unwrap()
            .stage_input(inputs, completes_preflight);
        Ok(())
    }

    fn track_pending_prompt(&mut self, prompt: Option<String>) -> Result<()> {
        if let Some(id) = prompt {
            if self.pending_prompts.is_empty() {
                // An interrupted pending prompt may have reached the harness
                // even before its first status event comes back.
                self.d
                    .reg
                    .set_last_status_before_interrupt(&self.id, Some(RunStatus::Thinking))?;
            }
            self.pending_prompts.insert(id);
            self.awaiting_input = true;
        }
        Ok(())
    }

    /// The actor has checked pipe capacity and will not poll it again until
    /// the line's intent is journaled, reduced, and queued with its tag.
    fn transfer_input(&mut self, input: InputLine, policy: InputPolicy) -> Result<()> {
        let InputLine {
            line,
            tag,
            prompt,
            request,
            barrier_after,
        } = input;
        let (error, fatal) = match self.track_pending_prompt(prompt) {
            Ok(()) => match self
                .conn
                .as_mut()
                .unwrap()
                .journal
                .append(super::Dir::In, line.into_bytes())
            {
                Ok(record) => {
                    if let Some(WriteTag::Control(id)) = &tag
                        && let Some(PendingControl::ProjectOpening { index, .. }) =
                            self.receipts.controls.get(id)
                    {
                        self.opening_input[*index] = None;
                        if self.opening_input.iter().all(Option::is_none) {
                            self.opening_input.clear();
                        }
                    }
                    self.reduce_input(&record, request.as_ref());
                    self.conn
                        .as_mut()
                        .unwrap()
                        .push(record.body, tag, barrier_after);
                    return Ok(());
                }
                Err(error) => (format!("append launch journal: {error}"), true),
            },
            Err(error) => (error, false),
        };
        // Direct callers still own failure of their receipt. Accepted staged
        // work has no caller on the stack to fail its tagged line or tail.
        if policy == InputPolicy::Staged {
            if let Some(tag) = tag {
                self.write_receipt(tag, Err(error.clone()));
            }
            let staged = self.conn.as_mut().unwrap().discard_staged_input();
            self.fail_write_receipts(
                staged,
                if fatal {
                    &error
                } else {
                    "could not persist pending prompt"
                },
            );
        }
        if fatal || !self.opening_input.is_empty() {
            self.fail_transport(error.clone());
        }
        Err(error)
    }

    pub(super) fn release_staged_barrier_if_done(&mut self) {
        if let Some(conn) = self.conn.as_mut() {
            conn.release_staged_barrier_if_done(|id| self.receipts.controls.contains_key(id));
        }
    }

    /// Pump the accepted actor FIFO into the bounded pipe. It runs on the
    /// ordinary actor turn, never by recursively consuming pipe events.
    pub(super) fn pump_staged_input(&mut self) {
        while let Some(input) = self.conn.as_mut().and_then(Stdio::pop_staged_input) {
            if self.transfer_input(input, InputPolicy::Staged).is_err() {
                break;
            }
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

    pub(super) fn validate_prompt(&self, text: &str) -> Result<()> {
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
                    "Pi command `/{name}` needs Pi's TUI; attach with `space a a`"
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

    pub(super) async fn dequeue(&mut self, reply: oneshot::Sender<Result<InterruptResult>>) {
        if self.compaction_queued != 0 {
            // Don't clear Pi's queue here: returning its foreign messages
            // would require submitting prompts while Pi may still be compacting.
            let _ = reply.send(self.take_compaction_queue().map(|cleared| InterruptResult {
                cleared,
                ..InterruptResult::default()
            }));
        } else if self.runtime().compacting {
            let _ = reply.send(Err(
                "Pi is still compacting; wait before editing its native queue".into(),
            ));
        } else {
            let _ = self.clear_queue(HarnessCommand::Dequeue, true, Some(reply), false);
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

    pub(super) fn cleared_queue_receipt(
        &mut self,
        mut texts: Vec<String>,
        native_queue_warning: Option<String>,
        guarded_interrupt: bool,
    ) -> Result<InterruptResult> {
        let held_queue_warning = match self.take_compaction_queue() {
            Ok(tail) => {
                texts.extend(tail);
                None
            }
            Err(error) if guarded_interrupt => {
                // The native queue is already cleared; return its text even
                // if the durable tail must remain held for an explicit send.
                self.hold_compaction_queue(&error);
                Some(error)
            }
            Err(error) => return Err(error),
        };
        Ok(InterruptResult {
            cleared: texts,
            native_queue_warning,
            held_queue_warning,
        })
    }

    pub(super) async fn pump_compaction_queue(&mut self) {
        if self.compaction_queued == 0
            || !self.rpc_live.load(Ordering::Relaxed)
            || !self.runtime().compaction_drain_barriers_clear()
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
        if prompt.files.is_some() {
            return Err("Project files cannot be sent as compaction input".into());
        }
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

    /// Follow-up like Send, but never start from a dormant queue, drain
    /// held work, or persist revision authority. Only the exact correlated
    /// input of this writer can open a round. The text is always wrapped
    /// by Demi, so no slash command preflight is appropriate here.
    pub(super) async fn request_revision(
        &mut self,
        text: String,
        target: demi_protocol::artifact::ArtifactPublication,
        reply: oneshot::Sender<Result<Disposition>>,
        rejected: Option<oneshot::Sender<AdmissionRejection>>,
    ) {
        let ready = async {
            self.d.panels.check_prompt(&self.id, &text)?;
            self.validate_prompt(&text)?;
            if self.stopping.is_some() || self.receipts.reviews.len() >= 128 {
                return Err("review recipient unavailable".to_owned());
            }
            if self.conn.is_none() {
                let rec = self.record()?;
                if !matches!(rec.lifecycle, Lifecycle::Parked { .. }) {
                    return Err(AGENT_NOT_RUNNING.into());
                }
                let repo = self.d.writer_repo(&rec).await?;
                if !self.d.reserve_review(&self.id, repo.as_deref())? {
                    return Err("no writer slot available for revision".into());
                }
                if let Err(error) = self
                    .execute_launch(LaunchIntent::default(), LaunchPrompts::PreserveHeld)
                    .await
                {
                    self.fail(error.clone());
                    return Err(error);
                }
                Ok((Disposition::Relaunched, InputPolicy::Staged))
            } else {
                if !matches!(self.send_probe(self.launch), SendProbe::Ready) {
                    return Err("review recipient not ready".into());
                }
                if self.runtime().ready_for_new_turn() {
                    self.prepare_workspace_for_turn().await?;
                }
                Ok((Disposition::Sent, InputPolicy::Direct))
            }
        }
        .await;
        let (disposition, policy) = match ready {
            Ok(ready) => ready,
            Err(error) => {
                if let Some(rejected) = rejected {
                    let _ =
                        rejected.send(AdmissionRejection::Refused("revision request was not sent"));
                }
                let _ = reply.send(Err(error));
                return;
            }
        };
        drop(rejected);
        let command = HarnessCommand::Send {
            text,
            mode: SendMode::FollowUp,
            origin: Origin::Human,
        };
        let pending = PendingControl::Prompt {
            reply: Some(reply),
            disposition,
        };
        if let Ok(id) = self.write_correlated(command, pending, policy) {
            self.receipts.reviews.insert(id, target);
        }
    }

    /// A send to a stopped agent relaunches it; one interrupted mid-turn
    /// gets the resume message ahead of the text, as `resume` would send.
    pub(super) async fn send(
        &mut self,
        mut prompt: Prompt,
        reply: oneshot::Sender<Result<Disposition>>,
        mut rejected: Option<oneshot::Sender<AdmissionRejection>>,
    ) {
        let mut held = Vec::new();
        let result = async {
            self.d.panels.check_prompt(&self.id, &prompt.text)?;
            if self.stopping.is_some() {
                return Err(AGENT_STOPPING.into());
            }
            let mut disposition = Disposition::Sent;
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
                            files: None,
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
                // A failed writer can still own its connection while stdout
                // drains. Never take durable held input after stdin closes.
                if !self.conn.as_ref().is_some_and(Stdio::accepts_input) {
                    return Err("writer input is closed; wait for it to stop before sending".into());
                }
                let runtime = self.runtime();
                if runtime.compaction_blocks_live_send() {
                    // Only this gate proves a coordination message was not
                    // submitted. Native errors and later receipts cannot.
                    if matches!(prompt.origin, Origin::Agent | Origin::Director)
                        && let Some(rejected) = rejected.take()
                    {
                        let _ = rejected.send(AdmissionRejection::SendBlockedByCompaction);
                        return Err("agent send blocked by compaction".into());
                    }
                    self.queue_for_compaction(prompt.clone())?;
                    return Ok(Disposition::Queued);
                }
                if runtime.ready_for_new_turn() {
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
        self.send_running_input(prompt, disposition, reply, policy, None);
    }

    pub(super) fn send_running_input(
        &mut self,
        prompt: Prompt,
        disposition: Disposition,
        reply: Option<oneshot::Sender<Result<Disposition>>>,
        policy: InputPolicy,
        opening_index: Option<usize>,
    ) {
        if let Err(e) = self.d.panels.check_prompt(&self.id, &prompt.text) {
            self.opening_admission_failed(opening_index, &e);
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
                opening_index,
            };
            if let Err(error) = self.write_control_in(HarnessCommand::GetCommands, pending, policy)
            {
                self.opening_admission_failed(opening_index, &error);
                eprintln!("demid: {}: send preflight: {error}", self.id);
            }
        } else {
            if let Err(error) = self.validate_prompt(&prompt.text) {
                self.opening_admission_failed(opening_index, &error);
                answer(reply, Err(error));
                return;
            }
            self.submit_running_prompt(prompt, disposition, reply, policy, opening_index);
        }
    }

    /// Creation already rejected shell and builtin command tokens. Do not
    /// publish Idle or round-trip the catalogue for a leading path. Pi may
    /// still recognize a command from a trusted user extension.
    pub(super) fn send_project_opening(&mut self, prompt: Prompt) {
        self.submit_running_prompt(
            prompt,
            Disposition::Sent,
            None,
            InputPolicy::Staged,
            Some(0),
        );
    }

    pub(super) fn opening_admission_failed(&mut self, opening_index: Option<usize>, error: &str) {
        if opening_index.is_some() && !self.d.closing() {
            // This launch has accepted input which could not be staged in
            // order. Abort once and keep only its definitively unwritten tail.
            self.fail_transport(error.into());
        }
    }

    pub(super) fn hold_opening_input(&mut self) {
        let prompts: Vec<_> = std::mem::take(&mut self.opening_input)
            .into_iter()
            .flatten()
            .collect();
        if !prompts.is_empty() {
            match self.d.reg.hold_unwritten_opening_input(&self.id, prompts) {
                Ok(()) => self.d.publish_row(&self.id),
                Err(e) => eprintln!(
                    "demid: {}: could not hold unwritten project input: {e}",
                    self.id
                ),
            }
        }
    }

    pub(super) fn submit_running_prompt(
        &mut self,
        Prompt {
            text,
            mode,
            origin,
            files,
        }: Prompt,
        disposition: Disposition,
        reply: Option<oneshot::Sender<Result<Disposition>>>,
        policy: InputPolicy,
        opening_index: Option<usize>,
    ) {
        if files.is_some() {
            let error = "Project files require the verified opening writer";
            self.opening_admission_failed(opening_index, error);
            answer(reply, Err(error.into()));
            return;
        }
        let pending = if let Some(index) = opening_index {
            debug_assert!(reply.is_none());
            PendingControl::ProjectOpening {
                index,
                files: false,
            }
        } else {
            PendingControl::Prompt { reply, disposition }
        };
        if let Err(error) =
            self.write_control_in(HarnessCommand::Send { text, mode, origin }, pending, policy)
        {
            self.opening_admission_failed(opening_index, &error);
            eprintln!("demid: {}: send: {error}", self.id);
        }
    }

    /// The resume message for an agent interrupted mid-turn.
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

    /// Guarded Tree Resume still checks its target on the receipt path.
    pub(super) async fn resume(
        &mut self,
        owner: bool,
        repair: bool,
        confirm: Option<&WriterReview>,
    ) -> std::result::Result<ResumeResult, ResumeError> {
        let rec = self
            .resume_target(owner)
            .map_err(|error| ResumeError::Refused(error.to_string()))?;
        self.resume_admitted(&rec, repair, confirm).await
    }

    /// Relaunches a stopped agent. An agent cut off mid-turn gets the resume
    /// message; nothing is replayed.
    pub(super) async fn resume_admitted(
        &mut self,
        rec: &AgentRecord,
        repair: bool,
        confirm: Option<&WriterReview>,
    ) -> std::result::Result<ResumeResult, ResumeError> {
        let receipt = if repair && matches!(rec.lifecycle, Lifecycle::Interrupted { .. }) {
            crate::recovery::targeted(&self.d, rec, self.launch, confirm)?
        } else if confirm.is_some() {
            return Err(ResumeError::Refused(
                "writer review expired; use Resume again".into(),
            ));
        } else {
            Default::default()
        };
        if receipt.writer_review.is_some() {
            return Ok(receipt);
        }
        // Writer proof may already be durable. Never claim no effect for
        // a failure beyond this point, even if no new process was started.
        self.relaunch_for_resume(rec)
            .await
            .map_err(ResumeError::Unconfirmed)?;
        Ok(receipt)
    }

    async fn relaunch_for_resume(&mut self, rec: &AgentRecord) -> Result<()> {
        if crate::panel::fenced(&self.d, &self.id)? {
            return Err("panel job lacks settlement or exact writer proof".into());
        }
        let resume = self.resume_text(rec).or_else(|| {
            // A cancelled, never-launched dispatch still has its original task.
            (self.launch == 0).then(|| rec.spec.task.clone()).flatten()
        });
        let intent = LaunchIntent {
            prompt: resume.map(|text| Prompt {
                files: None,
                text,
                mode: SendMode::Auto,
                origin: Origin::Demi,
            }),
            ..Default::default()
        };
        self.relaunch(rec, intent, LaunchPrompts::All).await?;
        Ok(())
    }
}
