//! Workspace operation parameters (DESIGN §5, §9).

use crate::ids::AgentId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
