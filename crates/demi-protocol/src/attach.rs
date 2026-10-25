//! Attach lease API. Detaching the terminal does NOT release the writer lease.

use crate::ids::{AgentId, Timestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachBeginParams {
    pub id: AgentId,
    /// Interrupt the current turn (including open dialogs). Otherwise wait.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachEndParams {
    pub id: AgentId,
    pub lease_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LeaseState {
    Releasing,
    Attached,
    Resuming,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachStatus {
    pub lease_id: String,
    pub state: LeaseState,
    pub zmx_session: String,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// Execute this command with inherited terminal stdio, after suspending the UI.
/// Apply `env`, and explicitly remove EVERY key in `unsetEnv`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachResult {
    pub lease_id: String,
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub unset_env: Vec<String>,
    pub zmx_session: String,
}

/// Written by the thin Pi bridge; sessionFile comes from Pi's session manager.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionTraceRecord {
    pub event: TraceEvent,
    pub at: Timestamp,
    pub session_file: Option<PathBuf>,
    pub previous_session_file: Option<PathBuf>,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TraceEvent {
    SessionStart,
    SessionShutdown,
}
