//! Daemon API: JSON-RPC 2.0 over `<runtime>/demid.sock`,
//! LF-delimited. The first call on every connection is `hello`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent::AgentRow;
use crate::control::ModelScopeQuery;
use crate::delivery::BridgeClaim;
use crate::event::{EventEnvelope, TranscriptEntry};
use crate::ids::{AgentId, Cursor, RequestId};
use crate::interaction::{InteractionRequest, InteractionResponse};
use crate::meta::Origin;

pub mod method;

/// An empty parameter or success object (`{}`), never JSON null.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Tui,
    /// Modern TUI, recognized before registration. Older daemons must reject
    /// this kind instead of registering it for native desktop delivery.
    TerminalTui,
    Cli,
    /// `demi-bridge` inside a Pi process Demi launched (M2-03).
    Bridge,
    /// `demi mcp` serving a Claude director (M4).
    Mcp,
}

/// The first call on every connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    pub client: ClientKind,
    pub protocol_version: u32,
    /// Opt-in launch fence, present only in a panel-capable headless bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_launch: Option<u32>,
    /// This bridge decodes typed project coordination claims.
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub bridge_coordination: bool,
    /// The calling agent (`DEMI_AGENT_ID`), sent by the bridge, `demi mcp`,
    /// or an inherited `demi` CLI so demid can attribute calls.
    /// Absent for human clients without a Demi agent environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentId>,
    /// Legacy TUI field, accepted for wire compatibility only. Modern clients
    /// never send it and demid does not use or store it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_environment: Option<DesktopEnvironment>,
}

/// Legacy desktop notifier environment; ignored by current daemons.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DesktopEnvironment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dbus_session_bus_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wayland_display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xdg_runtime_dir: Option<String>,
}

/// Notification channels controlled by `[notify]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct NotificationSettings {
    pub desktop: bool,
    pub bell: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            desktop: true,
            bell: true,
        }
    }
}

/// Opt-in hello capability requesting input ticks in the owner TUI's presence.
pub const TUI_SETTLED_INPUT_CAPABILITY: &str = "tui.settled-input.v1";
/// Only clients that negotiated OSC 99 o=unfocused may use this optional feed.
/// A v1 client would render every alert regardless of terminal focus.
pub const TUI_ALERTS_CAPABILITY: &str = "tui.alerts.v2";
/// Bound each plain-text payload independently of terminal escape encoding.
pub const TUI_ALERT_TEXT_BYTES: usize = 256;
/// Discard alert data buffered longer than this; never replay it on reconnect.
pub const TUI_ALERT_TTL_MS: u64 = 1_000;

/// Require an explicit opt-in at subscription too: v1 sent an empty object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "onlyWhen", rename_all = "snake_case", deny_unknown_fields)]
pub enum TuiAlertsSubscribeParams {
    Unfocused {},
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TuiAlert {
    pub title: String,
    pub body: String,
    /// Same-host CLOCK_MONOTONIC milliseconds when the daemon offered it.
    pub offered_monotonic_ms: u64,
}

impl TuiAlert {
    /// One line of plain text; strip terminal control and directional format
    /// characters before allowing it to cross a presentation boundary.
    pub fn plain_text(input: &str, max_bytes: usize) -> String {
        let max_bytes = max_bytes.min(TUI_ALERT_TEXT_BYTES);
        input[..input.floor_char_boundary(max_bytes)]
            .chars()
            .filter(|c| !c.is_control() && !matches!(c,
                '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}'))
            .collect()
    }

    pub fn is_fresh(&self, now_ms: u64) -> bool {
        now_ms
            .checked_sub(self.offered_monotonic_ms)
            .is_some_and(|age| age < TUI_ALERT_TTL_MS)
    }
}
/// The owner client may require the actor's narrower Tree eligibility checks.
/// Check support before sending: older daemons tolerate unknown fields.
pub const TREE_ELIGIBILITY_CAPABILITY: &str = "agents.tree-eligibility.v1";
/// Owner-only idle Park and promptless Unpark, separate from guarded r/x/c.
pub const TREE_PARK_CAPABILITY: &str = "agents.tree-park.v1";

/// Legacy selection reports are accepted for compatibility but ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TuiPresenceParams {
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_agent_id: Option<AgentId>,
}

