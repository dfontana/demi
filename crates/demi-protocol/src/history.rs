//! Lazy transcript paging and explicit agent removal.

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::daemon::TranscriptResult;
use crate::ids::{AgentId, WorkspaceId};

/// Exclusive boundary in a launch's reduced display transcript. Positions
/// remain stable while entries are appended; they are not event cursors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptPosition {
    pub launch: u32,
    pub index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptParams {
    pub id: AgentId,
    #[serde(default)]
    pub before: Option<TranscriptPosition>,
    /// Latest 200 entries by default; 1..=1000. Results are chronological.
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptPage {
    #[serde(flatten)]
    pub transcript: TranscriptResult,
    /// Pass this as `before` for the preceding page. None means exhausted.
    pub before: Option<TranscriptPosition>,
    /// Missing/pruned launch logs encountered while looking for this page.
    pub unavailable_launches: Vec<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoveWorkspace {
    #[default]
    Keep,
    /// Explicitly forget and delete the Demi-owned workspace. Refused while
    /// any other agent uses it, parked or ended ones included (they could
    /// be resumed there). The owner checks/merges changes first.
    Forget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoveParams {
    pub id: AgentId,
    #[serde(default)]
    pub workspace: RemoveWorkspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemoveResult {
    pub workspace_id: Option<WorkspaceId>,
    pub workspace_path: Option<PathBuf>,
    /// The jj workspace name, for `jj workspace forget` when kept.
    pub jj_workspace: Option<String>,
    /// The workspace is forgotten, by this removal or an earlier forget.
    pub workspace_forgotten: bool,
    /// The forgotten workspace was stale and its unsaved edits were kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_edits: Option<crate::workspace::KeptEdits>,
    /// Unused since a cache delete failure fails the removal instead (the
    /// agent is kept, so a retry finishes the cleanup). Kept for older
    /// clients until the next protocol bump.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_warning: Option<String>,
}
