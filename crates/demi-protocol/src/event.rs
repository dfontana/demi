//! Live events and transcript entries (DESIGN §7).

use crate::acp::SessionUpdate;
use crate::agent::{RunStatus, UsageSnapshot};
use crate::ids::{AgentId, Cursor, RequestId, Timestamp};
use crate::interaction::{CloseOutcome, InteractionRequest};
use crate::meta::Origin;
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
        #[serde(default)]
        placement: WidgetPlacement,
    },
    /// A Pi `setStatus` entry; `None` clears it.
    StatusLine {
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// The harness's whole pending queue after a change (Pi `queue_update`).
    Queue(Vec<QueuedMessage>),
    InteractionOpen(InteractionRequest),
    InteractionClose {
        request_id: RequestId,
        outcome: CloseOutcome,
    },
    /// The display transcript was extended from a harness snapshot at this
    /// point, not by updates: fetch `transcript.get` again.
    Hydrated,
    /// An undecodable or unknown harness record, kept for the debug pane.
    Raw(serde_json::Value),
}

/// Where an extension widget sits relative to the input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WidgetPlacement {
    #[default]
    AboveEditor,
    BelowEditor,
}

/// A message waiting in the harness's queue for the running turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QueuedMessage {
    pub text: String,
    /// Runs after the whole task (Pi follow-up) rather than after the
    /// current response (steering).
    pub follow_up: bool,
    /// Who queued it, when Demi sent it; Demi's own pushes never return to
    /// the owner's draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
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