/// Current clients report only ntfy input on the live event feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum TuiPresence {
    Desktop(TuiPresenceParams),
    Input { settled_input: TuiSettledInput },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TuiSettledInput {
    /// Same-host CLOCK_MONOTONIC milliseconds at the last deliberate terminal
    /// input, not at send time. None clears attention; never carry input text.
    pub last_input_monotonic_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DaemonInfo {
    pub daemon_version: String,
    pub protocol_version: u32,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub notification_settings: NotificationSettings,
}

/// A JSON-RPC request; without `id` it is a notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RpcRequest {
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// Positive evidence about the effect of this request, not about earlier
/// calls or the current state of the target. Absence is not a refusal proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NoEffect {
    /// The intended operation was not dispatched.
    NotAttempted,
    /// The operation was explicitly rejected with no effect.
    Refused,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_effect: Option<NoEffect>,
}

impl RpcError {
    pub const PARSE: i64 = -32700;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    /// Generic operation error, including refusals and uncertain outcomes.
    /// The code alone does not establish that no effect occurred.
    pub const REFUSED: i64 = 1;
    /// `hello` was missing or the protocol versions differ.
    pub const VERSION: i64 = 2;
    /// `attach.release` found no active lease to cancel.
    pub const ATTACH_NO_ACTIVE_LEASE: i64 = 3;
    /// The attach handoff has settled and can no longer be cancelled.
    pub const ATTACH_TOO_LATE: i64 = 4;
    /// A harness still owns the session lock, so release cannot proceed.
    pub const ATTACH_SESSION_LOCKED: i64 = 5;
    /// The zmx session still exists, so release cannot proceed.
    pub const ATTACH_ZMX_SESSION_LIVE: i64 = 6;
    /// The actor declined a guarded Tree operation before taking any action.
    pub const NOT_ELIGIBLE: i64 = 7;
    /// This attach.begin was refused before admission or lease changes.
    /// It says nothing about an earlier lease or an unproved writer.
    pub const ATTACH_NOT_ADMITTED: i64 = 8;
    /// An agent's Send was refused at the live compaction/owner-drain gate.
    /// No part of that message was submitted or queued.
    pub const SEND_BLOCKED_BY_COMPACTION: i64 = 9;

