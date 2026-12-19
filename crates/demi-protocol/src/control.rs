//! Session controls Demi runs through the harness (M2-15): `/` completion,
//! compaction, model and thinking. Served by the daemon in protocol 4:
//! `agents.commands(IdParams)` returns `[AgentCommand]` and
//! `agents.models(IdParams)` returns `ModelsResult`.

use crate::ids::AgentId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where a `/` command comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommandSource {
    /// Registered by a harness extension (Pi `registerCommand`).
    Extension,
    /// A prompt template.
    Prompt,
    /// A skill (`skill:<name>`).
    Skill,
    /// A harness built-in that Demi runs itself (`/compact`, `/model`, ...).
    Builtin,
}

/// What the Demi input should do when a command is submitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommandAction {
    /// Send the original slash prompt to the harness (extension, skill, template).
    Prompt,
    Compact,
    Model,
    Thinking,
    Name,
    Session,
    Export,
    Copy,
    /// Owner-selected, exact live projection; never a harness prompt.
    NativePanel,
    /// Requires the harness's own interactive screen.
    AttachOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentCommand {
    /// Pi's invocation name, without the leading `/`; duplicate names retain
    /// the exact `name:1`, `name:2` spelling returned by `get_commands`.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub source: CommandSource,
    pub action: CommandAction,
}
impl AgentCommand {
    /// A native offer may only overlay one exact, extension-owned Pi invocation.
    pub fn unique_extension(commands: &[Self], invocation: &str) -> bool {
        let mut matches = commands.iter().filter(|c| c.name == invocation);
        matches
            .next()
            .is_some_and(|c| c.source == CommandSource::Extension)
            && matches.next().is_none()
    }
}

/// `agents.compact`: ask the harness to compact the session now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompactParams {
    pub id: AgentId,
    /// Extra instructions for the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Match the conversation that the owner addressed before touching its writer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_generation: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompactResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_before: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_tokens_after: Option<u64>,
}

/// `agents.configure`: switch the running session's model and/or thinking
/// level. Absent fields are left alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConfigureParams {
    pub id: AgentId,
    /// `provider/id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// Match the conversation that the owner addressed before touching its writer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_generation: Option<u32>,
}

/// The session's model and thinking level after `agents.configure` (the
/// harness may clamp the level to the model).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConfigureResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub provider: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// The live target session's resolved model scope, not its available catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScopedModels {
    pub models: Vec<ModelInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelScopeQuery {
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelScopeReply {
    pub token: String,
    /// Missing when the installed Pi API cannot report scoped models.
    pub scope: Option<ScopedModels>,
}

/// `agents.models` result: what `agents.configure` can pick from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelsResult {
    pub models: Vec<ModelInfo>,
    /// Thinking levels the current model accepts.
    pub thinking_levels: Vec<String>,
    /// Current model, if Pi has one selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
}

/// `agents.control` actions which are safe to drive through Pi RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum AgentControl {
    SessionStats,
    GetSessionName,
    SetSessionName { name: String },
    ExportHtml { output_path: Option<String> },
    CopyAssistantText,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentControlParams {
    pub id: AgentId,
    pub action: AgentControl,
    /// Conversation observed by the owner for `SetSessionName` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_generation: Option<u32>,
}

/// Normalized session token totals from Pi's `get_session_stats` response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionTokens {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_messages: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<SessionTokens>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<SessionContext>,
}

/// A typed result from one of the RPC-backed Pi input commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum AgentControlResult {
    SessionStats(Box<SessionStats>),
    SessionName { name: Option<String> },
    Exported { path: String },
    AssistantText { text: Option<String> },
}
