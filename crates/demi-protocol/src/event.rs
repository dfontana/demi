//! Live events and transcript entries (DESIGN §7).

use crate::acp::SessionUpdate;
use crate::agent::{RunStatus, UsageSnapshot};
use crate::ids::{AgentId, Cursor, RequestId, Timestamp};
use crate::interaction::{CloseOutcome, InteractionRequest};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One normalized event from an agent. Content is ACP; the rest is state ACP
/// has no stable type for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AgentEvent {
    /// Message and thought chunks, tool calls, plans, commands, notices,
    /// compaction and ACP usage.
    Update(SessionUpdate),
    Status {
        status: RunStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    Usage(UsageSnapshot),
    /// A Pi `setWidget` block; `None` clears it.
    Widget {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lines: Option<Vec<String>>,
    },
    /// A Pi `setStatus` entry; `None` clears it.
    StatusLine {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    InteractionOpen(InteractionRequest),
    InteractionClose {
        request_id: RequestId,
        outcome: CloseOutcome,
    },
    /// The display transcript was extended (or, with `reset`, replaced) from
    /// a harness snapshot at this point, not by updates: fetch
    /// `transcript.get` again.
    Hydrated {
        reset: bool,
    },
    /// An undecodable or unknown harness record, kept for the debug pane.
    Raw(serde_json::Value),
}

/// An event as delivered to clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EventEnvelope {
    pub agent_id: AgentId,
    pub cursor: Cursor,
    pub at: Timestamp,
    pub event: AgentEvent,
}

/// One coalesced transcript entry: a whole message, the final state of a tool
/// call, a plan, a notice or a compaction. The renderer draws only these.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptEntry {
    pub at: Timestamp,
    pub update: SessionUpdate,
}
