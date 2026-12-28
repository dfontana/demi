use super::attachments::{AttachmentSendError, Reply as AttachmentReply};
use super::send::InputPolicy;
use super::{AGENT_NOT_RUNNING, Actor, WriteTag, answer, reply_error};
use crate::admission::Prompt;
use crate::registry::Reported;
use crate::util::Result;
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::{ControlResponse, Idle, TopicPromptReceipt};
use demi_protocol::daemon::Disposition;
use tokio::sync::oneshot;

use demi_protocol::control::AgentCommand;
use demi_protocol::control::{
    AgentControl, AgentControlResult, CompactResult, ConfigureResult, ModelsResult,
};

#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;

#[allow(clippy::large_enum_variant)]
pub(super) enum PendingControl {
    Prompt {
        reply: Option<oneshot::Sender<Result<Disposition>>>,
        disposition: Disposition,
    },
    AttachmentPrompt(AttachmentReply, crate::attachments::Claim),
    /// A real prompt for this ordinal of the verified opening sequence.
    ProjectOpening {
        index: usize,
        files: bool,
    },
    CompactionPrompt(Prompt),
    Topic(super::topics::PendingTopic),
    Commands(oneshot::Sender<Result<Vec<AgentCommand>>>),
    LaunchModel(oneshot::Sender<Result<Option<String>>>),
    FreshState(oneshot::Sender<Result<super::fresh::Sample>>),
    SendPreflight {
        prompt: Prompt,
        disposition: Disposition,
        reply: Option<oneshot::Sender<Result<Disposition>>>,
        opening_index: Option<usize>,
    },
    Compact(oneshot::Sender<Result<CompactResult>>),
    Models {
        reply: oneshot::Sender<Result<ModelsResult>>,
        result: ModelsResult,
    },
    Configure {
        reply: oneshot::Sender<Result<ConfigureResult>>,
        thinking: Option<String>,
    },
    Control {
        reply: oneshot::Sender<Result<AgentControlResult>>,
        action: AgentControl,
    },
}

fn fail_control(pending: PendingControl, error: String) {
    match pending {
        PendingControl::Prompt { reply, .. } => {
            answer(reply, Err(error));
        }
        PendingControl::AttachmentPrompt(reply, _) => {
            let _ = reply.send(Err(AttachmentSendError::Unconfirmed(error)));
        }
        PendingControl::CompactionPrompt(_) | PendingControl::ProjectOpening { .. } => (),
        PendingControl::Topic(pending) => pending.unconfirmed(error),
        PendingControl::Commands(reply) => reply_error(reply, error),
        PendingControl::LaunchModel(reply) => reply_error(reply, error),
        PendingControl::FreshState(reply) => reply_error(reply, error),
        PendingControl::SendPreflight { reply, .. } => {
            answer(reply, Err(error));
        }
        PendingControl::Compact(reply) => reply_error(reply, error),
        PendingControl::Models { reply, .. } => reply_error(reply, error),
        PendingControl::Configure { reply, .. } => reply_error(reply, error),
        PendingControl::Control { reply, .. } => reply_error(reply, error),
    }
}

impl Actor {
    /// Write a correlated Pi command and keep its caller until the adapter
    /// decodes the response from stdout.
    pub(super) async fn write_control(
        &mut self,
        cmd: HarnessCommand,
        pending: PendingControl,
    ) -> Result<()> {
        self.write_control_in(cmd, pending, InputPolicy::Direct)
    }

    pub(super) fn write_control_in(
        &mut self,
        cmd: HarnessCommand,
        pending: PendingControl,
        policy: InputPolicy,
    ) -> Result<()> {
        self.write_correlated(cmd, pending, policy).map(drop)
    }

