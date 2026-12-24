//! Worker results: `agents.wait`,
//! `agents.result`, and the bridge claim notification.

use crate::agent::{SessionRef, UsageSnapshot};
use crate::ids::{AgentId, DeliveryId, Timestamp};
use crate::meta::ProjectResultProvenance;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A result's text is capped at this many bytes (on a UTF-8 boundary) unless
/// `agents.result` asks for `full`.
pub const RESULT_TEXT_CAP: usize = 16 * 1024;

/// The longest `agents.wait` (120 s).
pub const MAX_WAIT_MS: u64 = 120_000;

/// An owner-prompted turn's [`Delivery::owner_prompt`] excerpt keeps at most
/// this many characters of the owner's message (then `…`).
pub const OWNER_PROMPT_EXCERPT_CHARS: usize = 200;

/// The excerpt of an owner's message that marks a turn owner-prompted:
/// whitespace runs collapse to one space, and text past
/// [`OWNER_PROMPT_EXCERPT_CHARS`] characters is cut and ends `…`.
pub fn owner_prompt_excerpt(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(OWNER_PROMPT_EXCERPT_CHARS) {
        Some((end, _)) => format!("{}…", &flat[..end]),
        None => flat,
    }
}

/// How a worker's turn settled; the `status` of an `<agent-result>` block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    /// The turn ended normally.
    Done,
    /// The turn ended with a harness or provider error.
    Error,
    /// The turn was interrupted on request (`agents.interrupt`, park, kill).
    Aborted,
    /// The agent stopped rate-limited (M2-13).
    RateLimited,
    /// The harness process died mid-turn (lifecycle `interrupted`).
    Interrupted,
}

impl TurnStatus {
    /// The stable snake_case label used on the wire and in result envelopes.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Error => "error",
            Self::Aborted => "aborted",
            Self::RateLimited => "rate_limited",
            Self::Interrupted => "interrupted",
        }
    }
}

impl std::fmt::Display for TurnStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `agents.wait`: block for covered results, a queued steer, or timeout.
/// A result returned here is claimed and not pushed again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WaitParams {
    /// Workers to wait for; absent means the caller's descendants (or the
    /// whole tree for a human caller).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<AgentId>>,
    /// At most [`MAX_WAIT_MS`] (120000), which is also the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Also return for a queued steer from another Demi agent. Ignored for
    /// owner callers. Result filters do not restrict who can wake this wait.
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub wake_on_steer: bool,
}

/// `agents.wait` result; deliveries can be empty on a steer or timeout.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WaitResult {
    pub deliveries: Vec<Delivery>,
    /// The results rendered as `<agent-result>` envelopes by demi-protocol.
    pub rendered_results: String,
    /// The wait returned early because the owner's message is queued for the
    /// caller; it arrives when this call returns. Respond, then wait again.
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub owner_message: bool,
    /// A steer from another Demi agent is queued for the caller. This is not
    /// confirmation of delivery. An owner steer takes priority over this flag.
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub agent_message: bool,
    /// Display-only evidence that the claim came from one live direct project
    /// lead, or one exact nested child settlement on its frozen direct edge.
    /// For a nested result, `rootId` is the parent worker and `leadId` the child.
    /// Absent for steer returns, mixed claims and legacy rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_result: Option<ProjectResultProvenance>,
}

/// `agents.result`: the agent's last settled turn. Returns `AgentResult`, or
/// null when no turn has settled yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResultParams {
    pub id: AgentId,
    /// The whole final text instead of the first [`RESULT_TEXT_CAP`] bytes.
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub full: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentResult {
    /// The final live assistant message in this agent's normalized transcript.
    /// Absent on older or uncorrelated turns. Never match by text alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<String>,
    pub id: AgentId,
    pub name: String,
    /// The agent's settled turns, counted from 1.
    pub turn: u32,
    pub status: TurnStatus,
    /// The turn's final assistant text.
    pub text: String,
    /// `text` was cut at [`RESULT_TEXT_CAP`] bytes.
    pub truncated: bool,
    /// The harness's error message for an `error` or `rate_limited` turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageSnapshot>,
    /// The harness session holding the full transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionRef>,
    /// The owner (a human client) prompted or steered this turn: an excerpt
    /// of their latest message in it ([`owner_prompt_excerpt`]). Absent for a
    /// turn only agents and Demi prompted, or one typed inside an attached Pi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_prompt: Option<String>,
    pub settled_at: Timestamp,
}

/// One settled turn projected with its current route. Rendered to the parent as
/// `<agent-result id="<workerId>" name="<workerName>" turn="<turn>" status="<status>">`,
/// plus `prompted_by="owner" prompt="<excerpt>"` for an owner-prompted turn,
/// then the text on its own lines and `</agent-result>`.
/// Delivery is at least once: a parent can see the same `id` and `turn` twice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    pub id: DeliveryId,
    pub worker_id: AgentId,
    pub worker_name: String,
    /// Current destination; null for a turn available only to the owner.
    pub parent_id: Option<AgentId>,
    pub turn: u32,
    pub status: TurnStatus,
    /// Capped at [`RESULT_TEXT_CAP`] bytes; `agents.result` with `full` has
    /// the rest.
    pub text: String,
    pub truncated: bool,
    /// The harness's error message for an `error` or `rate_limited` turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageSnapshot>,
    /// The owner (a human client) prompted or steered this turn: an excerpt
    /// of their latest message in it ([`owner_prompt_excerpt`]). Absent for a
    /// turn only agents and Demi prompted, or one typed inside an attached Pi.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_prompt: Option<String>,
    pub settled_at: Timestamp,
}

/// The kind of typed reservation sent in a bridge claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BridgeClaimKind {
    Deliveries,
    Requests,
    Handback,
    OwnerDecision,
}

/// The one bridge notification envelope. `text` is rendered by Rust from the
/// typed reservation and `token` is scoped to the live bridge connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BridgeClaim {
    pub kind: BridgeClaimKind,
    pub token: String,
    pub text: String,
}

/// `bridge.ack`: accept exactly one claim held by this connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BridgeAckParams {
    pub token: String,
}
