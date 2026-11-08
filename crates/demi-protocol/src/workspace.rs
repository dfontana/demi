//! Workspace operation parameters (DESIGN §5, §9).

use crate::ids::AgentId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Identifies the agent whose isolated workspace is being inspected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceParams {
    pub id: AgentId,
}

/// Edits a stale workspace held that jj had never recorded, kept by
/// `jj workspace update-stale` in a separate commit (M3-02).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KeptEdits {
    /// Short commit id (a change id may be divergent).
    pub commit: String,
    /// The unsaved files: the commit's diff from the old working copy.
    pub files: Vec<String>,
}

/// `workspaces.forget` success. Nullable fields are always emitted, including
/// when no edits or cache warning were found (protocol 4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ForgetWorkspaceResult {
    pub path: std::path::PathBuf,
    pub directory_deleted: bool,
    pub kept_edits: Option<KeptEdits>,
    pub cache_warning: Option<String>,
}

/// Forgets a workspace, optionally deleting its Demi-created directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ForgetWorkspaceParams {
    pub id: AgentId,
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub delete_dir: bool,
}
