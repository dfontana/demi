//! Workspace operation parameters (DESIGN §5, §9).

use crate::ids::AgentId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

fn is_false(value: &bool) -> bool {
    !value
}

/// Identifies the agent whose isolated workspace is being inspected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceParams {
    pub id: AgentId,
}

/// Forgets a workspace, optionally deleting its Demi-created directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ForgetWorkspaceParams {
    pub id: AgentId,
    #[serde(default, skip_serializing_if = "is_false")]
    pub delete_dir: bool,
}
