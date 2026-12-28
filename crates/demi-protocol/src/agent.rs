//! Agent records and spawn requests.

use crate::delivery::TurnStatus;
use crate::event::{QueuedMessage, WidgetPlacement};
use crate::ids::{AgentId, Timestamp, WorkspaceId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HarnessId {
    Pi,
    Claude,
    /// An ACP agent, by its configured name (later milestone).
    Acp(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// A top-level director, with its own conversation and descendants.
    Director,
    Worker,
}

impl Role {
    /// The stable snake_case label used on the wire and in launch identity.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Director => "director",
            Self::Worker => "worker",
        }
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where the harness keeps the session. Harness session files are the truth;
/// Demi only records the reference and passes it on every launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "harness", rename_all = "snake_case")]
pub enum SessionRef {
    Pi {
        session_file: PathBuf,
    },
    Claude {
        session_id: String,
        cwd: PathBuf,
    },
    Acp {
        agent: String,
        session_id: String,
        cwd: PathBuf,
    },
}

/// Why an agent was stopped (not parked for memory, not crashed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum StopReason {
    /// Owner decision: rate-limited agents stop; they are never queued or switched.
    RateLimited {
        #[serde(default, rename = "resetsAt", skip_serializing_if = "Option::is_none")]
        resets_at: Option<Timestamp>,
    },
    User,
}

/// Process-level state, owned by demid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Lifecycle {
    Queued,
    Starting,
    Running,
    /// The harness process exited to free memory; the next send relaunches it.
    /// `auto` records why an idle worker was parked; absent for manual parks.
    Parked {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto: Option<AutoPark>,
    },
    Stopped(StopReason),
    /// The owner holds the attach lease; demid does not hold the session.
    Attached,
    Exited,
    /// The harness crashed (non-zero exit or signal) or its shim died;
    /// resumes only on request, never automatically. `reason` gives the exit
    /// code or signal and the tail of the harness's stderr.
    Interrupted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Failed {
        message: String,
    },
}

impl Lifecycle {
    pub const fn eligible_for_bulk_resume(&self) -> bool {
        matches!(
            self,
            Self::Interrupted { .. } | Self::Stopped(StopReason::RateLimited { .. })
        )
    }

    /// The stable `state` tag used on the wire, without payload details.
    /// For example, every stop reason has the label `stopped`.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Parked { .. } => "parked",
            Self::Stopped(_) => "stopped",
            Self::Attached => "attached",
            Self::Exited => "exited",
            Self::Interrupted { .. } => "interrupted",
            Self::Failed { .. } => "failed",
        }
    }
}

impl std::fmt::Display for Lifecycle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Turn-level state, derived from harness events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Starting,
    Idle,
    Thinking,
    Tool,
    WaitingInput,
    Compacting,
    Retrying,
    RateLimited,
    Error,
}

impl RunStatus {
    /// The `Status` event detail an adapter sends with `Idle` when the owner
    /// interrupted the turn (an aborted settle, not a finished one).
    pub const INTERRUPTED_DETAIL: &str = "interrupted";

    /// The stable snake_case status label used on the wire.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Idle => "idle",
            Self::Thinking => "thinking",
            Self::Tool => "tool",
            Self::WaitingInput => "waiting_input",
            Self::Compacting => "compacting",
            Self::Retrying => "retrying",
            Self::RateLimited => "rate_limited",
            Self::Error => "error",
        }
    }

    /// An active turn whose interruption calls for a resume message.
    /// Starting, error and rate-limited statuses are not mid-turn; a
    /// rate-limit stop can still need continuation based on its lifecycle.
    pub const fn is_mid_turn(&self) -> bool {
        match self {
            Self::Thinking
            | Self::Tool
            | Self::WaitingInput
            | Self::Compacting
            | Self::Retrying => true,
            Self::Starting | Self::Idle | Self::RateLimited | Self::Error => false,
        }
    }

    /// Candidates for Tree interrupt. Compaction isn't an ordinary turn:
    /// leave its native receipt and owner queue to the compaction path.
    pub const fn eligible_for_tree_interrupt(&self) -> bool {
        matches!(
            self,
            Self::Thinking | Self::Tool | Self::WaitingInput | Self::Retrying
        )
    }

    /// Starting or mid-turn for capacity admission and director retirement.
    /// Error and rate-limited statuses do not count. Callers still check
    /// process, lease, codec and native-wait state as appropriate.
    pub const fn is_starting_or_mid_turn(&self) -> bool {
        matches!(self, Self::Starting) || self.is_mid_turn()
    }

    /// The agent is producing a turn: thinking, running a tool, compacting
    /// or retrying. Unlike mid-turn, a question it is waiting on does not count.
    pub const fn is_working(&self) -> bool {
        matches!(
            self,
            Self::Thinking | Self::Tool | Self::Compacting | Self::Retrying
        )
    }

    /// Idle or rate-limited, for new-turn and post-record settlement guards.
    /// Error is deliberately excluded; this is not the inverse of mid-turn.
    /// Codec, request and pending-prompt checks remain with the caller.
    pub const fn is_settled(&self) -> bool {
        matches!(self, Self::Idle | Self::RateLimited)
    }
}

