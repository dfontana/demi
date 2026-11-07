//! Agent records and spawn requests (DESIGN §5, §6).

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
    /// The single global director (owner, default D).
    Director,
    Worker,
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

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<u64>,
    pub window: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_at: Option<u64>,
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

impl UsageSnapshot {
    /// Share of input tokens served from cache, if any input was sent.
    pub fn cache_hit_ratio(&self) -> Option<f64> {
        let total = self.input + self.cache_read + self.cache_write;
        (total > 0).then(|| self.cache_read as f64 / total as f64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceReq {
    /// A new colocated jj workspace; `base` defaults to `trunk()`, or a frozen parent when nested.
    Isolated {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
    },
    /// Run in the existing checkout (read-only work, default H).
    Shared,
    Join {
        workspace_id: WorkspaceId,
    },
}

/// MCP server selection (DESIGN §10). Resolution: dispatch, then the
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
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

/// One row of the agent tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentRow {
    pub id: AgentId,
    pub name: String,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<AgentId>,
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
    pub lifecycle: Lifecycle,
    pub status: RunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageSnapshot>,
    pub open_requests: u32,
    pub subagents_running: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<LastActivity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diffstat: Option<Diffstat>,
    /// The jj workspace name of the agent's Demi workspace (`demi-scout`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jj_workspace: Option<String>,
    /// The workspace's working copy is stale: its commit was rewritten from
    /// another workspace. Demi updates it before the agent's next turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub workspace_stale: bool,
    /// What the last stale update did, e.g. the commit that kept unsaved
    /// edits; cleared at the next check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_notice: Option<String>,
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
    #[serde(default, skip_serializing_if = "is_zero")]
    pub held: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionWidget {
    pub key: String,
    pub lines: Vec<String>,
    pub placement: WidgetPlacement,
}