    pub fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError {
            code,
            message: message.into(),
            no_effect: None,
        }
    }

    /// Explicit evidence takes precedence. Only codes with their own proof
    /// can establish no effect without the optional field.
    pub fn no_effect(&self) -> Option<NoEffect> {
        self.no_effect.or(match self.code {
            Self::INVALID_PARAMS | Self::METHOD_NOT_FOUND | Self::VERSION => {
                Some(NoEffect::NotAttempted)
            }
            Self::NOT_ELIGIBLE | Self::ATTACH_NOT_ADMITTED | Self::SEND_BLOCKED_BY_COMPACTION => {
                Some(NoEffect::Refused)
            }
            _ => None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

macro_rules! notifications {
    ($($(#[$doc:meta])* $constant:ident: $wire:literal => $variant:ident $(($payload:ty))?),* $(,)?) => {
        /// Server push on a subscription or a live bridge connection.
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(tag = "method", content = "params")]
        #[allow(clippy::large_enum_variant, reason = "keep frequently emitted agent rows inline")]
        pub enum Notification {
            $($(#[$doc])* #[serde(rename = $wire)] $variant $(($payload))?,)*
        }
        /// Wire names from the same declarations as the notification union.
        pub mod notification {
            $(pub const $constant: &str = $wire;)*
            /// For catalogue checks (the `codegen` feature, which tests enable).
            #[cfg(feature = "codegen")]
            pub const ALL: &[&str] = &[$($constant,)*];
        }
    };
}

notifications! {
    EVENT: "event" => Event(EventEnvelope),
    /// An agent row changed (or appeared).
    ROW: "row" => Row(AgentRow),
    /// The agent was removed.
    ROW_REMOVED: "row_removed" => RowRemoved(IdParams),
    /// This agent's events after the `since` cursor no longer exist (logs
    /// pruned): fetch `transcript.get` again. Later events still follow.
    RESYNC: "resync" => Resync(IdParams),
    /// The subscriber fell too far behind and this subscription ended:
    /// subscribe again `since` the last cursor seen.
    LAGGED: "lagged" => Lagged,
    /// A typed delivery or request reservation for the bridge's own agent,
    /// pushed only to its live identity-bound bridge connection.
    BRIDGE_CLAIM: "bridge.claim" => BridgeClaim(BridgeClaim),
    /// Read the live Pi scope on this bridge connection, without changing it.
    BRIDGE_MODEL_SCOPE: "bridge.modelScope" => BridgeModelScope(ModelScopeQuery),
    BRIDGE_PANEL: "bridge.panel" => BridgePanel(crate::panel::BridgePanelCall),
    /// Best-effort delivery to a single live OSC 99 subscriber only.
    TUI_ALERT: "tui.alert" => TuiAlert(TuiAlert),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SendMode {
    /// Steer when busy, start a turn when idle.
    #[default]
    Auto,
    Steer,
    FollowUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    /// End the harness process to free memory; the next send relaunches it.
    Park,
    /// Signal the process group; the agent stays stopped until resumed.
    Kill,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IdParams {
    pub id: AgentId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InterruptParams {
    pub id: AgentId,
    /// Conversation observed by the owner, checked in actor mailbox order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_generation: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResumeParams {
    pub id: AgentId,
    /// Opt-in from a targeted owner CLI/TUI action, never resume-all.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repair: bool,
    /// Caller can display a review instead of treating every receipt as a launch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub review_writer: bool,
    /// Explicit owner decision for the exact writer returned by a previous review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_writer_stopped: Option<WriterReview>,
}

/// Only owner clients can request or submit an exact prior-boot review.
pub const WRITER_REVIEW_CAPABILITY: &str = "writerReview.v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WriterReview {
    pub launch: u32,
    /// Opaque correlation value, not authority to resume.
    pub token: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResumeResult {
    /// No writer has been launched or repaired when a review is returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer_review: Option<WriterReview>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recovered_after_reboot: bool,
}

/// Owner-only opt-in on the existing resume, interrupt and compact RPCs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EligibleParams<T> {
    #[serde(flatten)]
    pub target: T,
    #[serde(default)]
    pub require_eligible: bool,
}

/// `agents.resolve`: an agent by exact name, else by a unique id prefix
/// (case-insensitive). Names are unique; a prefix matching several agents is
/// refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolveParams {
    pub agent: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SendParams {
    pub id: AgentId,
    /// Optional owner-draft fence, checked by the actor after prior mailbox commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_generation: Option<u32>,
    pub text: String,
    #[serde(default)]
    pub mode: SendMode,
    /// Filled by demid from the connection's hello identity; a caller-supplied
    /// value is ignored. Human clients without an agent identity are `human`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

pub const DEFAULT_SEND_READY_MS: u64 = 5_000;
pub const MAX_SEND_READY_MS: u64 = 10_000;

/// Observe one exact identity-bound Send target. Carries no message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SendReadyParams {
    pub id: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Advisory only; not a reservation or evidence of a previous Send's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SendReadiness {
    Ready,
    TimedOut,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StopParams {
    pub id: AgentId,
    pub mode: StopMode,
    /// Conversation observed by the owner, checked in actor mailbox order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_generation: Option<u32>,
}

/// `requests.list`: open requests, all of them by default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RequestsListParams {
    /// Only this agent's requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentId>,
    /// With `agentId`, also its descendants' requests (a director's or
    /// parent's `inbox`, M2-07).
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub subtree: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RespondParams {
    pub request_id: RequestId,
    pub response: InteractionResponse,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeParams {
    /// `None` subscribes to every agent, including ones spawned later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<AgentId>>,
    /// Replay each agent's events after this cursor first (typically the
    /// cursor `transcript.get` returned).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub since: BTreeMap<AgentId, Cursor>,
}

/// Start a separate, named director root. The optional task initializes the
/// new conversation; it is not a subscription or a parent relationship.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectorCreateParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Owner-only selection keys returned by `director.repos`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repo_keys: Vec<String>,
}

/// A selectable, verified local repository association (not a placement).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorRepo {
    pub key: String,
    pub repo_root: String,
    pub workspace_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SpawnResult {
    pub id: AgentId,
    pub name: String,
}

/// `agents.interrupt`: the cleared queue in run order, not an abort outcome.
/// Clients give the text back to the owner.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InterruptResult {
    pub cleared: Vec<String>,
    /// The native clear succeeded, but some entries could not be attributed.
    /// Return the safe subset and tell the caller about the omission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_queue_warning: Option<String>,
    /// Tree interruption can return the native texts even when it could not
    /// also take the held compaction tail back from the registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_queue_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptResult {
    pub entries: Vec<TranscriptEntry>,
    /// The last event folded into `entries`; subscribe `since` it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

/// The outcome of a promptless owner wake; startup does not attest future liveness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnparkResult {
    Started,
    Queued,
}

/// What a `send` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// Handed to the running harness.
    Sent,
    /// The harness was relaunched first (it was parked, stopped or
    /// interrupted).
    Relaunched,
    /// A relaunch and its prompt are durably waiting for capacity.
    Queued,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentDetail {
    pub row: AgentRow,
    pub requests: Vec<InteractionRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStatus {
    pub agents: u32,
    pub running: u32,
    pub pid: u32,
    pub uptime_ms: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rpc_error_evidence_is_optional_and_round_trips() {
        let plain = json!({"code": RpcError::REFUSED, "message": "agent task ended"});
        let mut error: RpcError = serde_json::from_value(plain.clone()).unwrap();
        assert_eq!(error.no_effect(), None);
        assert_eq!(serde_json::to_value(&error).unwrap(), plain);

        for (evidence, name) in [
            (NoEffect::NotAttempted, "not_attempted"),
            (NoEffect::Refused, "refused"),
        ] {
            error.no_effect = Some(evidence);
            let wire = serde_json::to_value(&error).unwrap();
            assert_eq!(
                wire,
                json!({"code": RpcError::REFUSED,
                "message": "agent task ended", "noEffect": name})
            );
            let decoded: RpcError = serde_json::from_value(wire).unwrap();
            assert_eq!(decoded, error);
            assert_eq!(decoded.no_effect(), Some(evidence));
        }
    }

    #[test]
    fn only_codes_with_no_effect_proof_supply_implicit_evidence() {
        for (code, evidence) in [
            (RpcError::INVALID_PARAMS, Some(NoEffect::NotAttempted)),
            (RpcError::METHOD_NOT_FOUND, Some(NoEffect::NotAttempted)),
            (RpcError::VERSION, Some(NoEffect::NotAttempted)),
            (RpcError::NOT_ELIGIBLE, Some(NoEffect::Refused)),
            (RpcError::ATTACH_NOT_ADMITTED, Some(NoEffect::Refused)),
            (
                RpcError::SEND_BLOCKED_BY_COMPACTION,
                Some(NoEffect::Refused),
            ),
            (RpcError::REFUSED, None),
            (RpcError::ATTACH_NO_ACTIVE_LEASE, None),
            (RpcError::ATTACH_TOO_LATE, None),
            (RpcError::ATTACH_SESSION_LOCKED, None),
            (RpcError::ATTACH_ZMX_SESSION_LIVE, None),
            (RpcError::PARSE, None),
        ] {
            let error = RpcError::new(code, "same message for all codes");
            assert_eq!(error.no_effect, None);
            assert_eq!(error.no_effect(), evidence, "code {code}");
        }
        let mut error = RpcError::new(RpcError::INVALID_PARAMS, "explicit evidence wins");
        error.no_effect = Some(NoEffect::Refused);
        assert_eq!(error.no_effect(), Some(NoEffect::Refused));
    }
}
