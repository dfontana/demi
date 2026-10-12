use serde::{Deserialize, Serialize};

pub type AgentId = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Idle,
    Ready,
    Running,
    WaitingInput,
    Cancelled,
    NeedsAttention,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub id: AgentId,
    pub parent_id: Option<AgentId>,
    pub root_id: AgentId,
    pub name: String,
    pub state: AgentState,
    pub generation: i64,
}

/// All mutating commands require a caller-supplied idempotency key.
/// Reusing a key with different content must fail, not silently acknowledge it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    CreateRoot {
        name: String,
    },
    Spawn {
        parent_id: AgentId,
        name: String,
        prompt: String,
    },
    Send {
        target_id: AgentId,
        source_id: Option<AgentId>,
        text: String,
    },
    Steer {
        target_id: AgentId,
        text: String,
    },
    Cancel {
        target_id: AgentId,
    },
    /// Explicitly acknowledge that retrying an interrupted provider may duplicate cost.
    Retry {
        target_id: AgentId,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub agent_id: AgentId,
    pub event_id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    pub agent_id: AgentId,
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mail {
    pub id: i64,
    pub target_id: AgentId,
    pub source_id: Option<AgentId>,
    pub kind: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub agent_id: AgentId,
    pub kind: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub agent: Agent,
    pub messages: Vec<Message>,
    /// Pending mail, including child notifications. Notifications do not auto-run a parent.
    pub mailbox: Vec<Mail>,
}

/// Fenced token and frozen context for one provider call. Never hold a DB transaction
/// while using this. Completion must compare both run ID and generation.
#[derive(Debug, Clone)]
pub struct Work {
    pub run_id: String,
    pub agent: Agent,
    pub generation: i64,
    pub messages: Vec<Message>,
    pub mail: Vec<Mail>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub message_id: i64,
    pub agent_id: AgentId,
    pub content: String,
}