impl std::fmt::Display for RunStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<u64>,
    pub window: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f32>,
}

/// Cumulative token and cost totals for a session. Richer than ACP's
/// `UsageUpdate`, which has no cache counters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageSnapshot {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceReq {
    /// An independent linked jj workspace; `base` defaults to `trunk()` or the parent snapshot.
    Isolated {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
    },
    /// Share the caller's managed workspace, or use an unmanaged checkout if allowed.
    Shared,
    Join {
        workspace_id: WorkspaceId,
    },
}

/// MCP server selection. Resolution: dispatch, then the
/// caller's selection, then config, then `Inherit` (owner, default J).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "names", rename_all = "snake_case")]
pub enum McpSel {
    Names(Vec<String>),
    Inherit,
    None,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SpawnSpec {
    /// `None` starts an idle agent (e.g. the director).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub role: Role,
    /// Filled by demid from the caller's `hello` identity; request fields cannot override it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<AgentId>,
    /// Source of the initial task, derived by demid from the caller identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<crate::meta::Origin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// Optional Pi `--tools` selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<String>,
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceReq>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpSel>,
    /// Non-secret extra environment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<Limits>,
    /// Refuse dispatch instead of queueing when capacity is unavailable.
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub no_queue: bool,
}

/// Persisted reason and timestamp for an automatic idle park.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AutoPark {
    pub idle_minutes: u32,
    pub at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LastActivity {
    pub at: Timestamp,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Diffstat {
    pub files: u32,
    pub added: u32,
    pub removed: u32,
}

/// A verified disposition of one eligible project lead reply. Only `Complete`
/// supplies positive completion evidence. Never infer one from idle or Done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ReportOutcome {
    Complete,
    Chat,
    Blocked,
    Missing,
}

impl ReportOutcome {
    fn header(self) -> Option<&'static str> {
        match self {
            Self::Complete => Some("Outcome: complete"),
            Self::Chat => Some("Outcome: chat"),
            Self::Blocked => Some("Outcome: blocked"),
            Self::Missing => None,
        }
    }

    /// Remove only the marker already verified for this exact assistant
    /// source. Unlike settlement text, streamed transcript chunks may omit
    /// the separator between two adjacent text blocks. Never use for parsing.
    pub fn verified_display_body(self, text: &str) -> Option<&str> {
        let tail = text.strip_prefix(self.header()?)?;
        let tail = tail.strip_prefix('\r').unwrap_or(tail);
        let body = tail.strip_prefix('\n').unwrap_or(tail);
        (!body.trim().is_empty()).then_some(body)
    }

    /// Parse the exact first line of a *witnessed* terminal reply, never prose
    /// in general. Keep the original text when the envelope is malformed.
    pub fn parse(text: &str) -> (Self, &str) {
        let Some((line, body)) = text
            .split_once('\n')
            .filter(|(_, body)| !body.trim().is_empty())
        else {
            return (Self::Missing, text);
        };
        let header = line.strip_suffix('\r').unwrap_or(line);
        [Self::Complete, Self::Chat, Self::Blocked]
            .into_iter()
            .find(|outcome| outcome.header() == Some(header))
            .map_or((Self::Missing, text), |outcome| (outcome, body))
    }
}

