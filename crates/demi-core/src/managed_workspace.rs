//! Narrow trusted-native jj coordination records. Paths and leases are provenance,
//! not OS confinement, cross-process locks, or permission for recursive deletion.
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::native_policy::NativeTaskContext;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryIdentity {
    pub device: u64,
    pub inode: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedRepository {
    pub root: PathBuf,
    /// Canonical shared `.jj/repo`, distinct from a workspace or task identity.
    pub store: PathBuf,
    pub identity: DirectoryIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceState {
    Creating,
    Ready,
    Collected,
    Forgotten,
    Unknown,
    Refused,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedWorkspace {
    pub id: String,
    pub repository: ManagedRepository,
    pub name: String,
    pub path: PathBuf,
    /// Dedicated private parent; cleanup NEVER recursively deletes this path.
    pub owned_parent: PathBuf,
    pub identity: Option<DirectoryIdentity>,
    pub parent_identity: Option<DirectoryIdentity>,
    pub origin: NativeTaskContext,
    pub base_commit: String,
    pub head_commit: Option<String>,
    /// Once declared, never reset or rewritten, including on interruption.
    pub result_commit: Option<String>,
    /// Collector's exact run/epoch/attempt, distinct from creation ownership.
    pub result_origin: Option<NativeTaskContext>,
    pub conflicts: Option<bool>,
    /// Worker-supplied validation evidence, not harness-verified test success.
    pub validation: Option<String>,
    pub state: WorkspaceState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WorkspaceAction {
    Create {
        workspace: Box<ManagedWorkspace>,
    },
    Collect {
        workspace_id: String,
        validation: String,
    },
    Integrate {
        workspace_id: String,
        target_id: String,
        expected_target_commit: String,
    },
    Cleanup {
        workspace_id: String,
    },
}
impl WorkspaceAction {
    pub fn workspace_id(&self) -> &str {
        match self {
            Self::Create { workspace } => &workspace.id,
            Self::Collect { workspace_id, .. }
            | Self::Integrate { workspace_id, .. }
            | Self::Cleanup { workspace_id } => workspace_id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceOperation {
    pub invocation_id: String,
    pub origin: NativeTaskContext,
    pub repository: ManagedRepository,
    pub action: WorkspaceAction,
    /// intent, observed, refused, or unknown. Unknown is NEVER auto-replayed.
    pub state: String,
    pub observations: Vec<serde_json::Value>,
}

/// Opaque single-winner lease. The adapter must join all subprocesses before
/// recording its observation. Dropping it does not release/replay an intent.
pub struct WorkspaceLease {
    pub(crate) operation: WorkspaceOperation,
    pub(crate) identity: std::sync::Arc<()>,
}
impl WorkspaceLease {
    pub fn operation(&self) -> &WorkspaceOperation {
        &self.operation
    }
}

pub fn valid_commit(commit: &str) -> bool {
    // jj Git stores currently use full 40-byte hex IDs. Native backends may use
    // 64. No revset, abbreviated ID, moving @, or change ID is accepted here.
    matches!(commit.len(), 40 | 64) && commit.bytes().all(|b| b.is_ascii_hexdigit())
}
