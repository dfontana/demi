//! OpenAI Chat Completions transport via Rig's low-level stream/fold only.
//! No Rig agent, tool executor, retry loop, database access, or arbitrary endpoint in production.
pub mod codex;
mod json;
pub mod model_pool;
pub mod routing;
mod transport;

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use transport::BoundedHttp;

use async_trait::async_trait;
use demi_core::{
    CONTEXT_VERSION, ContextRole, ProposedToolCall, Provider, ProviderErrorKind as Kind,
    ProviderFailure as Failure, ProviderProgress, ProviderProgressKind, ProviderRequest,
    ProviderResponse, ProviderSelection, ProviderUsage, ToolResult, TurnOutcome, TurnResult, Work,
    project, provider::valid_context,
};
use futures_util::StreamExt;
use rig_core::{
    completion::{CompletionRequest, ToolDefinition},
    error::{ErrorKind, ProviderError},
    message::{CallId, Message, Text, ToolCall, ToolFunction, ToolName, ToolResultContent},
    providers::openai::OpenAIConfig,
    streaming::{Item, PartKind, StreamEvent},
};
use tokio::{sync::broadcast, time::timeout};

const ENDPOINT: &str = "https://api.openai.com/v1";
const MAX_STREAM_BYTES: usize = 128 * 1024;
const MAX_EVENTS: usize = 8192;
const MAX_RESULT_BYTES: usize = 64 * 1024;
const DEADLINE: Duration = Duration::from_secs(90);

pub struct OpenAiProvider {
    model: String,
    // Never Debug/Serialize this struct: token must not appear in logs, DB or task errors.
    key: String,
    endpoint: String,
    client: rig_reqwest::reqwest::Client,
    deadline: Duration,
    codex: bool,
    account: Option<String>,
    secrets: Vec<String>,
}

impl OpenAiProvider {
    /// Opt-in production constructor. No caller can supply credentials on argv or redirect
    /// production requests to another host; proxy environment is ignored.
    pub fn from_env(model: &str) -> Result<Self, Failure> {
        let key =
            std::env::var("OPENAI_API_KEY").map_err(|_| Failure::new(Kind::InvalidRequest))?;
        Self::build(model, key, ENDPOINT.to_owned(), DEADLINE, true)
    }

    /// Explicit loopback-only fixture configuration; never used by the CLI.
    #[doc(hidden)]
    pub fn loopback_for_tests(
        model: &str,
        key: String,
        base_url: String,
        deadline: Duration,
    ) -> Result<Self, Failure> {
        if !base_url.starts_with("http://127.0.0.1:")
            || base_url.contains('@')
            || base_url.contains('#')
            || base_url.contains('?')
        {
            return Err(Failure::new(Kind::InvalidRequest));
        }
        Self::build(model, key, base_url, deadline, false)
    }

    fn build(
        model: &str,
        key: String,
        endpoint: String,
        deadline: Duration,
        https_only: bool,
    ) -> Result<Self, Failure> {
        if !valid_model(model)
            || key.len() < 8
            || key.len() > 2048
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            || model.contains(&key)
            || deadline.is_zero()
        {
            return Err(Failure::new(Kind::InvalidRequest));
        }
        let client = rig_reqwest::reqwest::Client::builder()
            .no_proxy()
            .redirect(rig_reqwest::reqwest::redirect::Policy::none())
            .https_only(https_only)
            .build()
            .map_err(|_| Failure::new(Kind::Transport))?;
        Ok(Self {
            model: model.to_owned(),
            key,
            endpoint,
            client,
            deadline,
            codex: false,
            account: None,
            secrets: Vec::new(),
        })
    }

    fn codex_session(model: &str, credential: codex::auth::Credential) -> Result<Self, Failure> {
        let client = rig_reqwest::reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(rig_reqwest::reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| Failure::new(Kind::Transport))?;
        Ok(Self {
            model: model.into(),
            key: credential.token,
            endpoint: "https://chatgpt.com/backend-api/codex".into(),
            client,
            deadline: DEADLINE,
            codex: true,
            account: credential.account,
            secrets: credential.secrets,
        })
    }

    fn contains_secret(&self, value: &str) -> bool {
        value.contains(&self.key) || self.secrets.iter().any(|s| value.contains(s))
    }
    fn redact(&self, value: &str) -> String {
        let mut value = redact(value, &self.key);
        for secret in &self.secrets {
            value = redact(&value, secret);
        }
        value
    }