    pub(super) fn write_correlated(
        &mut self,
        cmd: HarnessCommand,
        pending: PendingControl,
        policy: InputPolicy,
    ) -> Result<String> {
        let encoded = match self.codec.as_mut() {
            Some(codec) if self.conn.is_some() => codec.encode(&cmd),
            _ => Err(AGENT_NOT_RUNNING.into()),
        };
        let encoded = match encoded {
            Ok(encoded) => encoded,
            Err(error) => {
                self.fail_unwritten_control(pending, error.clone());
                return Err(error);
            }
        };
        if matches!(
            pending,
            PendingControl::Topic(_)
                | PendingControl::ProjectOpening { .. }
                | PendingControl::AttachmentPrompt(..)
        ) && (encoded.lines.len() != 1 || encoded.response_ids.len() != 1)
        {
            let error = if matches!(pending, PendingControl::Topic(_)) {
                "topic send requires one correlated prompt"
            } else if matches!(pending, PendingControl::AttachmentPrompt(..)) {
                "attachment send requires one correlated prompt"
            } else {
                "project opening requires one correlated prompt"
            }
            .to_owned();
            self.fail_unwritten_control(pending, error.clone());
            return Err(error);
        }
        let Some(request_id) = encoded.response_ids.first().cloned() else {
            let error = "Pi command has no correlated response id".to_owned();
            self.fail_unwritten_control(pending, error.clone());
            return Err(error);
        };
        // Opening the new lead also requests its slash catalogue. Order that
        // read behind the exact idle-only prompt receipt, without granting it
        // the extra capacity reserved for already accepted launch input.
        let policy = if matches!(pending, PendingControl::Commands(_))
            && let Some(conn) = &self.conn
            && let Some(id) = conn.staged_barrier()
            && matches!(
                self.receipts.controls.get(id),
                Some(PendingControl::ProjectOpening { files: true, .. })
            ) {
            if let Err(error) = conn.check_input(&encoded.lines) {
                self.fail_unwritten_control(pending, error.message().into());
                return Err(error.message().into());
            }
            InputPolicy::Staged
        } else {
            policy
        };
        // Pi can process consecutive commands concurrently. Neither a slash
        // preflight nor an idle-only opening can let the next line race it.
        let barrier = (policy == InputPolicy::Staged
            && matches!(
                pending,
                PendingControl::SendPreflight { .. }
                    | PendingControl::ProjectOpening { files: true, .. }
            ))
        .then(|| request_id.clone());
        self.receipts.controls.insert(request_id.clone(), pending);
        let prompt = matches!(
            cmd,
            HarnessCommand::Send { .. }
                | HarnessCommand::SendTopic { .. }
                | HarnessCommand::SendIdle { .. }
        )
        .then_some(request_id.as_str());
        let result = self.queue_lines(
            encoded.lines,
            Some(WriteTag::Control(request_id.clone())),
            prompt,
            policy,
            barrier,
        );
        if let Err(error) = &result {
            if let Some(PendingControl::Topic(_) | PendingControl::AttachmentPrompt(..)) =
                self.receipts.controls.get(&request_id)
                && let Some(pending) = self.receipts.controls.remove(&request_id)
            {
                // This prompt is exactly one line. queue_lines can
                // fail before staging it, not after handing it to the pipe.
                self.fail_unwritten_control(pending, error.clone());
            } else {
                self.write_receipt(WriteTag::Control(request_id.clone()), Err(error.clone()));
            }
        }
        result.map(|()| request_id)
    }

    fn fail_unwritten_control(&self, pending: PendingControl, error: String) {
        match pending {
            PendingControl::Topic(pending) => self.refuse_topic(pending, error),
            PendingControl::AttachmentPrompt(reply, _) => {
                let _ = reply.send(Err(AttachmentSendError::Refused(error)));
            }
            pending => fail_control(pending, error),
        }
    }

    pub(super) fn fail_pending_control(&mut self, pending: PendingControl, error: String) {
        if matches!(pending, PendingControl::CompactionPrompt(_)) {
            self.hold_compaction_queue(&error);
        }
        fail_control(pending, error);
    }

    pub(super) async fn compact(
        &mut self,
        instructions: Option<String>,
        reply: oneshot::Sender<Result<CompactResult>>,
    ) -> Result<()> {
        if self.runtime().manual_compaction_blocked() {
            let error = "refusing to compact while the agent is busy; Pi manual compaction aborts the active turn";
            let _ = reply.send(Err(error.into()));
            return Err(error.into());
        }
        self.write_control(
            HarnessCommand::Compact { instructions },
            PendingControl::Compact(reply),
        )
        .await
    }

    pub(super) async fn configure(
        &mut self,
        model: Option<String>,
        thinking: Option<String>,
        reply: oneshot::Sender<Result<ConfigureResult>>,
    ) {
        if model.is_none() && thinking.is_none() {
            let _ = reply.send(Err("model or thinking is required".into()));
            return;
        }
        let first = if let Some(model_name) = model.as_deref() {
            match model_name.split_once('/') {
                Some((provider, model)) if !provider.is_empty() && !model.is_empty() => {
                    HarnessCommand::SetModel {
                        provider: provider.to_owned(),
                        model: model.to_owned(),
                    }
                }
                _ => {
                    let _ = reply.send(Err("model must be provider/model".into()));
                    return;
                }
            }
        } else {
            HarnessCommand::SetThinking(thinking.clone().unwrap_or_default())
        };
        let pending = PendingControl::Configure { reply, thinking };
        if let Err(error) = self.write_control(first, pending).await {
            eprintln!("demid: {}: configure: {error}", self.id);
        }
    }

