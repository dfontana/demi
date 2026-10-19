use serde::{Deserialize, Serialize};

pub type AgentId = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Idle,
    Ready,
    Running,
    WaitingInput,
    WaitingChild,
    WaitingApproval,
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
    /// Trusted local owner only. Coding tasks delegate before the root's first provider call.
    SubmitTask {
        root_id: AgentId,
        text: String,
        kind: TaskKind,
        fanout: u8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    General,
    Coding,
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

/// Host-declared effect policy; this is not authority granted to a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    ReadOnly,
    RecipientKeyIdempotent,
    Reconcilable,
    Unsafe,
    ProviderBillable,
}

/// A committed intent is not permission to dispatch until start_invocation wins.
/// Metadata must contain only non-secret identifiers (never request bodies or credentials).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvocationIntent {
    pub id: String,
    pub run_id: String,
    pub agent_id: AgentId,
    pub generation: i64,
    pub class: EffectClass,
    pub version: String,
    pub target: String,
    pub scope: String,
    pub policy: String,
    /// Host-supplied, non-secret fingerprint of the operation's canonical inputs.
    /// This binds retries locally; it is NOT a verified digest or caller authority.
    pub operation_fingerprint: String,
    /// Recipient-recognized key, mandatory for RecipientKeyIdempotent.
    pub recipient_key: Option<String>,
    /// Link to a previous unresolved invocation for an explicit retry.
    pub retry_of: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvocationState {
    Intent,
    Started,
    NotStarted,
    Cancelled,
    Unknown,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invocation {
    /// Stable monotonically increasing inspection cursor.
    pub sequence: i64,
    pub intent: InvocationIntent,
    pub state: InvocationState,
    /// Trusted operator's evidence for resolution; no secrets or effect payloads.
    pub evidence: Option<String>,
    /// Schema-v3 provider metadata. Absent on legacy/scripted invocations.
    pub provider_turn: Option<crate::provider::ProviderTurn>,
    /// Non-content native outcome. Ordinary-native late observations can be
    /// inspected privately without publishing a stale transcript pair.
    pub native_call: Option<NativeCallOutcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeCallOutcome {
    pub call_id: String,
    /// True only when the original call has a durable transcript result pair.
    /// False for an ordinary-native observation retained after a run fence.
    pub published: bool,
    /// `pending`, `output`, or `error`; consult invocation state for ambiguity.
    /// An observed ordinary-native outcome after a fence is NOT a transcript pair.
    pub status: String,
    /// Allowlisted error code, never raw file content.
    pub error: Option<String>,
    /// Trusted owner's closure evidence, separate from effect reconciliation evidence.
    /// For inspection only; never projected into the provider context.
    pub recovery_evidence: Option<String>,
}

/// Only trusted native/operator callers may resolve unknown effects. Not model-facing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    Succeeded,
    Failed,
    NotStarted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub message_id: i64,
    pub agent_id: AgentId,
    pub content: String,
}
