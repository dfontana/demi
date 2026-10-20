//! Conversation paths are not filesystem checkpoints, workers, or jj workspaces.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchToken {
    pub root_id: String,
    pub branch_id: String,
    pub activation_epoch: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationBranch {
    pub id: String,
    pub root_id: String,
    pub parent_branch_id: Option<String>,
    pub fork_message_id: Option<i64>,
    pub foreground_id: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationMode {
    Wait,
    Stop,
    Cancel,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingActivation {
    pub branch_id: String,
    pub mode: ActivationMode,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationView {
    pub token: BranchToken,
    pub branches: Vec<ConversationBranch>,
    pub pending: Option<PendingActivation>,
    /// A completed activation always pauses. Startup also has a session-only pause.
    pub paused: bool,
    pub cursor: crate::client::Cursor,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BranchInput {
    Send { target_id: String, text: String },
    Steer { target_id: String, text: String },
    Resume,
}