    pub(super) async fn models(&mut self, reply: oneshot::Sender<Result<ModelsResult>>) {
        let pending = PendingControl::Models {
            reply,
            result: ModelsResult::default(),
        };
        if let Err(error) = self.write_control(HarnessCommand::GetModels, pending).await {
            eprintln!("demid: {}: model discovery: {error}", self.id);
        }
    }

    pub(super) async fn control(
        &mut self,
        action: AgentControl,
        reply: oneshot::Sender<Result<AgentControlResult>>,
    ) {
        let command = match &action {
            AgentControl::SessionStats => HarnessCommand::GetStats,
            AgentControl::GetSessionName => HarnessCommand::GetState,
            AgentControl::SetSessionName { name } => {
                HarnessCommand::SetSessionName { name: name.clone() }
            }
            AgentControl::ExportHtml { output_path } => HarnessCommand::ExportHtml {
                output_path: output_path.clone(),
            },
            AgentControl::CopyAssistantText => HarnessCommand::LastAssistantText,
        };
        let pending = PendingControl::Control { reply, action };
        if let Err(error) = self.write_control(command, pending).await {
            eprintln!("demid: {}: control: {error}", self.id);
        }
    }

    pub(super) async fn control_response(
        &mut self,
        request_id: String,
        result: std::result::Result<ControlResponse, String>,
    ) {
        if let Ok(ControlResponse::SessionState { quiescent, .. }) = &result {
            self.protection.observe_native_idle(
                *quiescent
                    && self
                        .codec
                        .as_ref()
                        .is_some_and(|codec| codec.idle() == Idle::Confirmed),
            );
        }
        // Every state reply, including idle probes nobody awaits, says what
        // the harness is really running; rows show it.
        if let Ok(ControlResponse::SessionState {
            model, thinking, ..
        }) = &result
            && self.d.reg.set_reported(
                &self.id,
                Reported {
                    model: model.clone(),
                    thinking: thinking.clone(),
                },
            )
        {
            self.d.publish_row(&self.id);
        }
        let Some(pending) = self.receipts.controls.remove(&request_id) else {
            return;
        };
        if matches!(pending, PendingControl::ProjectOpening { files: true, .. }) {
            // The opening was already journaled: even an explicit refusal is
            // not permission to retry it. Hold only the still-unwritten tail.
            if !matches!(
                result,
                Ok(ControlResponse::Prompt {
                    started: true,
                    handled: false
                })
            ) {
                self.fail_transport("Pi did not confirm starting the project with its files; check the lead before sending again".into());
            }
            return;
        }
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                if let PendingControl::CompactionPrompt(prompt) = pending {
                    // A correlated native refusal is different from a
                    // missing receipt or a failing pipe write.
                    self.hold_refused_compaction_prompt(prompt, &error);
                } else {
                    if let PendingControl::SendPreflight {
                        opening_index: Some(_),
                        ..
                    } = &pending
                    {
                        self.fail_transport(error.clone());
                    }
                    fail_control(pending, error);
                }
                return;
            }
        };
        match (pending, response) {
            (
                PendingControl::CompactionPrompt(_) | PendingControl::ProjectOpening { .. },
                ControlResponse::Prompt { .. },
            ) => {}
            (PendingControl::Topic(pending), ControlResponse::TopicPrompt(receipt)) => {
                match receipt {
                    TopicPromptReceipt::Started => self.accept_topic(pending, false),
                    TopicPromptReceipt::Queued => self.accept_topic(pending, true),
                    TopicPromptReceipt::Refused(error) => self.refuse_topic(pending, error),
                }
            }
            (PendingControl::Prompt { reply, disposition }, ControlResponse::Prompt { .. }) => {
                // `handled` says only that this prompt did not start a run.
                // Extension-triggered work is tracked by normal lifecycle events.
                answer(reply, Ok(disposition));
            }
            (
                PendingControl::AttachmentPrompt(reply, claim),
                ControlResponse::Prompt { started: true, .. },
            ) => {
                claim.sent();
                let _ = reply.send(Ok(Disposition::Sent));
            }
            (PendingControl::AttachmentPrompt(reply, _), _) => {
                let _ = reply.send(Err(AttachmentSendError::Unconfirmed(
                    "Pi did not confirm that the attachment prompt started".into(),
                )));
            }
            (PendingControl::LaunchModel(reply), ControlResponse::SessionState { model, .. }) => {
                let _ = reply.send(Ok(model));
            }
            (
                PendingControl::FreshState(reply),
                ControlResponse::SessionState {
                    model,
                    thinking,
                    session_file,
                    quiescent,
                    ..
                },
            ) => {
                let _ = reply.send(Ok(super::fresh::Sample {
                    model,
                    thinking,
                    session_file,
                    quiescent,
                }));
            }
            (PendingControl::Commands(reply), ControlResponse::Commands(commands)) => {
                self.commands = Some(commands.clone());
                let _ = reply.send(Ok(commands));
            }
            (
                PendingControl::SendPreflight {
                    prompt,
                    disposition,
                    reply,
                    opening_index,
                },
                ControlResponse::Commands(commands),
            ) => {
                self.commands = Some(commands.clone());
                if let Err(error) = self.validate_prompt_with_commands(&prompt.text, &commands) {
                    self.opening_admission_failed(opening_index, &error);
                    answer(reply, Err(error));
                    return;
                }
                self.submit_running_prompt(
                    prompt,
                    disposition,
                    reply,
                    InputPolicy::Direct,
                    opening_index,
                );
            }
            (PendingControl::Compact(reply), ControlResponse::Compact(result)) => {
                let _ = reply.send(Ok(result));
            }
            (PendingControl::Models { reply, mut result }, response) => {
                let next = match response {
                    ControlResponse::Models(models) => {
                        result.models = models;
                        HarnessCommand::GetThinkingLevels
                    }
                    ControlResponse::ThinkingLevels(levels) => {
                        result.thinking_levels = levels;
                        HarnessCommand::GetState
                    }
                    ControlResponse::SessionState {
                        model, thinking, ..
                    } => {
                        result.current_model = model;
                        result.thinking = thinking;
                        let _ = reply.send(Ok(result));
                        return;
                    }
                    _ => return reply_error(reply, "unexpected Pi control response"),
                };
                let _ = self
                    .write_control(next, PendingControl::Models { reply, result })
                    .await;
            }
            (
                PendingControl::Configure {
                    reply,
                    thinking: Some(level),
                },
                ControlResponse::ModelChanged(_),
            ) => {
                let pending = PendingControl::Configure {
                    reply,
                    thinking: Some(level.clone()),
                };
                let _ = self
                    .write_control(HarnessCommand::SetThinking(level), pending)
                    .await;
            }
            (
                PendingControl::Configure { reply, thinking },
                ControlResponse::ModelChanged(_) | ControlResponse::ThinkingChanged,
            ) => {
                let pending = PendingControl::Configure { reply, thinking };
                let _ = self.write_control(HarnessCommand::GetState, pending).await;
            }
            (
                PendingControl::Configure { reply, thinking: _ },
                ControlResponse::SessionState {
                    model, thinking, ..
                },
            ) => {
                // Pi persists the switch in its session, but Demi's launch
                // flags would override it on the next relaunch or attach, so
                // they follow the accepted effective selection.
                match self.d.reg.set_launch_selection(
                    &self.id,
                    model.as_deref(),
                    thinking.as_deref(),
                ) {
                    Ok(()) => self.d.publish_row(&self.id),
                    Err(error) => eprintln!("demid: {}: configure: {error}", self.id),
                }
                let _ = reply.send(Ok(ConfigureResult { model, thinking }));
            }
            (
                PendingControl::Control {
                    reply,
                    action: AgentControl::SessionStats,
                    ..
                },
                ControlResponse::SessionStats(stats),
            ) => {
                let _ = reply.send(Ok(AgentControlResult::SessionStats(Box::new(stats))));
            }
            (
                PendingControl::Control {
                    reply,
                    action: AgentControl::GetSessionName,
                    ..
                },
                ControlResponse::SessionState { session_name, .. },
            ) => {
                let _ = reply.send(Ok(AgentControlResult::SessionName { name: session_name }));
            }
            (
                PendingControl::Control {
                    reply,
                    action: AgentControl::SetSessionName { .. },
                },
                ControlResponse::SessionNamed,
            ) => {
                let pending = PendingControl::Control {
                    reply,
                    action: AgentControl::GetSessionName,
                };
                let _ = self.write_control(HarnessCommand::GetState, pending).await;
            }
            (
                PendingControl::Control {
                    reply,
                    action: AgentControl::ExportHtml { .. },
                    ..
                },
                ControlResponse::Exported(path),
            ) => {
                let _ = reply.send(Ok(AgentControlResult::Exported { path }));
            }
            (
                PendingControl::Control {
                    reply,
                    action: AgentControl::CopyAssistantText,
                    ..
                },
                ControlResponse::AssistantText(text),
            ) => {
                let _ = reply.send(Ok(AgentControlResult::AssistantText { text }));
            }
            (pending, _) => {
                let reason = "unexpected Pi control response";
                if let PendingControl::SendPreflight { opening_index, .. } = &pending {
                    self.opening_admission_failed(*opening_index, reason);
                }
                self.fail_pending_control(pending, reason.into());
            }
        }
    }

    pub(super) fn fail_controls(&mut self, error: &str) {
        for (_, pending) in self.receipts.controls.drain() {
            fail_control(pending, error.to_owned());
        }
    }
}