/// A historical turn settlement for this row's producer, not current activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettledTurnSummary {
    /// The agent's settled turns, counted from 1.
    pub turn: u32,
    pub status: TurnStatus,
    /// Absent for legacy results and runs without verified report evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_outcome: Option<ReportOutcome>,
}

/// Read-only guidance for one exact visible descendant. This snapshot does
/// not confirm integration, reserve authority, or promise removal will pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CleanupPlan {
    pub agent_id: AgentId,
    pub workspace: CleanupWorkspace,
    pub next: CleanupNext,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum CleanupWorkspace {
    Unmanaged,
    Joined,
    Created,
    Unknown,
}

/// The first observed concern or the applicable removal shape if none was
/// observed. Blockers are coarse: no unrelated agent or workspace details.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum CleanupNext {
    ProjectHold,
    SettleWriter,
    RemoveChildren,
    AskLeadOrOwner,
    ReviewWorkspace,
    Refresh,
    RemoveKeep,
    PreserveThenRemoveForget,
}

/// One row of the agent tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentRow {
    pub id: AgentId,
    /// Owner-only current conversation fence on a director.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<crate::conversation::Conversation>,
    pub name: String,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<AgentId>,
    /// Current branch coordination, present only for a verified project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_authority: Option<crate::authority::ProjectAuthority>,
    /// Present only for lightweight leads. This is a rename fence, not the
    /// branch's coordination epoch or an authority grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lightweight_name_revision: Option<u64>,
    /// Owner view of the immutable canonical source on a bound lightweight
    /// lead. Historical intent, not current verification or a workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_repository: Option<String>,
    pub depth: u8,
    pub harness: HarnessId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Thinking level the next launch passes (dispatch, or the last accepted configure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<WorkspaceId>,
    /// Agent whose isolated dispatch created this workspace, not the last user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_creator: Option<AgentId>,
    /// Original project lead whose handoff accounts for this workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_project_lead: Option<AgentId>,
    /// Dispatch-time base commit used for the live workspace diff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_base: Option<String>,
    pub lifecycle: Lifecycle,
    pub status: RunStatus,
    /// Owner-only metadata for the latest recorded settlement, of any status.
    /// Not proof of task completion, delivery, or workspace integration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_settled_turn: Option<SettledTurnSummary>,
    /// Owner Inbox only. Not counted in the agent's open harness requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_handoff: Option<crate::project::BlockedHandoff>,
    /// Owner-only headless launch eligible for terminal file transfer.
    /// Missing or zero must never arm a file drop or clipboard image read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_writer: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageSnapshot>,
    pub open_requests: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<LastActivity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diffstat: Option<Diffstat>,
    /// The jj workspace name of the agent's Demi workspace (`demi-scout`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jj_workspace: Option<String>,
    /// The workspace's working copy is stale: its commit was rewritten from
    /// another workspace. Reconcile it there before retrying.
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub workspace_stale: bool,
    /// The live harness's extension status entries (Pi `setStatus`), by key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extension_status: BTreeMap<String, String>,
    /// The live harness's extension widgets (Pi `setWidget`), by key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widgets: Vec<ExtensionWidget>,
    /// Messages waiting in the live harness's queue, in run order; each text
    /// is a preview (first line, capped), not the full message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued: Vec<QueuedMessage>,
    /// Messages a stop took out of the capacity queue that senders were told
    /// are queued: Demi delivers them with the agent's next send or resume.
    #[serde(default, skip_serializing_if = "crate::is_default")]
    pub held: u32,
    /// Owner-only fence for a recoverable batch on a dormant lightweight lead.
    /// Not an authority grant or a receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_recovery: Option<String>,
    /// Owner-only handle for explicitly checking the latest committed recovery
    /// after reconnect. Contains no text and is not a current authority grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_held_recovery: Option<crate::project::ProjectRecoverHeldParams>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionWidget {
    pub key: String,
    pub lines: Vec<String>,
    pub placement: WidgetPlacement,
}
