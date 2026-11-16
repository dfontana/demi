use super::{AGENT_NOT_RUNNING, Actor, SHIM_CONNECTION_FAILED, answer, reply_error};
use crate::registry::Reported;
use crate::util::Result;
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::ControlResponse;
use demi_protocol::agent::RunStatus;
use demi_protocol::daemon::{Disposition, SendMode};
use demi_protocol::meta::Origin;
use demi_shim::ShimRequest;
use tokio::sync::oneshot;

use demi_protocol::control::AgentCommand;
use demi_protocol::control::{
    AgentControl, AgentControlResult, CompactResult, ConfigureResult, ModelInfo, ModelsResult,
};

#[allow(clippy::large_enum_variant)]
pub(super) enum PendingControl {
    Prompt {
        reply: Option<oneshot::Sender<Result<Disposition>>>,
        disposition: Disposition,
    },
    Commands(oneshot::Sender<Result<Vec<AgentCommand>>>),
    SendPreflight {
        text: String,
        mode: SendMode,
        origin: Origin,
        disposition: Disposition,
        reply: Option<oneshot::Sender<Result<Disposition>>>,
    },
    Compact(oneshot::Sender<Result<CompactResult>>),
    Models {
        reply: oneshot::Sender<Result<ModelsResult>>,
        models: Option<Vec<ModelInfo>>,
        thinking_levels: Option<Vec<String>>,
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
        PendingControl::Commands(reply) => reply_error(reply, error),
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
    /// decodes the response from the shim log.
    pub(super) async fn write_control(
        &mut self,
        cmd: HarnessCommand,
        pending: PendingControl,
    ) -> Result<()> {
        let encoded = match self.codec.as_mut() {
            Some(codec) if self.conn.is_some() => codec.encode(&cmd),
            _ => Err(AGENT_NOT_RUNNING.into()),
        };
        let encoded = match encoded {
            Ok(encoded) => encoded,
            Err(error) => {
                fail_control(pending, error.clone());
                return Err(error);
            }
        };
        let Some(request_id) = encoded.response_ids.first().cloned() else {
            let error = "Pi command has no correlated response id".to_owned();
            fail_control(pending, error.clone());
            return Err(error);
        };
        if matches!(cmd, HarnessCommand::Send { .. }) {
            self.notification_prompts.insert(request_id.clone());
            self.awaiting_input = true;
        }
        self.receipts.controls.insert(request_id.clone(), pending);
        for line in encoded.lines {
            if !self
                .req(ShimRequest::Write { line: Some(line) }, None)
                .await
            {
                let error = SHIM_CONNECTION_FAILED.to_owned();
                self.notification_prompts.remove(&request_id);
                if let Some(pending) = self.receipts.controls.remove(&request_id) {
                    fail_control(pending, error.clone());
                }
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) async fn compact(
        &mut self,
        instructions: Option<String>,
        reply: oneshot::Sender<Result<CompactResult>>,
    ) -> Result<()> {
        if self.control_busy() {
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

    fn control_busy(&self) -> bool {
        self.awaiting_input
            || self.codec.as_ref().is_some_and(|codec| codec.is_busy())
            // Error blocks compaction too, though it is not mid-turn.
            || self.status.is_mid_turn()
            || self.status == RunStatus::Error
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
            models: None,
            thinking_levels: None,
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
        if result.is_err() || matches!(&result, Ok(ControlResponse::Prompt { handled: true })) {
            self.notification_prompts.remove(&request_id);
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
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                fail_control(pending, error);
                return;
            }
        };
        match (pending, response) {
            (PendingControl::Prompt { reply, disposition }, ControlResponse::Prompt { .. }) => {
                // `handled` says only that this prompt did not start a run.
                // Extension-triggered work is tracked by normal lifecycle events.
                answer(reply, Ok(disposition));
            }
            (PendingControl::Commands(reply), ControlResponse::Commands(commands)) => {
                self.commands = Some(commands.clone());
                let _ = reply.send(Ok(commands));
            }
            (
                PendingControl::SendPreflight {
                    text,
                    mode,
                    origin,
                    disposition,
                    reply,
                },
                ControlResponse::Commands(commands),
            ) => {
                self.commands = Some(commands.clone());
                if let Err(error) = self.validate_prompt_with_commands(&text, &commands) {
                    answer(reply, Err(error));
                    return;
                }
                let pending = PendingControl::Prompt { reply, disposition };
                let _ = self
                    .write_control(HarnessCommand::Send { text, mode, origin }, pending)
                    .await;
            }
            (PendingControl::Compact(reply), ControlResponse::Compact(result)) => {
                let _ = reply.send(Ok(result));
            }
            (
                PendingControl::Models {
                    reply,
                    models: _,
                    thinking_levels,
                },
                ControlResponse::Models(models),
            ) => {
                let pending = PendingControl::Models {
                    reply,
                    models: Some(models),
                    thinking_levels,
                };
                let _ = self
                    .write_control(HarnessCommand::GetThinkingLevels, pending)
                    .await;
            }
            (
                PendingControl::Models {
                    reply,
                    models,
                    thinking_levels: _,
                },
                ControlResponse::ThinkingLevels(levels),
            ) => {
                let pending = PendingControl::Models {
                    reply,
                    models,
                    thinking_levels: Some(levels),
                };
                let _ = self.write_control(HarnessCommand::GetState, pending).await;
            }
            (
                PendingControl::Models {
                    reply,
                    models,
                    thinking_levels,
                },
                ControlResponse::SessionState {
                    model,
                    thinking,
                    session_name: _,
                },
            ) => {
                let _ = reply.send(Ok(ModelsResult {
                    models: models.unwrap_or_default(),
                    thinking_levels: thinking_levels.unwrap_or_default(),
                    current_model: model,
                    thinking,
                }));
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
                    model,
                    thinking,
                    session_name: _,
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
            (pending, _) => fail_control(pending, "unexpected Pi control response".into()),
        }
    }

    pub(super) fn fail_controls(&mut self, error: &str) {
        for (_, pending) in self.receipts.controls.drain() {
            fail_control(pending, error.to_owned());
        }
    }
}
