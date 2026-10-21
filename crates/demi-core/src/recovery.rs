//! Explicit same-version recovery choices. Acceptance is never completion.
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryChoice {
    Stop,
    Retry,
    Investigate,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryOperation {
    pub invocation: crate::Invocation,
    pub task_epoch: i64,
    pub task_attempt: i64,
    pub proposal: Option<String>,
    pub observation: Option<String>,
    pub managed_operation: Option<crate::managed_workspace::WorkspaceOperation>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryView {
    pub agent: crate::Agent,
    pub branch_id: String,
    pub operations: Vec<RecoveryOperation>,
    pub warning: String,
}

/// Durable, inert directory preparation. Native callers are trusted; no OS lookup
/// runs on the SQLite worker. This is not a lease-resolution capability.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecoveryDirectoryRequest {
    pub event_id: i64,
    pub expected: crate::conversation::BranchToken,
    pub target: String,
    pub invocation: String,
    pub choice: RecoveryChoice,
    pub source_generation: i64,
    pub requested: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecoveryDirectory {
    pub request: RecoveryDirectoryRequest,
    pub execution: crate::tasks::TaskExecution,
    pub repository: Option<crate::managed_workspace::ManagedRepository>,
}
