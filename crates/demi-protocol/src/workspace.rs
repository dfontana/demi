//! Workspace operation parameters (DESIGN §5, §9).

use crate::ids::{AgentId, WorkspaceId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Verify an explicit review tip in a project lead's registered workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReviewTargetParams {
    pub id: AgentId,
    pub tip: String,
}

/// Read-only verification result, not a publication or an active review record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReviewTarget {
    pub workspace_id: WorkspaceId,
    pub cwd: std::path::PathBuf,
    pub base: String,
    pub tip: String,
}

/// Successful `workspaces.forget`; cache cleanup may have its own warning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ForgetWorkspaceResult {
    pub path: std::path::PathBuf,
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