    /// Only typed projection, bounded stream and normalized final leave this adapter.
    pub async fn invoke(
        &self,
        request: ProviderRequest,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> Result<ProviderResponse, Failure> {
        if request.version != CONTEXT_VERSION
            || request.selection != self.selection().expect("selection is fixed")
            || request.agent_id.is_empty()
            || request.agent_id.len() > 128
            || request.invocation_id.is_empty()
            || request.invocation_id.len() > 128
            || request.run_id.is_empty()
            || request.run_id.len() > 128
            || request.context.is_empty()
            || !valid_context(&request.context)
            || request.tools.len() > 16
        {
            return Err(Failure::new(Kind::InvalidRequest));
        }
        // Timeout encloses HTTP connect, all polls, and final fold. Dropping the future
        // drops Rig's stream and closes the HTTP body; Runtime abortion does likewise.
        timeout(self.deadline, self.invoke_inner(request, progress))
            .await
            .unwrap_or_else(|_| Err(Failure::new(Kind::Deadline)))
    }

    async fn invoke_inner(
        &self,
        request: ProviderRequest,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> Result<ProviderResponse, Failure> {
        let mut history = Vec::new();
        for m in &request.context {
            history.push(match m.role {
                ContextRole::User | ContextRole::Summary => Message::User {
                    content: vec![rig_core::message::UserContent::Text(Text::new(&m.text))],
                },
                ContextRole::Assistant => {
                    Message::Assistant(rig_core::message::AssistantMessage::new(vec![
                        rig_core::message::AssistantContent::Text(Text::new(&m.text)),
                    ]))
                }
                ContextRole::AssistantCalls => {
                    let response: ProviderResponse = serde_json::from_str(&m.text)
                        .map_err(|_| Failure::new(Kind::InvalidRequest))?;
                    let mut parts = Vec::new();
                    if !response.text.is_empty() {
                        parts.push(rig_core::message::AssistantContent::Text(Text::new(
                            &response.text,
                        )));
                    }
                    for call in &response.tool_calls {
                        if !valid_id(&call.id) || !valid_name(&call.name) {
                            return Err(Failure::new(Kind::InvalidRequest));
                        }
                        let name = ToolName::new(&call.name)
                            .map_err(|_| Failure::new(Kind::InvalidRequest))?;
                        let args = json::parse_object(&call.arguments_json)
                            .ok_or_else(|| Failure::new(Kind::InvalidRequest))?;
                        parts.push(rig_core::message::AssistantContent::ToolCall(
                            ToolCall::new(
                                CallId::from_wire(&call.id),
                                ToolFunction::new(name, args),
                            ),
                        ));
                    }
                    Message::Assistant(rig_core::message::AssistantMessage::new(parts))
                }
                ContextRole::ToolResult => {
                    let result: ToolResult = serde_json::from_str(&m.text)
                        .map_err(|_| Failure::new(Kind::InvalidRequest))?;
                    let call = history
                        .last()
                        .and_then(|entry| match entry {
                            Message::Assistant(reply) => {
                                reply.content.iter().rev().find_map(|part| match part {
                                    rig_core::message::AssistantContent::ToolCall(call)
                                        if call.id.wire() == result.call_id =>
                                    {
                                        Some(call.clone())
                                    }
                                    _ => None,
                                })
                            }
                            _ => None,
                        })
                        .ok_or_else(|| Failure::new(Kind::InvalidRequest))?;
                    Message::User {
                        content: vec![rig_core::message::UserContent::ToolResult(
                            call.result(vec![ToolResultContent::Text(Text::new(&result.text))]),
                        )],
                    }
                }
            });
        }
        let mut completion = CompletionRequest::from(history);
        let mut tool_names = HashSet::new();
        for tool in &request.tools {
            if !valid_name(&tool.name)
                || self.contains_secret(&tool.name)
                || !tool_names.insert(&tool.name)
                || tool.description.len() > 2048
                || tool.parameters_json.len() > 4096
            {
                return Err(Failure::new(Kind::Limit));
            }
            let name = ToolName::new(&tool.name).map_err(|_| Failure::new(Kind::InvalidRequest))?;
            let schema = json::parse_object(&tool.parameters_json)
                .ok_or_else(|| Failure::new(Kind::InvalidRequest))?;
            completion = completion.tool(ToolDefinition::new(name, &tool.description, schema));
        }
        let http = BoundedHttp::new(self.client.clone())
            .responses(self.codex)
            .preserve_ids(&request)
            .map_err(|_| Failure::new(Kind::InvalidRequest))?;
        let mut config = if self.codex {
            OpenAIConfig::with_key(&rig_core::providers::chatgpt::DIALECT, self.key.clone())
        } else {
            OpenAIConfig::new(self.key.clone())
                .with_route(rig_core::providers::openai::wire::Route::Chat)
        }
        .with_base_url(&self.endpoint);
        if let Some(account) = &self.account {
            config = config.with_account_id(account);
        }
        let model = config.connect(http.clone()).completion(&self.model);
        let mut stream = model
            .stream(completion)
            .map_err(|_| Failure::new(Kind::InvalidRequest))?;
        let (mut bytes, mut events) = (0usize, 0usize);
        let mut raw_arguments: HashMap<usize, String> = HashMap::new();
        let progress_for = |kind| ProviderProgress {
            agent_id: request.agent_id.clone(),
            run_id: request.run_id.clone(),
            invocation_id: request.invocation_id.clone(),
            kind,
        };
        while let Some(item) = stream.next().await {
            events += 1;
            if events > MAX_EVENTS {
                return Err(Failure::new(Kind::Limit));
            }
            let item = item.map_err(|error| {
                if http.exceeded() {
                    Failure::new(Kind::Limit)
                } else if http.invalid_wire() {
                    Failure::new(Kind::Stream)
                } else {
                    map_error(error)
                }
            })?;
            match item {
                Item::Event(StreamEvent::Text { text, .. }) => {
                    bytes = bytes.saturating_add(text.len());
                    if bytes > MAX_STREAM_BYTES {
                        return Err(Failure::new(Kind::Limit));
                    }
                    let _ = progress.send(progress_for(ProviderProgressKind::TextBytes(bytes)));
                }
                Item::Event(StreamEvent::Arguments { part, json }) => {
                    bytes = bytes.saturating_add(json.len());
                    if bytes > MAX_STREAM_BYTES {
                        return Err(Failure::new(Kind::Limit));
                    }
                    raw_arguments
                        .entry(part.index())
                        .or_default()
                        .push_str(&json);
                }
                Item::Event(StreamEvent::Start {
                    kind: PartKind::ToolCall,
                    ..
                }) => {
                    let _ = progress.send(progress_for(ProviderProgressKind::ToolCallStarted));
                }
                Item::Event(StreamEvent::Reasoning { text, .. }) => {
                    bytes = bytes.saturating_add(text.len());
                    if bytes > MAX_STREAM_BYTES {
                        return Err(Failure::new(Kind::Limit));
                    }
                }
                Item::Unknown(_) => return Err(Failure::new(Kind::Stream)),
                _ => {}
            }
        }
        let final_response = stream.finish().await.map_err(|error| {
            if http.exceeded() {
                Failure::new(Kind::Limit)
            } else if http.invalid_wire() {
                Failure::new(Kind::Stream)
            } else {
                map_error(error)
            }
        })?;
        match final_response.stop() {
            rig_core::message::StopReason::Stop | rig_core::message::StopReason::ToolUse => {}
            rig_core::message::StopReason::Length => return Err(Failure::new(Kind::Truncated)),
            _ => return Err(Failure::new(Kind::Stream)),
        }
        let mut seen = HashSet::new();
        let mut calls = Vec::new();
        let mut raw_arguments: Vec<_> = raw_arguments.into_iter().collect();
        raw_arguments.sort_by_key(|(part, _)| *part);
        let mut raw_arguments = raw_arguments.into_iter().map(|(_, json)| json);
        for call in final_response.tool_calls() {
            if calls.len() >= 16 {
                return Err(Failure::new(Kind::Limit));
            }
            let id = call.id.wire().to_string();
            if !valid_id(&id) || self.contains_secret(&id) || !seen.insert(id.clone()) {
                return Err(Failure::new(Kind::Stream));
            }
            let name = call.function.name.as_ref();
            if !valid_name(name) || self.contains_secret(name) {
                return Err(Failure::new(Kind::Stream));
            }
            let args = call.function.arguments_value();
            let raw = raw_arguments
                .next()
                .ok_or_else(|| Failure::new(Kind::Stream))?;
            let parsed = json::parse_object(&raw).ok_or_else(|| Failure::new(Kind::Stream))?;
            if parsed != args {
                return Err(Failure::new(Kind::Stream));
            }
            let arguments_json = self.redact(&args.to_string());
            if arguments_json.len() > 16 * 1024 {
                return Err(Failure::new(Kind::Limit));
            }
            calls.push(ProposedToolCall {
                id,
                name: name.to_owned(),
                arguments_json,
            });
        }
        if raw_arguments.next().is_some() {
            return Err(Failure::new(Kind::Stream));
        }
        let mut text = self.redact(&final_response.text());
        // Tool-only answers remain inspectable; only the host can execute granted controls.
        if text.trim().is_empty() && !calls.is_empty() {
            text = "[Model proposed tool calls.]".into();
        }
        if text.trim().is_empty() || text.len() > MAX_RESULT_BYTES || text.contains('\0') {
            return Err(Failure::new(Kind::Limit));
        }
        let response_id = final_response
            .origin
            .response_id
            .as_deref()
            .filter(|id| {
                id.len() <= 128
                    && !self.contains_secret(id)
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-:/".contains(&b))
            })
            .map(str::to_owned);
        let result = ProviderResponse {
            text,
            response_id,
            usage: ProviderUsage {
                input_tokens: final_response.usage.input_tokens,
                output_tokens: final_response.usage.output_tokens,
                total_tokens: final_response.usage.total_tokens,
            },
            tool_calls: calls,
        };
        if serde_json::to_vec(&result)
            .map_err(|_| Failure::new(Kind::Internal))?
            .len()
            > MAX_RESULT_BYTES
        {
            return Err(Failure::new(Kind::Limit));
        }
        Ok(result)
    }
}

fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:/".contains(&b))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn redact(value: &str, key: &str) -> String {
    value.replace(key, "[REDACTED]")
}

fn map_error(error: ProviderError) -> Failure {
    let kind = if matches!(error, ProviderError::Truncated) {
        Kind::Truncated
    } else {
        match error.kind() {
            ErrorKind::ProviderResponse
                if error
                    .provider_response_status()
                    .is_some_and(|s| !s.is_success()) =>
            {
                Kind::Http
            }
            ErrorKind::ProviderResponse
            | ErrorKind::Json
            | ErrorKind::Response
            | ErrorKind::Provider => Kind::Stream,
            _ => Kind::Transport,
        }
    };
    Failure {
        kind,
        http_status: error.provider_response_status().map(|s| s.as_u16()),
    }
}

/// Identity-preserving conversion for a *trusted, externally completed* result. The runtime
/// persists authorized results and schedules follow-up turns; this helper never executes calls.
pub fn completed_tool_result(
    call: &ProposedToolCall,
    result: &ToolResult,
) -> Result<Message, Failure> {
    if call.id != result.call_id
        || !valid_id(&call.id)
        || !valid_name(&call.name)
        || call.arguments_json.len() > 16 * 1024
        || result.text.len() > demi_core::native::MAX_RESULT_MESSAGE_BYTES
        || result.text.contains('\0')
    {
        return Err(Failure::new(Kind::InvalidRequest));
    }
    let name = ToolName::new(&call.name).map_err(|_| Failure::new(Kind::InvalidRequest))?;
    let args = json::parse_object(&call.arguments_json)
        .ok_or_else(|| Failure::new(Kind::InvalidRequest))?;
    let rig_call = ToolCall::new(CallId::from_wire(&call.id), ToolFunction::new(name, args));
    Ok(Message::User {
        content: vec![rig_core::message::UserContent::ToolResult(
            rig_call.result(vec![ToolResultContent::Text(Text::new(&result.text))]),
        )],
    })
}

#[async_trait]
impl Provider for OpenAiProvider {
    fn ledger_metadata(&self) -> (&str, &str, &str) {
        ("openai", "chat-completions-v1", "billable-explicit-retry")
    }
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: if self.codex { "openai-codex" } else { "openai" }.into(),
            model: self.model.clone(),
        })
    }
    async fn turn(&self, work: Work) -> anyhow::Result<TurnOutcome> {
        let (progress, _) = broadcast::channel(1);
        self.turn_typed(work, progress)
            .await
            .map(|result| result.outcome)
            .map_err(|_| anyhow::anyhow!("provider request failed (details suppressed)"))
    }
    async fn turn_typed(
        &self,
        work: Work,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, Failure> {
        let request = project(&work, self.selection().expect("configured provider"))?;
        self.turn_request(work, Some(request), progress).await
    }
    async fn turn_request(
        &self,
        _work: Work,
        request: Option<ProviderRequest>,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, Failure> {
        let response = self
            .invoke(
                request.ok_or_else(|| Failure::new(Kind::InvalidRequest))?,
                progress,
            )
            .await?;
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}
