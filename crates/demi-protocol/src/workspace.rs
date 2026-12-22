//! Workspace operation parameters.

use crate::authority::ProjectAuthority;
use crate::ids::{AgentId, WorkspaceId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Callers must first verify the target created the workspace. Cleanup
/// responsibility and the original checkout for review need not coincide:
/// a workspace-free project lead can own cleanup of its direct implementation.
/// A deeper fork or a child of a managed lead isn't a new review root.
pub fn is_original_implementation(
    creator: &AgentId,
    workspace_lead: Option<&AgentId>,
    workspace_free_parent: Option<&AgentId>,
    project: Option<&ProjectAuthority>,
) -> bool {
    workspace_lead == Some(creator)
        || project.is_some_and(|p| {
            workspace_lead == Some(&p.lead_id) && workspace_free_parent == Some(&p.lead_id)
        })
}

/// Resolve the unlanded review range in a project's registered lead workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReviewTargetParams {
    pub id: AgentId,
    /// For a live viewer or its saved notes, revalidate the same workspace
    /// without selecting a new range. Success returns null.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_workspace: Option<WorkspaceId>,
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
