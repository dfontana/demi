//! The registry owns durable coordination and owner receipts in SQLite.
//! Harness session files, not the registry or journal, own model history.

mod boards;
mod chat;
pub(crate) mod conversations;
mod handoffs;
pub(crate) mod lead_replies;
mod lightweight;
pub(crate) use lightweight::opening_digest;
mod live;
mod live_schema;
mod opening;
mod project_mcp;
mod project_updates;
mod result_sources;
mod retired_topics;
mod turn_results;
pub(crate) use boards::BoardError;
pub(crate) use handoffs::PendingHandoff;
pub(crate) use storage::{CacheDeleteIntent, CacheScopeRecord, CacheScopeState};
pub(crate) use turn_results::{PendingResultRoute, RoutePlan};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use demi_protocol::agent::{
    AgentRow, AutoPark, Diffstat, ExtensionWidget, HarnessId, LastActivity, Lifecycle, Role,
    RunStatus, SessionRef, SpawnSpec, StopReason, UsageSnapshot,
};
use demi_protocol::artifact::{ArtifactUnpublishParams, ArtifactUnpublishScope};
use demi_protocol::daemon::StopMode;
use demi_protocol::event::{AgentEvent, QueuedMessage};
use demi_protocol::ids::DeliveryId;
use demi_protocol::ids::{AgentId, RequestId, Timestamp, WorkspaceId};
use demi_protocol::interaction::{CloseOutcome, InteractionRequest, RoutedRequest};
use demi_protocol::meta::Origin;
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::util::{Result, ctx, now};

const SCHEMA_VERSION: &str = "2";

fn supported_schema(version: &str) -> bool {
    matches!(
        version,
        SCHEMA_VERSION
            | authority::SCHEMA_VERSION
            | lightweight::SCHEMA_VERSION
            | lightweight::OPTIONS_SCHEMA_VERSION
            | conversations::SCHEMA_VERSION
            | lightweight::REPOSITORY_SCHEMA_VERSION
            | lightweight::REPOSITORY_ROTATION_SCHEMA_VERSION
            | live_schema::SCHEMA_VERSION
            | project_mcp::VERSION
    )
}

const DDL: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS agents(
  id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, role TEXT NOT NULL, parent_id TEXT,
  depth INTEGER NOT NULL, harness TEXT NOT NULL, model TEXT, cwd TEXT NOT NULL,
  workspace_id TEXT, session_ref TEXT NOT NULL, lifecycle TEXT NOT NULL,
  run_status TEXT NOT NULL, last_status_before_interrupt TEXT, usage TEXT,
  stop_intent TEXT, spec TEXT NOT NULL, created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS panel_intent(
  slot INTEGER PRIMARY KEY CHECK(slot=1), agent_id TEXT NOT NULL,
  launch INTEGER NOT NULL, job TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS admissions(
  seq INTEGER PRIMARY KEY AUTOINCREMENT, agent_id TEXT NOT NULL UNIQUE,
  repo_root TEXT, intent TEXT);
CREATE TABLE IF NOT EXISTS launches(
  agent_id TEXT NOT NULL, n INTEGER NOT NULL, shim_sock TEXT, shim_pid INTEGER,
  child_pid INTEGER, started_at INTEGER NOT NULL, last_seq INTEGER NOT NULL DEFAULT 0,
  exit TEXT, PRIMARY KEY(agent_id, n));
CREATE TABLE IF NOT EXISTS held_prompts(
  agent_id TEXT PRIMARY KEY, prompts TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS workspaces(
  id TEXT PRIMARY KEY, repo_root TEXT NOT NULL, path TEXT NOT NULL, vcs TEXT NOT NULL,
  owned INTEGER NOT NULL, jj_name TEXT NOT NULL, base TEXT NOT NULL, base_commit TEXT,
  colocated INTEGER, state TEXT NOT NULL, created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS workspace_stats(
  workspace_id TEXT PRIMARY KEY, diffstat TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS cache_scopes(
  scope_id TEXT PRIMARY KEY, kind TEXT NOT NULL,
  base_path TEXT NOT NULL, base_dev TEXT NOT NULL, base_ino TEXT NOT NULL,
  root_path TEXT NOT NULL, root_dev TEXT NOT NULL, root_ino TEXT NOT NULL,
  path TEXT NOT NULL, leaf_name TEXT NOT NULL,
  source_root TEXT NOT NULL, source_dev TEXT NOT NULL, source_ino TEXT NOT NULL,
  leaf_dev TEXT, leaf_ino TEXT, generation TEXT, state TEXT NOT NULL, pending_intent TEXT,
  created_at INTEGER NOT NULL,
  CHECK ((leaf_dev IS NULL) = (leaf_ino IS NULL)),
  CHECK ((leaf_dev IS NULL) = (generation IS NULL)),
  CHECK ((state = 'pending-delete') = (pending_intent IS NOT NULL)));
-- Missing placement evidence never grants implicit membership.
CREATE TABLE IF NOT EXISTS workspace_placement(
  workspace_id TEXT PRIMARY KEY, source_root TEXT, creator_id TEXT, project_lead_id TEXT);
CREATE TABLE IF NOT EXISTS attach_leases(
  lease_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS requests(
  id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, launch_n INTEGER NOT NULL,
  native_id TEXT NOT NULL, payload TEXT NOT NULL, state TEXT NOT NULL,
  created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS request_routes(
  request_id TEXT PRIMARY KEY, state TEXT NOT NULL DEFAULT 'pending');
";

fn to_json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).expect("registry values serialize")
}

fn now_epoch_ms() -> i64 {
    now().0 as i64
}

fn from_json<T: DeserializeOwned>(s: &str) -> rusqlite::Result<T> {
    serde_json::from_str(s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn opt_json<T: DeserializeOwned>(s: Option<String>) -> rusqlite::Result<Option<T>> {
    s.map(|s| from_json(&s)).transpose()
}

fn parse_stop_intent(raw: Option<String>) -> rusqlite::Result<Option<StopIntent>> {
    raw.map(|raw| {
        let value: serde_json::Value = from_json(&raw)?;
        if value.is_string() {
            Ok(StopIntent {
                mode: from_json(&raw)?,
                auto_park: None,
            })
        } else {
            from_json(&raw)
        }
    })
    .transpose()
}

/// A persisted stop in progress. Legacy rows store only a serialized
/// `StopMode`; auto-parks add their activity without a schema migration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StopIntent {
    pub mode: StopMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_park: Option<AutoPark>,
}

impl StopIntent {
    /// The lifecycle this stop ends in once its harness has exited.
    pub(crate) fn terminal_lifecycle(&self) -> Lifecycle {
        match self.mode {
            StopMode::Park => Lifecycle::Parked {
                auto: self.auto_park.clone(),
            },
            StopMode::Kill => Lifecycle::Stopped(StopReason::User),
        }
    }
}

/// One agent as stored. `spec` keeps the original request, except that an
/// accepted `agents.configure` updates its model/thinking (the launch selection).
#[derive(Debug, Clone)]
pub struct AgentRecord {
    pub id: AgentId,
    pub name: String,
    pub role: Role,
    pub parent_id: Option<AgentId>,
    pub depth: u8,
    pub harness: HarnessId,
    pub model: Option<String>,
    pub cwd: PathBuf,
    pub workspace_id: Option<WorkspaceId>,
    pub session_ref: SessionRef,
    pub lifecycle: Lifecycle,
    pub run_status: RunStatus,
    pub last_status_before_interrupt: Option<RunStatus>,
    pub usage: Option<UsageSnapshot>,
    /// A park or kill under way (persisted so a restarted daemon finishes it).
    pub(crate) stop_intent: Option<StopIntent>,
    pub spec: SpawnSpec,
    pub created_at: Timestamp,
}

impl AgentRecord {
    /// A primary or peer root: a parentless `Role::Director`.
    pub(crate) fn is_root_director(&self) -> bool {
        self.role == Role::Director && self.parent_id.is_none()
    }

    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(AgentRecord {
            id: AgentId(r.get("id")?),
            name: r.get("name")?,
            role: from_json(&r.get::<_, String>("role")?)?,
            parent_id: r.get::<_, Option<String>>("parent_id")?.map(AgentId),
            depth: r.get("depth")?,
            harness: from_json(&r.get::<_, String>("harness")?)?,
            model: r.get("model")?,
            cwd: PathBuf::from(r.get::<_, String>("cwd")?),
            workspace_id: r.get::<_, Option<String>>("workspace_id")?.map(WorkspaceId),
            session_ref: from_json(&r.get::<_, String>("session_ref")?)?,
            lifecycle: from_json(&r.get::<_, String>("lifecycle")?)?,
            run_status: from_json(&r.get::<_, String>("run_status")?)?,
            last_status_before_interrupt: opt_json(r.get("last_status_before_interrupt")?)?,
            usage: opt_json(r.get("usage")?)?,
            stop_intent: parse_stop_intent(r.get("stop_intent")?)?,
            spec: from_json(&r.get::<_, String>("spec")?)?,
            created_at: Timestamp(r.get::<_, i64>("created_at")? as u64),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LaunchRecord {
    pub n: u32,
    pub last_seq: u64,
    pub exit: Option<serde_json::Value>,
}

impl LaunchRecord {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            n: r.get(0)?,
            last_seq: r.get::<_, i64>(1)? as u64,
            exit: opt_json(r.get(2)?)?,
        })
    }
}

/// Why a `with_tx` body failed: SQL (reported like `with`) or a refusal kept
/// as written. Either rolls the transaction back.
#[derive(Debug)]
pub(crate) enum TxError {
    Sql(rusqlite::Error),
    Refused(String),
}

impl From<rusqlite::Error> for TxError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

impl From<String> for TxError {
    fn from(message: String) -> Self {
        Self::Refused(message)
    }
}

impl From<&str> for TxError {
    fn from(message: &str) -> Self {
        Self::Refused(message.into())
    }
}

/// A rejection from a chat/lead attention write explicitly checked before
/// any writes, or an SQL error without an effect guarantee (including commit).
#[derive(Debug, thiserror::Error)]
pub(crate) enum ChatWriteError {
    #[error("{0}")]
    Refused(String),
    #[error("registry: {0}")]
    Sql(#[from] rusqlite::Error),
}

// These states are registry-only plain SQL text, not protocol/serde enums.
// Keep the legacy values and query predicates: invalid rows excluded by a
// state filter are not read or globally scanned for validation.
macro_rules! sql_state {
    ($name:ident, $column:literal, { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const fn as_str(&self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
                Ok(ToSqlOutput::Borrowed(ValueRef::Text(self.as_str().as_bytes())))
            }
        }

        impl FromSql for $name {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                match value.as_str()? {
                    $($text => Ok(Self::$variant),)+
                    invalid => Err(FromSqlError::Other(Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("invalid {} {invalid:?}; expected {}", $column, [$($text),+].join(", ")),
                    )))),
                }
            }
        }
    };
}

mod authority;
mod storage;

pub(crate) use authority::{ReturnNote, Transfer};

sql_state!(RequestState, "requests.state", {
    Open => "open",
    Answering => "answering",
    Answered => "answered",
    Cancelled => "cancelled",
    Expired => "expired",
});
sql_state!(RouteState, "request_routes.state", {
    Pending => "pending",
    Delivered => "delivered",
});
sql_state!(DeliveryState, "result_routes.state", {
    Pending => "pending",
    Delivered => "delivered",
    Claimed => "claimed",
    Suppressed => "suppressed",
});
sql_state!(WorkspaceState, "workspaces.state", {
    // Intent persisted before `jj workspace add`.
    Creating => "creating",
    Active => "active",
    Failed => "failed",
    Forgotten => "forgotten",
});

impl WorkspaceState {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// A row's state column; a decoding error names the row (`kind id`).
fn state_col<T: FromSql>(r: &Row, kind: &str, column_name: &str) -> rusqlite::Result<T> {
    let id: String = r.get("id")?;
    let column = r.as_ref().column_index("state")?;
    let value = r.get_ref(column)?;
    T::column_result(value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            value.data_type(),
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{kind} {id} {column_name}: {error}"),
            )),
        )
    })
}

impl From<CloseOutcome> for RequestState {
    fn from(outcome: CloseOutcome) -> Self {
        match outcome {
            CloseOutcome::Answered => Self::Answered,
            CloseOutcome::Cancelled => Self::Cancelled,
            CloseOutcome::Expired => Self::Expired,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceRecord {
    pub id: WorkspaceId,
    /// Canonical owning store root (not necessarily the source workspace).
    pub repo_root: PathBuf,
    /// Concrete path of the Demi-managed workspace.
    pub path: PathBuf,
    pub jj_name: String,
    /// The dispatch-time base request, retained for display/audit.
    pub base: String,
    /// Exact commit resolved before admission. New plans always have this,
    /// even while their workspace is still queued/creating.
    pub base_commit: Option<String>,
    pub colocated: Option<bool>,
    /// The exact source workspace from which this workspace was forked.
    /// Legacy records have no source root and cannot be silently re-planned.
    pub source_root: Option<PathBuf>,
    /// The isolated agent that created this workspace. Join authority is
    /// derived from the caller's persisted ancestry, never from cwd.
    pub creator_id: Option<AgentId>,
    /// Immutable lead of the project lineage. Nested independent workspaces
    /// inherit this id even if the tree is later reparented.
    pub project_lead_id: Option<AgentId>,
    /// True only after Demi's `jj workspace add` succeeded.
    pub owned: bool,
    pub state: WorkspaceState,
}

impl WorkspaceRecord {
    /// Placement rows pin the canonical owner. Pre-placement rows could record
    /// a linked source instead. A missing legacy endpoint still needs a stable
    /// cache-only gate; JJ operations separately require the exact store.
    pub(crate) fn repo_key(&self) -> PathBuf {
        if self.source_root.is_none() {
            crate::workspace::Jj::owning_root(&self.repo_root)
                .unwrap_or_else(|_| self.repo_root.clone())
        } else {
            self.repo_root.clone()
        }
    }
}

impl From<&WorkspaceRecord> for crate::workspace::Plan {
    fn from(ws: &WorkspaceRecord) -> Self {
        Self {
            repo: ws.repo_root.clone(),
            path: ws.path.clone(),
            name: ws.jj_name.clone(),
        }
    }
}

pub struct Registry {
    conn: Mutex<Connection>,
    pub(crate) coordination: crate::authority::Coordinator,
    removing: Mutex<HashSet<AgentId>>,
    /// What each harness process last reported: shown in rows, never
    /// persisted or inherited.
    live: Mutex<HashMap<AgentId, Live>>,
    /// Workspace staleness (M3-02) as Demi last observed it: in memory only.
    /// After a restart the check before each turn finds it again.
    stale: Mutex<HashSet<WorkspaceId>>,
}

pub(crate) struct Removal<'a> {
    registry: &'a Registry,
    id: &'a AgentId,
}

impl Drop for Removal<'_> {
    fn drop(&mut self) {
        self.registry.removing.lock().unwrap().remove(self.id);
    }
}

/// Characters of each queued message a row carries (its first line).
const QUEUED_PREVIEW: usize = 240;

/// Both native and compaction rows show the same bounded first line.
/// Envelope syntax alone must not relabel an owner's paste as agent mail.
fn queue_preview(text: &str, origin: Option<Origin>) -> String {
    let display;
    let text = if matches!(origin, Some(Origin::Agent | Origin::Director))
        && let Some((name, body)) = demi_protocol::envelope::parse_agent_message(text)
    {
        display = format!("from {name}: {body}");
        display.as_str()
    } else {
        text
    };
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(QUEUED_PREVIEW)
        .collect()
}

/// One harness process's display state. The model/thinking report outlives
/// the process (a parked row shows what it last ran); extension UI and the
/// queue end with it.
#[derive(Debug, Clone, Default)]
struct Live {
    reported: Option<Reported>,
    status: BTreeMap<String, String>,
    widgets: BTreeMap<String, ExtensionWidget>,
    queued: Vec<QueuedMessage>,
    /// This writer's active durable suffix; not present in Pi yet.
    compaction_queue: Vec<QueuedMessage>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reported {
    pub model: Option<String>,
    pub thinking: Option<String>,
}

impl Registry {
    /// No implicit upgrade, reset or downgrade. Check the on-disk contract
    /// before changing journal mode or installing any current schema objects.
    pub fn open(path: &Path) -> Result<Registry> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(ctx("state dir"))?;
        }
        let mut conn = Connection::open(path).map_err(ctx("open registry"))?;
        let (fresh, has_meta): (bool, bool) = conn
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema),
                        EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='meta')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(ctx("inspect registry"))?;
        let mut rotation_schema = false;
        if !fresh {
            let version: Option<String> = if has_meta {
                conn.query_row(
                    "SELECT value FROM meta WHERE key = 'schema_version'",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(ctx("read registry schema version"))?
            } else {
                None
            };
            if !version.as_deref().is_some_and(supported_schema) {
                return Err(format!(
                    "incompatible registry schema {} at {} (supported {SCHEMA_VERSION}, {}, {}, {}, {}, {}, {}, {}, {}); \
                     no automatic migration or reset. See docs/guide.md before switching versions",
                    version.as_deref().unwrap_or("unknown"),
                    path.display(),
                    authority::SCHEMA_VERSION,
                    lightweight::SCHEMA_VERSION,
                    lightweight::OPTIONS_SCHEMA_VERSION,
                    conversations::SCHEMA_VERSION,
                    lightweight::REPOSITORY_SCHEMA_VERSION,
                    lightweight::REPOSITORY_ROTATION_SCHEMA_VERSION,
                    live_schema::SCHEMA_VERSION,
                    project_mcp::VERSION,
                ));
            }
            let mcp_active = version.as_deref() == Some(project_mcp::VERSION);
            project_mcp::check_schema(&conn, mcp_active)?;
            // MCP inherits all earlier schema requirements and the v9 rotation flag.
            let version = if mcp_active {
                Some(live_schema::SCHEMA_VERSION)
            } else {
                version.as_deref()
            };
            if matches!(
                version,
                Some(
                    authority::SCHEMA_VERSION
                        | lightweight::SCHEMA_VERSION
                        | lightweight::OPTIONS_SCHEMA_VERSION
                        | conversations::SCHEMA_VERSION
                        | lightweight::REPOSITORY_SCHEMA_VERSION
                        | lightweight::REPOSITORY_ROTATION_SCHEMA_VERSION
                        | live_schema::SCHEMA_VERSION
                )
            ) {
                conn.prepare(
                    "SELECT a.revision, r.receipt, p.lead_id FROM project_authority a
                    CROSS JOIN project_transfers r CROSS JOIN project_private_results p
                    CROSS JOIN project_bridge_offers b CROSS JOIN project_answer_notes n LIMIT 0",
                )
                .map_err(ctx(
                    "incompatible registry: missing project authority ledger",
                ))?;
            }
            if matches!(
                version,
                Some(
                    lightweight::SCHEMA_VERSION
                        | lightweight::OPTIONS_SCHEMA_VERSION
                        | conversations::SCHEMA_VERSION
                        | lightweight::REPOSITORY_SCHEMA_VERSION
                        | lightweight::REPOSITORY_ROTATION_SCHEMA_VERSION
                        | live_schema::SCHEMA_VERSION
                )
            ) {
                conn.prepare("SELECT l.name_revision, cr.lead_id, cr.intent_digest FROM lightweight_leads l CROSS JOIN lightweight_creates cr LIMIT 0")
                    .map_err(ctx("incompatible registry: missing lightweight project ledger"))?;
            }
            if matches!(
                version,
                Some(
                    lightweight::OPTIONS_SCHEMA_VERSION
                        | conversations::SCHEMA_VERSION
                        | lightweight::REPOSITORY_SCHEMA_VERSION
                        | lightweight::REPOSITORY_ROTATION_SCHEMA_VERSION
                        | live_schema::SCHEMA_VERSION
                )
            ) {
                conn.prepare(
                    "SELECT operation_id, model, thinking FROM lightweight_create_options LIMIT 0",
                )
                .map_err(ctx(
                    "incompatible registry: missing project launch options ledger",
                ))?;
            }
            if matches!(
                version,
                Some(
                    lightweight::REPOSITORY_SCHEMA_VERSION
                        | lightweight::REPOSITORY_ROTATION_SCHEMA_VERSION
                        | live_schema::SCHEMA_VERSION
                )
            ) {
                conn.prepare(
                    "SELECT operation_id, requested_source, source, store_root, device, inode
                     FROM lightweight_create_repositories LIMIT 0",
                )
                .map_err(ctx(
                    "incompatible registry: missing project repository ledger",
                ))?;
            }
            // A version marker alone cannot turn a partial ledger into a
            // fresh one. Refuse before creating any dependent views or indexes.
            conn.prepare("SELECT source_root_id, source_parent_id FROM turn_results LIMIT 0")
                .map_err(ctx(
                    "incompatible registry schema: missing turn identity; see docs/guide.md",
                ))?;
            let live_rotation =
                live_schema::check_schema(&conn, version == Some(live_schema::SCHEMA_VERSION))?;
            rotation_schema = live_rotation.unwrap_or(matches!(
                version,
                Some(
                    conversations::SCHEMA_VERSION | lightweight::REPOSITORY_ROTATION_SCHEMA_VERSION
                )
            ));
            conversations::check_schema(&conn, rotation_schema)?;
        }
        conn.execute_batch(
            "PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;",
        )
        .map_err(ctx("pragmas"))?;
        let tx = conn
            .transaction()
            .map_err(ctx("registry schema transaction"))?;
        tx.execute_batch(DDL).map_err(ctx("schema"))?;
        tx.execute_batch(turn_results::DDL)
            .map_err(ctx("turn result schema"))?;
        tx.execute_batch(lead_replies::DDL)
            .map_err(ctx("lead reply schema"))?;
        tx.execute_batch(project_updates::DDL)
            .map_err(ctx("project report schema"))?;
        retired_topics::migrate(&tx, rotation_schema).map_err(ctx("retired topic schema"))?;
        tx.execute_batch(chat::DDL).map_err(ctx("chat schema"))?;
        tx.execute_batch(authority::DDL)
            .map_err(ctx("project authority schema"))?;
        tx.execute_batch(lightweight::DDL)
            .map_err(ctx("lightweight project schema"))?;
        project_mcp::install(&tx).map_err(ctx("project MCP schema"))?;
        live_schema::install(&tx).map_err(ctx("live handoff schema"))?;
        tx.execute_batch(opening::DDL)
            .map_err(ctx("lightweight opening schema"))?;
        tx.execute_batch(boards::DDL).map_err(ctx("board schema"))?;
        tx.execute_batch(boards::REPO_DDL)
            .map_err(ctx("repo board schema"))?;
        if fresh {
            tx.execute(
                "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)",
                [SCHEMA_VERSION],
            )
            .map_err(ctx("meta"))?;
        }
        tx.commit().map_err(ctx("registry schema commit"))?;
        Ok(Registry {
            conn: Mutex::new(conn),
            coordination: Default::default(),
            removing: Mutex::default(),
            live: Mutex::default(),
            stale: Mutex::default(),
        })
    }

    pub(crate) fn panel_intent(&self) -> Result<Option<(AgentId, u32, String)>> {
        self.with(|c| {
            c.query_row(
                "SELECT agent_id,launch,job FROM panel_intent WHERE slot=1",
                [],
                |r| Ok((AgentId(r.get(0)?), r.get(1)?, r.get(2)?)),
            )
            .optional()
        })
    }
    pub(crate) fn begin_panel_intent(
        &self,
        agent: &AgentId,
        launch: u32,
        job: &str,
    ) -> Result<bool> {
        self.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO panel_intent(slot,agent_id,launch,job) VALUES(1,?1,?2,?3)",
                params![agent.0, launch, job],
            )
            .map(|n| n == 1)
        })
    }
    pub(crate) fn finish_panel_intent(
        &self,
        agent: &AgentId,
        launch: u32,
        job: &str,
    ) -> Result<bool> {
        self.with(|c| {
            c.execute(
                "DELETE FROM panel_intent WHERE slot=1 AND agent_id=?1 AND launch=?2 AND job=?3",
                params![agent.0, launch, job],
            )
            .map(|n| n == 1)
        })
    }

    fn exec(&self, sql: &str, params: impl rusqlite::Params) -> Result<()> {
        self.with(|c| c.execute(sql, params).map(drop))
    }

    fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let conn = self.conn.lock().unwrap();
        f(&conn).map_err(|e| format!("registry: {e}"))
    }

    /// Commit only on success; a refusal rolls back and keeps its domain error.
    /// SQL failures use the same registry context as `with`.
    fn with_tx<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> std::result::Result<T, TxError>,
    ) -> Result<T> {
        self.transaction(f).map_err(|error| match error {
            TxError::Sql(e) => format!("registry: {e}"),
            TxError::Refused(message) => message,
        })
    }

    fn transaction<T, E: From<rusqlite::Error>>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    /// The next `w<n>` name; names are never reused.
    pub fn next_name(&self) -> Result<String> {
        self.with(|c| {
            let n: i64 = c
                .query_row("SELECT value FROM meta WHERE key = 'next_name'", [], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
                .and_then(|v| v.parse().ok())
                .unwrap_or(1);
            c.execute(
                "INSERT OR REPLACE INTO meta(key, value) VALUES ('next_name', ?1)",
                [(n + 1).to_string()],
            )?;
            Ok(format!("w{n}"))
        })
    }

    #[cfg(test)]
    pub fn insert_agent(&self, a: &AgentRecord) -> Result<()> {
        self.with(|c| Self::insert_agent_on(c, a))
    }

    #[cfg(test)]
    pub(crate) fn insert_scheduled_agent(
        &self,
        a: &AgentRecord,
        repo: Option<&Path>,
        intent: Option<&crate::admission::LaunchIntent>,
    ) -> Result<()> {
        self.insert_scheduled_agent_with_workspace(a, repo, intent, None, false, (None, &[]))
    }

    pub(crate) fn insert_scheduled_agent_with_workspace(
        &self,
        a: &AgentRecord,
        repo: Option<&Path>,
        intent: Option<&crate::admission::LaunchIntent>,
        workspace: Option<&WorkspaceRecord>,
        primary_director: bool,
        board_stores: (
            Option<&crate::workspace::BoardStore>,
            &[crate::workspace::BoardStore],
        ),
    ) -> Result<()> {
        if primary_director && (a.role != Role::Director || a.parent_id.is_some() || a.depth != 0) {
            return Err(
                "primary identity must be assigned to a parentless depth-zero director".into(),
            );
        }
        let conflict = self.with_tx(|tx| {
            if primary_director && Self::primary_director_on(tx)?.is_some() {
                return Err("the primary director already exists".into());
            }
            // Placement can await external work after resolving its caller.
            // Never commit a new child after that parent was removed.
            if let Some(parent) = &a.parent_id
                && (self.removing.lock().unwrap().contains(parent)
                    || !Self::agent_exists_on(tx, parent)?)
            {
                return Err("dispatch parent is being or has been removed".into());
            }
            // Check the exact unique key in the insertion transaction, before
            // writing any workspace intent. Never resolve an ID prefix here.
            if let Some(id) = tx
                .query_row("SELECT id FROM agents WHERE name=?1", [&a.name], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?
            {
                return Ok(Some(AgentId(id)));
            }
            if let Some(workspace) = workspace {
                Self::insert_workspace_on(tx, workspace)?;
            }
            Self::insert_agent_on(tx, a)?;
            live::inherit_work(tx, a)?;
            Self::plan_repo_board_grant(tx, a, board_stores.0)?;
            if !board_stores.1.is_empty() && !a.is_root_director() {
                return Err(
                    "only a new root director can receive explicit repository grants".into(),
                );
            }
            for store in board_stores.1 {
                Self::grant_director_store(tx, &a.id.0, store)?;
            }
            Self::insert_admission_on(tx, &a.id, repo, intent)?;
            if primary_director {
                tx.execute(
                    "INSERT INTO meta(key, value) VALUES ('primary_director_id', ?1)",
                    [&a.id.0],
                )?;
            }
            Ok(None)
        })?;
        if let Some(id) = conflict {
            return Err(self.name_conflict(a, &id));
        }
        Ok(())
    }

    fn name_conflict(&self, requested: &AgentRecord, id: &AgentId) -> String {
        // Release the transaction before taking the coordination lock. Apply
        // the same tree and held-branch visibility as agents.get, and report
        // only the state tag, never a potentially private failure payload.
        let visible = || -> Result<Option<AgentRecord>> {
            if let Some(caller) = &requested.parent_id
                && (self.tree_root(caller)? != self.tree_root(id)?
                    || !self.coordination.can_read(self, Some(caller), id)?)
            {
                return Ok(None);
            }
            Ok(self.agent(id)?.filter(|a| a.name == requested.name))
        };
        let name = &requested.name;
        match visible() {
            Ok(Some(existing)) => format!(
                "agent name {name:?} is in use by {} ({}); inspect that agent or choose another name",
                existing.id, existing.lifecycle
            ),
            _ => format!("agent name {name:?} is unavailable; choose another name"),
        }
    }

    fn insert_admission_on(
        c: &Connection,
        id: &AgentId,
        repo: Option<&Path>,
        intent: Option<&crate::admission::LaunchIntent>,
    ) -> rusqlite::Result<usize> {
        c.execute(
            "INSERT INTO admissions(agent_id, repo_root, intent) VALUES (?1, ?2, ?3)",
            params![id.0, repo.map(|p| p.to_string_lossy()), intent.map(to_json)],
        )
    }

    fn insert_agent_on(c: &Connection, a: &AgentRecord) -> rusqlite::Result<()> {
        c.execute(
                "INSERT INTO agents(id, name, role, parent_id, depth, harness, model, cwd,
                   workspace_id, session_ref, lifecycle, run_status, last_status_before_interrupt,
                   usage, spec, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)",
                params![
                    a.id.0,
                    a.name,
                    to_json(&a.role),
                    a.parent_id.as_ref().map(|p| &p.0),
                    a.depth,
                    to_json(&a.harness),
                    a.model,
                    a.cwd.to_string_lossy(),
                    a.workspace_id.as_ref().map(|w| &w.0),
                    to_json(&a.session_ref),
                    to_json(&a.lifecycle),
                    to_json(&a.run_status),
                    a.last_status_before_interrupt.as_ref().map(to_json),
                    a.usage.as_ref().map(to_json),
                    to_json(&a.spec),
                    a.created_at.0 as i64,
                ],
            )
            .map(drop)
    }

    /// Apply an explicit configured name to the durable primary director
    /// before actors start. Changing the display/lookup name never replaces a
    /// session, id, or parent link. Without an explicit setting, keep the
    /// persisted identity unchanged.
    pub(crate) fn configure_director_name(&self, name: Option<&str>) -> Result<()> {
        let Some(name) = name else { return Ok(()) };
        self.with_tx(|tx| {
            let primary = Self::primary_director_on(tx)?;
            let conflicting: Option<String> = tx.query_row(
                "SELECT id FROM agents WHERE name = ?1", [name], |r| r.get(0),
            ).optional()?;
            if let Some(id) = conflicting
                && primary.as_ref().is_none_or(|a| a.id.0 != id)
            {
                return Err(format!(
                    "director.name {name:?} is already used by agent {id}; choose another name or remove that agent first",
                )
                .into());
            }
            if let Some(mut director) = primary
                && director.name != name
            {
                director.spec.name = Some(name.to_owned());
                tx.execute(
                    "UPDATE agents SET name = ?1, spec = ?2, updated_at = ?3 WHERE id = ?4",
                    params![name, to_json(&director.spec), now_epoch_ms(), director.id.0],
                )?;
            }
            Ok(())
        })
    }

    /// Atomically retire the primary director, reparent its direct children,
    /// and pin its replacement without deleting either session.
    pub(crate) fn replace_director(
        &self,
        old_id: &AgentId,
        new: &AgentRecord,
        repo: Option<&Path>,
        intent: Option<&crate::admission::LaunchIntent>,
    ) -> Result<Vec<AgentId>> {
        if new.role != Role::Director || new.parent_id.is_some() || new.depth != 0 {
            return Err("replacement must be a parentless depth-zero director".into());
        }
        self.with_tx(|tx| {
            let primary = Self::primary_director_on(tx)?
                .ok_or_else(|| TxError::Refused("there is no primary director to replace".into()))?;
            if primary.id != *old_id {
                return Err(format!(
                    "agent {old_id} is not the primary director; peer directors cannot be replaced with `director.new`"
                ).into());
            }
            if authority::director_has_boundary_on(tx, old_id)? {
                return Err("resolve direct work and wait for in-flight project deliveries before replacing the director".into());
            }
            let mut old = tx.query_row(
                "SELECT * FROM agents WHERE id = ?1",
                [&old_id.0],
                AgentRecord::from_row,
            )?;
            if !old.is_root_director() || old.depth != 0 {
                return Err("primary director is no longer a parentless depth-zero director".into());
            }

            old.name = format!("director-retired-{}", old.id.0.to_ascii_lowercase());
            old.role = Role::Worker;
            old.parent_id = None;
            old.depth = 1;
            old.spec.role = Role::Worker;
            old.spec.name = Some(old.name.clone());
            old.spec.parent_id = None;
            tx.execute(
                "UPDATE agents SET name = ?1, role = ?2, parent_id = NULL, depth = 1,
                   spec = ?3, updated_at = ?4 WHERE id = ?5",
                params![
                    old.name,
                    to_json(&old.role),
                    to_json(&old.spec),
                    now_epoch_ms(),
                    old_id.0,
                ],
            )?;

            let children = {
                let mut statement = tx.prepare("SELECT * FROM agents WHERE parent_id = ?1")?;
                statement
                    .query_map([&old_id.0], AgentRecord::from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            let child_ids: Vec<_> = children.iter().map(|child| child.id.clone()).collect();
            for mut child in children {
                child.parent_id = Some(new.id.clone());
                child.depth = 1;
                child.spec.parent_id = Some(new.id.clone());
                tx.execute(
                    "UPDATE agents SET parent_id = ?1, depth = 1, spec = ?2,
                       updated_at = ?3 WHERE id = ?4",
                    params![new.id.0, to_json(&child.spec), now_epoch_ms(), child.id.0],
                )?;
            }

            for child in &child_ids {
                tx.execute("INSERT INTO project_authority(lead_id,director_id,revision,held)
                    VALUES(?1,?2,1,0) ON CONFLICT(lead_id) DO UPDATE SET
                    director_id=excluded.director_id, revision=project_authority.revision+1",
                    params![child.0,new.id.0])?;
            }
            tx.execute("UPDATE project_transfers SET note_state='unconfirmed',note=NULL
                WHERE director_id=?1 AND note_state='queued'", [&old_id.0])?;
            // An Answer Once relay belongs to the retired destination and
            // authority revision. Preserve its record, but never send it to
            // the replacement or let it block a new transfer indefinitely.
            tx.execute("UPDATE project_answer_notes SET note_state='unconfirmed'
                WHERE director_id=?1 AND note_state='queued'", [&old_id.0])?;

            // Questions the retired director received but nobody answered
            // are still open: offer them to the new director too.
            tx.execute(
                "UPDATE request_routes SET state = ?1
                 WHERE state = ?2 AND request_id IN (
                   SELECT req.id FROM requests req JOIN agents child ON child.id = req.agent_id
                   WHERE req.state = ?3 AND child.parent_id = ?4)",
                params![
                    RouteState::Pending,
                    RouteState::Delivered,
                    RequestState::Open,
                    new.id.0
                ],
            )?;

            // Settled results already exist independently of agent rows.
            // Move their destination in the same transaction as child links.
            tx.execute(
                "UPDATE result_routes SET parent_id = ?1 WHERE parent_id = ?2",
                params![new.id.0, old_id.0],
            )?;
            tx.execute("DELETE FROM admissions WHERE agent_id = ?1", [&old_id.0])?;
            Self::insert_agent_on(tx, new)?;
            Self::insert_admission_on(tx, &new.id, repo, intent)?;
            tx.execute(
                "INSERT INTO meta(key, value) VALUES ('primary_director_id', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [&new.id.0],
            )?;
            Ok(child_ids)
        })
    }

    pub fn agent(&self, id: &AgentId) -> Result<Option<AgentRecord>> {
        self.with(|c| {
            c.query_row(
                "SELECT * FROM agents WHERE id = ?1",
                [&id.0],
                AgentRecord::from_row,
            )
            .optional()
        })
    }

    fn agent_exists_on(c: &Connection, id: &AgentId) -> rusqlite::Result<bool> {
        c.query_row(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE id = ?1)",
            [&id.0],
            |r| r.get(0),
        )
    }

    pub(crate) fn agent_exists(&self, id: &AgentId) -> Result<bool> {
        self.with(|c| Self::agent_exists_on(c, id))
    }

    /// Live subtree checks for RPC reach and default waits share the same
    /// starting edge. Display trees and frozen settlement edges are not proof.
    pub(crate) fn in_subtree(
        &self,
        root: &AgentId,
        target: &AgentId,
        include_root: bool,
    ) -> Result<bool> {
        let row = self.agent(target)?;
        if include_root && root == target {
            return Ok(row.is_some());
        }
        self.has_ancestor(row.and_then(|agent| agent.parent_id), root)
    }

    /// Whether `ancestor` is on the parent chain that starts at `start`
    /// (pass a target's parent: an agent is not its own descendant).
    pub fn has_ancestor(&self, start: Option<AgentId>, ancestor: &AgentId) -> Result<bool> {
        let mut current = start;
        let mut seen = std::collections::HashSet::new();
        while let Some(id) = current {
            if &id == ancestor {
                return Ok(true);
            }
            if !seen.insert(id.clone()) {
                break;
            }
            current = self.agent(&id)?.and_then(|agent| agent.parent_id);
        }
        Ok(false)
    }

    /// Required-row lookup for RPC validation; optional reads keep using `agent`.
    /// Registry errors pass through unchanged, distinct from an absent row.
    pub(crate) fn require_agent(&self, id: &AgentId) -> Result<AgentRecord> {
        self.agent(id)?.ok_or_else(|| format!("unknown agent {id}"))
    }

    fn directors_on(c: &Connection) -> rusqlite::Result<Vec<AgentRecord>> {
        let mut st = c.prepare("SELECT * FROM agents WHERE role = ?1 ORDER BY created_at, id")?;
        st.query_map([to_json(&Role::Director)], AgentRecord::from_row)?
            .collect()
    }

    /// Return the durable primary director, backfilling only the unambiguous
    /// case of exactly one unmarked root director. If several roots
    /// exist without the marker, refuse to guess which one owns primary UX.
    pub(crate) fn primary_director(&self) -> Result<Option<AgentRecord>> {
        self.with_tx(Self::primary_director_on)
    }

    fn primary_director_on(
        c: &Transaction<'_>,
    ) -> std::result::Result<Option<AgentRecord>, TxError> {
        let id: Option<String> = c
            .query_row(
                "SELECT value FROM meta WHERE key = 'primary_director_id'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = id {
            let director = c
                .query_row("SELECT * FROM agents WHERE id = ?1", [&id], AgentRecord::from_row)
                .optional()?
                .ok_or_else(|| {
                    TxError::Refused(format!(
                        "primary director identity {id} has no matching agent; refusing to choose another"
                    ))
                })?;
            if !director.is_root_director() || director.depth != 0 {
                return Err(format!(
                    "primary director identity {id} is not a parentless depth-zero director"
                )
                .into());
            }
            return Ok(Some(director));
        }

        let directors = Self::directors_on(c)?;
        if directors
            .iter()
            .any(|agent| !agent.is_root_director() || agent.depth != 0)
        {
            return Err(
                "director registry contains a non-root director; refusing to select a primary"
                    .into(),
            );
        }
        match directors.as_slice() {
            [] => Ok(None),
            [director] => {
                c.execute(
                    "INSERT INTO meta(key, value) VALUES ('primary_director_id', ?1)",
                    [&director.id.0],
                )?;
                Ok(Some(director.clone()))
            }
            _ => Err(
                "multiple root directors exist without a primary identity; refusing to choose one"
                    .into(),
            ),
        }
    }

    /// `agents.resolve`: the agent named `query`, else the one agent whose
    /// id starts with it (case-insensitive). Names are unique (a column
    /// constraint), so only a prefix can be ambiguous, and that is refused.
    pub(crate) fn resolve_agent(&self, query: &str) -> Result<AgentRecord> {
        Self::resolve_agent_from(query, self.agents()?)
    }

    /// Resolve only among the supplied rows. Server callers use this after
    /// scoping candidates to a tree; an out-of-scope name or id must not make
    /// a visible candidate ambiguous or resolvable.
    pub(crate) fn resolve_agent_from(query: &str, agents: Vec<AgentRecord>) -> Result<AgentRecord> {
        if let Some(named) = agents.iter().find(|a| a.name == query) {
            return Ok(named.clone());
        }
        let prefix = query.to_ascii_uppercase();
        let mut hits: Vec<_> = agents
            .into_iter()
            .filter(|a| a.id.0.to_ascii_uppercase().starts_with(&prefix))
            .collect();
        match hits.len() {
            0 => Err(format!("no agent named {query}")),
            1 => Ok(hits.remove(0)),
            n => Err(format!("{query} matches {n} agents")),
        }
    }

    /// Find the parentless root of `id`, including `id` itself when it has no
    /// parent. Broken links and cycles are registry errors, never a partial
    /// tree result.
    pub fn tree_root(&self, id: &AgentId) -> Result<AgentId> {
        let mut current = id.clone();
        let mut seen = std::collections::HashSet::new();
        loop {
            if !seen.insert(current.clone()) {
                return Err(format!("agent ancestry cycle at {current}"));
            }
            let agent = self
                .agent(&current)?
                .ok_or_else(|| format!("unknown agent {current}"))?;
            match agent.parent_id {
                Some(parent) => current = parent,
                None => return Ok(agent.id),
            }
        }
    }

    /// Validate the painted artifact scope against live registrations, retaining
    /// the registry lock for the effect. The caller must already hold the store
    /// lock: review resource reads also take store before registry.
    pub(crate) fn with_artifact_lineage<T>(
        &self,
        request: &ArtifactUnpublishParams,
        effect: impl FnOnce() -> rusqlite::Result<T>,
    ) -> Result<Option<T>> {
        self.with(|c| {
            let expected_role = match request.scope_kind {
                ArtifactUnpublishScope::General
                    if request.scope == request.creator && request.lineage.len() == 1 =>
                {
                    Role::Director
                }
                ArtifactUnpublishScope::General => return Ok(None),
                ArtifactUnpublishScope::Subtree => Role::Worker,
            };
            if request.lineage.first() != Some(&request.creator)
                || !request.lineage.contains(&request.scope)
            {
                return Ok(None);
            }
            let mut seen = HashSet::new();
            let mut read = c.prepare("SELECT role, parent_id FROM agents WHERE id = ?1")?;
            for (index, id) in request.lineage.iter().enumerate() {
                if !seen.insert(id) {
                    return Ok(None);
                }
                let parent = request.lineage.get(index + 1);
                let registered = read
                    .query_row([&id.0], |row| {
                        Ok((
                            from_json::<Role>(&row.get::<_, String>(0)?)?,
                            row.get::<_, Option<String>>(1)?,
                        ))
                    })
                    .optional()?;
                let Some((role, registered_parent)) = registered else {
                    return Ok(None);
                };
                if registered_parent.as_deref() != parent.map(|p| p.0.as_str()) {
                    return Ok(None);
                }
                // Do not reinterpret an old General confirmation as a worker
                // subtree after replacement leaves the same ID registered.
                if (role == Role::Director && parent.is_some())
                    || (id == &request.scope && role != expected_role)
                {
                    return Ok(None);
                }
            }
            effect().map(Some)
        })
    }

    pub fn agents(&self) -> Result<Vec<AgentRecord>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT * FROM agents ORDER BY created_at, id")?;
            st.query_map([], AgentRecord::from_row)?.collect()
        })
    }

    /// Records a model/thinking selection the harness accepted after launch
    /// (`agents.configure`) as the agent's launch selection, so later
    /// relaunches and attaches pass it instead of the original flags. `None`
    /// leaves that field unchanged.
    pub fn set_launch_selection(
        &self,
        id: &AgentId,
        model: Option<&str>,
        thinking: Option<&str>,
    ) -> Result<()> {
        self.with(|c| {
            let spec: String =
                c.query_row("SELECT spec FROM agents WHERE id = ?1", [&id.0], |r| {
                    r.get(0)
                })?;
            let mut spec: SpawnSpec = from_json(&spec)?;
            if let Some(model) = model {
                spec.model = Some(model.to_owned());
            }
            if let Some(thinking) = thinking {
                spec.thinking = Some(thinking.to_owned());
            }
            c.execute(
                "UPDATE agents SET model = COALESCE(?1, model), spec = ?2, updated_at = ?3
                 WHERE id = ?4",
                params![model, to_json(&spec), now_epoch_ms(), id.0],
            )
            .map(drop)
        })
    }

    fn set(&self, id: &AgentId, column: &str, value: Option<String>) -> Result<()> {
        // `column` is always a literal from this module.
        let sql = format!("UPDATE agents SET {column} = ?1, updated_at = ?2 WHERE id = ?3");
        self.exec(&sql, params![value, now_epoch_ms(), id.0])
    }

    /// Durable FIFO intent and lifecycle change are one transaction. Admitted
    /// rows retain only the writer's repository key, never replayable work.
    /// If `take_held`, the caller already merged the held input into the
    /// launch intent. Consume both in the same transaction, except that
    /// an immediately admitted file opening stays held through its probe.
    pub(crate) fn schedule(
        &self,
        id: &AgentId,
        repo: Option<&Path>,
        intent: Option<&crate::admission::LaunchIntent>,
        take_held: bool,
    ) -> Result<()> {
        let lifecycle = if intent.is_some() {
            Lifecycle::Queued
        } else {
            Lifecycle::Starting
        };
        self.transition_admission(id, &lifecycle, RunStatus::Starting, |tx| {
            tx.execute("DELETE FROM admissions WHERE agent_id = ?1", [&id.0])?;
            if take_held {
                let held = opening::held_on(tx, id)?;
                if intent.is_none() && held.first().is_some_and(|p| p.files.is_some()) {
                    // A new attempt invalidates the old recovery token.
                    Self::set_held_on(tx, id, &held)?;
                } else {
                    tx.execute("DELETE FROM held_prompts WHERE agent_id = ?1", [&id.0])?;
                }
            }
            Self::insert_admission_on(tx, id, repo, intent)
        })
    }

    pub(crate) fn remember_repo(&self, id: &AgentId, repo: &Path) -> Result<()> {
        self.exec("INSERT INTO admissions(agent_id, repo_root) VALUES (?1, ?2) ON CONFLICT(agent_id) DO UPDATE SET repo_root = excluded.repo_root", params![id.0, repo.to_string_lossy()])
    }

    pub(crate) fn admission_repo(&self, id: &AgentId) -> Result<Option<PathBuf>> {
        self.with(|c| {
            c.query_row(
                "SELECT repo_root FROM admissions WHERE agent_id = ?1",
                [&id.0],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map(|p| p.flatten().map(PathBuf::from))
        })
    }

    pub(crate) fn queue(
        &self,
    ) -> Result<Vec<(AgentId, Option<PathBuf>, crate::admission::LaunchIntent)>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT a.agent_id, a.repo_root, a.intent FROM admissions a
                WHERE a.intent IS NOT NULL AND NOT EXISTS (
                    SELECT 1 FROM agents r JOIN lightweight_leads l ON l.lead_id=r.id
                    WHERE r.id=a.agent_id AND r.lifecycle=?1
                ) ORDER BY a.seq",
            )?;
            st.query_map([to_json(&Lifecycle::Starting)], |r| {
                Ok((
                    AgentId(r.get(0)?),
                    r.get::<_, Option<String>>(1)?.map(PathBuf::from),
                    from_json(&r.get::<_, String>(2)?)?,
                ))
            })?
            .collect()
        })
    }

    /// Rewrite a still-queued intent and take any input merged into it.
    /// If already admitted/cancelled, leave held input alone.
    pub(crate) fn set_queued_intent(
        &self,
        id: &AgentId,
        intent: &crate::admission::LaunchIntent,
        take_held: bool,
    ) -> Result<bool> {
        self.with_tx(|tx| {
            let updated = tx.execute(
                "UPDATE admissions SET intent = ?1 WHERE agent_id = ?2 AND intent IS NOT NULL
                 AND NOT EXISTS (SELECT 1 FROM agents r JOIN lightweight_leads l ON l.lead_id=r.id
                     WHERE r.id=?2 AND r.lifecycle=?3)",
                params![to_json(intent), id.0, to_json(&Lifecycle::Starting)],
            )? != 0;
            if updated && take_held {
                tx.execute("DELETE FROM held_prompts WHERE agent_id = ?1", [&id.0])?;
            }
            Ok(updated)
        })
    }

    /// Messages a stopped queued agent still holds (`cancel_queued`).
    pub(crate) fn held_prompts(&self, id: &AgentId) -> Result<Vec<crate::admission::Prompt>> {
        self.with(|c| opening::held_on(c, id))
    }

    /// Replace the held messages; an empty list deletes the row.
    pub(crate) fn set_held_prompts(
        &self,
        id: &AgentId,
        prompts: &[crate::admission::Prompt],
    ) -> Result<()> {
        self.with_tx(|tx| Ok(Self::set_held_on(tx, id, prompts)?))
    }

    pub(crate) fn clear_admission(&self, id: &AgentId, lifecycle: &Lifecycle) -> Result<()> {
        let status = if *lifecycle == Lifecycle::Starting {
            RunStatus::Starting
        } else {
            RunStatus::Idle
        };
        self.transition_admission(id, lifecycle, status, |tx| {
            tx.execute(
                "UPDATE admissions SET intent = NULL WHERE agent_id = ?1",
                [&id.0],
            )
        })
    }

    fn transition_admission(
        &self,
        id: &AgentId,
        lifecycle: &Lifecycle,
        status: RunStatus,
        mutate: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<usize>,
    ) -> Result<()> {
        self.with_tx(|tx| {
            mutate(tx)?;
            tx.execute(
                "UPDATE agents SET lifecycle = ?1, run_status = ?2, updated_at = ?3 WHERE id = ?4",
                params![to_json(lifecycle), to_json(&status), now_epoch_ms(), id.0],
            )?;
            Ok(())
        })
    }

    pub fn set_lifecycle(&self, id: &AgentId, l: &Lifecycle) -> Result<()> {
        self.set(id, "lifecycle", Some(to_json(l)))
    }

    pub fn set_status(&self, id: &AgentId, s: RunStatus) -> Result<()> {
        self.set(id, "run_status", Some(to_json(&s)))
    }

    pub fn set_last_status_before_interrupt(
        &self,
        id: &AgentId,
        s: Option<RunStatus>,
    ) -> Result<()> {
        self.set(id, "last_status_before_interrupt", s.as_ref().map(to_json))
    }

    pub fn set_stop_intent(&self, id: &AgentId, mode: Option<StopMode>) -> Result<()> {
        self.set(
            id,
            "stop_intent",
            mode.map(|mode| {
                to_json(&StopIntent {
                    mode,
                    auto_park: None,
                })
            }),
        )
    }

    pub(crate) fn set_auto_park_intent(&self, id: &AgentId, info: &AutoPark) -> Result<()> {
        self.set(
            id,
            "stop_intent",
            Some(to_json(&StopIntent {
                mode: StopMode::Park,
                auto_park: Some(info.clone()),
            })),
        )
    }

    pub(crate) fn lease(&self, id: &AgentId) -> Result<Option<crate::attach::Lease>> {
        self.with(|c| {
            c.query_row(
                "SELECT payload FROM attach_leases WHERE agent_id = ?1 ORDER BY rowid DESC LIMIT 1",
                [&id.0],
                |r| from_json(&r.get::<_, String>(0)?),
            )
            .optional()
        })
    }

    pub(crate) fn save_lease(&self, id: &AgentId, lease: &crate::attach::Lease) -> Result<()> {
        // Recovery cannot assume an interrupted interactive return was read-only.
        self.save_lease_with_proof(id, lease, false)
    }

    pub(crate) fn save_lease_with_proof(
        &self,
        id: &AgentId,
        lease: &crate::attach::Lease,
        history_unchanged: bool,
    ) -> Result<()> {
        self.with_tx(|tx| {
            if !lease.active() && !history_unchanged {
                live::protect_attach_history(tx, id, &lease.status.lease_id)?;
            }
            tx.execute(
                "INSERT INTO attach_leases(lease_id, agent_id, payload) VALUES (?1, ?2, ?3)
                 ON CONFLICT(lease_id) DO UPDATE SET payload = excluded.payload",
                params![lease.status.lease_id, id.0, to_json(lease)],
            )?;
            if !lease.active() {
                tx.execute("DELETE FROM project_bridge_offers WHERE lease_id=?1", [&lease.status.lease_id])?;
            }
            // Commit ownership and its public lifecycle together before zmx create.
            // A later notice on the same lease doesn't change the lifecycle.
            if lease.status.state == demi_protocol::attach::LeaseState::Attached {
                tx.execute(
                    "UPDATE agents SET lifecycle = ?1, updated_at = ?2 WHERE id = ?3 AND lifecycle != ?1",
                    params![to_json(&Lifecycle::Attached), now_epoch_ms(), id.0],
                )?;
            }
            Ok(())
        })
    }

    fn reported_model(&self, id: &AgentId) -> Option<String> {
        self.live
            .lock()
            .unwrap()
            .get(id)?
            .reported
            .as_ref()?
            .model
            .clone()
    }

    /// Record what the harness says it is using; returns whether it changed.
    pub fn set_reported(&self, id: &AgentId, reported: Reported) -> bool {
        let mut map = self.live.lock().unwrap();
        let live = map.entry(id.clone()).or_default();
        live.reported.replace(reported.clone()) != Some(reported)
    }

    /// Apply an extension status/widget or queue event; returns whether the
    /// row changed.
    pub fn apply_live_event(&self, id: &AgentId, event: &AgentEvent) -> bool {
        let mut map = self.live.lock().unwrap();
        let live = map.entry(id.clone()).or_default();
        match event {
            AgentEvent::StatusLine { key, text } => match text {
                Some(text) => live.status.insert(key.clone(), text.clone()).as_ref() != Some(text),
                None => live.status.remove(key).is_some(),
            },
            AgentEvent::Widget {
                key,
                lines,
                placement,
            } => match lines {
                Some(lines) => {
                    let widget = ExtensionWidget {
                        key: key.clone(),
                        lines: lines.clone(),
                        placement: *placement,
                    };
                    live.widgets.insert(key.clone(), widget.clone()) != Some(widget)
                }
                None => live.widgets.remove(key).is_some(),
            },
            AgentEvent::Queue(queued) => {
                // Rows go to every client on every change; the TUI shows one
                // line each, and dequeue takes the full texts from Pi.
                let queued: Vec<_> = queued
                    .iter()
                    .map(|q| QueuedMessage {
                        text: queue_preview(&q.text, q.origin),
                        ..q.clone()
                    })
                    .collect();
                let changed = live.queued != queued;
                live.queued = queued;
                changed
            }
            _ => false,
        }
    }

    /// Record whether the workspace is stale; returns whether it changed.
    pub fn set_workspace_stale(&self, id: &WorkspaceId, stale: bool) -> bool {
        let mut set = self.stale.lock().unwrap();
        if stale {
            set.insert(id.clone())
        } else {
            set.remove(id)
        }
    }

    /// A trusted steer in this agent's harness queue. Owner priority is
    /// decided from the same snapshot as agent steers. The daemon's
    /// compaction holds are not yet in the harness queue.
    pub(crate) fn wait_steer_origin(&self, id: &AgentId, wake_on_steer: bool) -> Option<Origin> {
        let live = self.live.lock().unwrap();
        let mut agent_steer = None;
        for q in live.get(id)?.queued.iter().filter(|q| !q.follow_up) {
            match q.origin {
                Some(Origin::Human) => return Some(Origin::Human),
                Some(Origin::Agent | Origin::Director) if wake_on_steer => agent_steer = q.origin,
                _ => {}
            }
        }
        agent_steer
    }

    #[cfg(test)]
    pub(crate) fn owner_steer_queued(&self, id: &AgentId) -> bool {
        self.wait_steer_origin(id, false) == Some(Origin::Human)
    }

    pub(crate) fn has_queued_input(&self, id: &AgentId) -> bool {
        self.live
            .lock()
            .unwrap()
            .get(id)
            .is_some_and(|live| !live.queued.is_empty() || !live.compaction_queue.is_empty())
    }

    pub(crate) fn set_live_compaction_queue(
        &self,
        id: &AgentId,
        prompts: &[crate::admission::Prompt],
    ) {
        self.live
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .compaction_queue = prompts
            .iter()
            .map(|prompt| QueuedMessage {
                text: queue_preview(&prompt.text, Some(prompt.origin)),
                follow_up: prompt.mode == demi_protocol::daemon::SendMode::FollowUp,
                origin: Some(prompt.origin),
            })
            .collect();
    }

    /// A new launch reports afresh.
    pub fn clear_live(&self, id: &AgentId) {
        self.live.lock().unwrap().remove(id);
    }

    /// The harness process ended: its extension UI and queue went with it.
    pub fn end_live_process(&self, id: &AgentId) -> bool {
        let mut map = self.live.lock().unwrap();
        let Some(live) = map.get_mut(id) else {
            return false;
        };
        let changed = !live.status.is_empty()
            || !live.widgets.is_empty()
            || !live.queued.is_empty()
            || !live.compaction_queue.is_empty();
        live.status.clear();
        live.widgets.clear();
        live.queued.clear();
        live.compaction_queue.clear();
        changed
    }

    pub fn set_usage(&self, id: &AgentId, u: &UsageSnapshot) -> Result<()> {
        self.set(id, "usage", Some(to_json(u)))
    }

    pub fn insert_launch(&self, id: &AgentId, n: u32) -> Result<()> {
        self.exec(
            "INSERT INTO launches(agent_id, n, started_at) VALUES (?1, ?2, ?3)",
            params![id.0, n, now_epoch_ms()],
        )
    }

    pub fn set_last_seq(&self, id: &AgentId, n: u32, seq: u64) -> Result<()> {
        self.exec(
            "UPDATE launches SET last_seq = ?1 WHERE agent_id = ?2 AND n = ?3 AND last_seq < ?1",
            params![seq as i64, id.0, n],
        )
    }

    pub fn set_launch_exit(&self, id: &AgentId, n: u32, exit: &serde_json::Value) -> Result<()> {
        self.exec(
            "UPDATE launches SET exit = ?1 WHERE agent_id = ?2 AND n = ?3",
            params![exit.to_string(), id.0, n],
        )
    }

    pub fn launches(&self, id: &AgentId) -> Result<Vec<LaunchRecord>> {
        self.with(|c| {
            let mut st =
                c.prepare("SELECT n, last_seq, exit FROM launches WHERE agent_id = ?1 ORDER BY n")?;
            st.query_map([&id.0], LaunchRecord::from_row)?.collect()
        })
    }

    /// Only the current launch is needed at startup, regardless of lifetime history.
    pub fn latest_launch(&self, id: &AgentId) -> Result<Option<LaunchRecord>> {
        self.with(|c| {
            c.query_row(
                "SELECT n, last_seq, exit FROM launches WHERE agent_id = ?1 ORDER BY n DESC LIMIT 1",
                [&id.0],
                LaunchRecord::from_row,
            ).optional()
        })
    }

    /// Metadata-only retention candidates. Do not even stat recent logs.
    pub fn expired_logs(&self, cutoff: Timestamp) -> Result<Vec<(AgentId, u32)>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT l.agent_id, l.n FROM launches l JOIN agents a ON a.id = l.agent_id
                 WHERE COALESCE(1000 * json_extract(l.exit, '$.at'), a.updated_at) <= ?1
                 AND json_extract(a.lifecycle, '$.state') NOT IN ('starting', 'queued', 'running', 'attached')",
            )?;
            st.query_map([cutoff.0 as i64], |r| Ok((AgentId(r.get(0)?), r.get(1)?)))?.collect()
        })
    }

    /// Requests from a dead launch cannot be answered. No log replay needed.
    pub fn expire_requests(&self, id: &AgentId) -> Result<()> {
        self.exec(
            "UPDATE requests SET state = ?1 WHERE agent_id = ?2 AND state IN (?3, ?4)",
            params![
                RequestState::Expired,
                id.0,
                RequestState::Open,
                RequestState::Answering
            ],
        )
    }

    /// Fence child registration and project note claims before checking
    /// children or touching files. A dispatch or claim that already passed
    /// the fence holds the registry transaction, so the checks will see it.
    pub(crate) fn begin_removal<'a>(&'a self, id: &'a AgentId) -> Result<Removal<'a>> {
        if !self.removing.lock().unwrap().insert(id.clone()) {
            return Err("agent removal already in progress".into());
        }
        // Do not hold the removing mutex while reading the registry: claims
        // and child registration take those locks in the opposite order.
        let removal = Removal { registry: self, id };
        if self.pending_project_note(id)?.is_some() {
            return Err(authority::PROJECT_DELIVERY_PENDING.into());
        }
        Ok(removal)
    }

    /// Delete only registry metadata. Harness sessions and workspaces are separate.
    /// The durable primary director is protected here as well as in the daemon
    /// API; callers may only remove a peer root through ordinary removal.
    pub fn remove_agent(&self, id: &AgentId) -> Result<()> {
        self.with_tx(|tx| {
            let agent = tx
                .query_row("SELECT * FROM agents WHERE id = ?1", [&id.0], AgentRecord::from_row)
                .optional()?;
            let primary = Self::primary_director_on(tx)?;
            if primary.as_ref().is_some_and(|director| director.id == *id) {
                return Err("the primary director cannot be removed; use `demi agent director recreate` to preserve its history".into());
            }
            if agent.as_ref().is_some_and(AgentRecord::is_root_director)
                && primary.is_none()
            {
                return Err("the primary director identity is missing; refusing director removal".into());
            }
            // Project creation or an admitted dispatch can race the actor's
            // child check. Never orphan a child or retire its private boundary.
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agents WHERE parent_id=?1)",
                [&id.0],
                |r| r.get::<_, bool>(0),
            )? {
                return Err("the agent still has children; remove them first".into());
            }
            authority::retire_lead_on(tx, id)?;
            tx.execute(
                "DELETE FROM request_routes WHERE request_id IN
                 (SELECT id FROM requests WHERE agent_id = ?1)",
                [&id.0],
            )?;
            for table in [
                "requests",
                "attach_leases",
                "launches",
                "admissions",
                "held_prompts",
                "repo_board_members",
            ] {
                tx.execute(&format!("DELETE FROM {table} WHERE agent_id = ?1"), [&id.0])?;
            }
            tx.execute(
                "DELETE FROM lead_reply_attention WHERE result_id IN
                 (SELECT id FROM turn_results WHERE source_root_id=?1 AND source_root_id=source_parent_id)", [&id.0],
            )?;
            tx.execute("DELETE FROM chat_presentations WHERE agent_id = ?1", [&id.0])?;
            tx.execute("DELETE FROM chat_blocks WHERE agent_id = ?1", [&id.0])?;
            // Routes and lead attention of the removed worker
            // cascade from its results. Other chats' witnessed folds survive.
            tx.execute("DELETE FROM turn_results WHERE worker_id = ?1", [&id.0])?;
            tx.execute(
                "DELETE FROM repo_board_dispatch WHERE child_id=?1 OR director_id=?1",
                [&id.0],
            )?;
            tx.execute("DELETE FROM board_posts WHERE parent_id = ?1", [&id.0])?;
            tx.execute("DELETE FROM board_threads WHERE parent_id = ?1", [&id.0])?;
            tx.execute("DELETE FROM agents WHERE id = ?1", [&id.0])?;
            Ok(())
        })
    }

    fn insert_workspace_on(c: &Connection, w: &WorkspaceRecord) -> rusqlite::Result<()> {
        c.execute(
            "INSERT INTO workspaces(id, repo_root, path, vcs, owned, jj_name, base, base_commit,
                   colocated, state, created_at)
                 VALUES (?1, ?2, ?3, 'jj', 0, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                w.id.0,
                w.repo_root.to_string_lossy(),
                w.path.to_string_lossy(),
                w.jj_name,
                w.base,
                w.base_commit,
                w.colocated,
                w.state,
                now_epoch_ms()
            ],
        )?;
        c.execute(
            "INSERT INTO workspace_placement(workspace_id, source_root, creator_id, project_lead_id)
                 VALUES (?1, ?2, ?3, ?4)",
            params![
                w.id.0,
                w.source_root.as_ref().map(|p| p.to_string_lossy()),
                w.creator_id.as_ref().map(|id| &id.0),
                w.project_lead_id.as_ref().map(|id| &id.0),
            ],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub fn insert_workspace(&self, w: &WorkspaceRecord) -> Result<()> {
        self.with(|c| Self::insert_workspace_on(c, w))
    }

    pub fn set_workspace_created(&self, id: &WorkspaceId, colocated: bool) -> Result<()> {
        self.exec(
            "UPDATE workspaces SET state = ?1, owned = 1, colocated = ?2 WHERE id = ?3",
            params![WorkspaceState::Active, colocated, id.0],
        )
    }

    pub fn set_workspace_state(&self, id: &WorkspaceId, state: WorkspaceState) -> Result<()> {
        self.exec(
            "UPDATE workspaces SET state = ?1 WHERE id = ?2",
            params![state, id.0],
        )
    }

    pub fn set_workspace_diffstat(&self, id: &WorkspaceId, diffstat: &Diffstat) -> Result<()> {
        self.exec(
            "INSERT INTO workspace_stats(workspace_id, diffstat) VALUES (?1, ?2)
                 ON CONFLICT(workspace_id) DO UPDATE SET diffstat = excluded.diffstat",
            params![id.0, to_json(diffstat)],
        )
    }

    pub fn workspace_diffstat(&self, id: &WorkspaceId) -> Result<Option<Diffstat>> {
        self.with(|c| {
            c.query_row(
                "SELECT diffstat FROM workspace_stats WHERE workspace_id = ?1",
                [&id.0],
                |r| from_json(&r.get::<_, String>(0)?),
            )
            .optional()
        })
    }

    pub fn forget_workspace(&self, id: &WorkspaceId) -> Result<()> {
        self.stale.lock().unwrap().remove(id);
        self.with(|c| {
            c.execute(
                "DELETE FROM workspace_stats WHERE workspace_id = ?1",
                [&id.0],
            )?;
            c.execute(
                "UPDATE workspaces SET state = ?1 WHERE id = ?2",
                params![WorkspaceState::Forgotten, id.0],
            )
            .map(drop)
        })
    }

    /// jj names of all of Demi's workspace rows that jj may still know (any
    /// state but forgotten, including rows whose `workspace add` is still
    /// running), in every repository: an occasional needless suffix is
    /// simpler than matching repositories.
    pub fn workspace_jj_names(&self) -> Result<Vec<String>> {
        self.with(|c| {
            let mut q = c.prepare("SELECT id, jj_name, state FROM workspaces WHERE state != ?1")?;
            q.query_map([WorkspaceState::Forgotten], |r| {
                // A corrupt state must not silently reserve (or free) a name.
                state_col::<WorkspaceState>(r, "workspace", "workspaces.state")?;
                r.get("jj_name")
            })?
            .collect()
        })
    }

    pub fn workspace(&self, id: &WorkspaceId) -> Result<Option<WorkspaceRecord>> {
        self.with(|c| {
            c.query_row(
                "SELECT w.id, w.repo_root, w.path, w.jj_name, w.base, w.base_commit,
                        w.colocated, w.state, w.owned, p.source_root, p.creator_id,
                        p.project_lead_id
                 FROM workspaces w LEFT JOIN workspace_placement p ON p.workspace_id = w.id
                 WHERE w.id = ?1",
                [&id.0],
                Self::workspace_from_row,
            )
            .optional()
        })
    }

    pub fn workspaces(&self) -> Result<Vec<WorkspaceRecord>> {
        self.with(|c| {
            let mut q = c.prepare(
                "SELECT w.id, w.repo_root, w.path, w.jj_name, w.base, w.base_commit,
                        w.colocated, w.state, w.owned, p.source_root, p.creator_id,
                        p.project_lead_id
                 FROM workspaces w LEFT JOIN workspace_placement p ON p.workspace_id = w.id",
            )?;
            q.query_map([], Self::workspace_from_row)?.collect()
        })
    }

    fn workspace_from_row(r: &Row) -> rusqlite::Result<WorkspaceRecord> {
        Ok(WorkspaceRecord {
            id: WorkspaceId(r.get(0)?),
            repo_root: PathBuf::from(r.get::<_, String>(1)?),
            path: PathBuf::from(r.get::<_, String>(2)?),
            jj_name: r.get(3)?,
            base: r.get(4)?,
            base_commit: r.get(5)?,
            colocated: r.get(6)?,
            state: state_col::<WorkspaceState>(r, "workspace", "workspaces.state")?,
            owned: r.get(8)?,
            source_root: r.get::<_, Option<String>>(9)?.map(PathBuf::from),
            creator_id: r.get::<_, Option<String>>(10)?.map(AgentId),
            project_lead_id: r.get::<_, Option<String>>(11)?.map(AgentId),
        })
    }

    /// Records an open request; replaying the same request is a no-op.
    /// True only for a newly persisted request, never an existing native ID.
    pub fn open_request(&self, req: &InteractionRequest, launch: u32) -> Result<bool> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO requests(id, agent_id, launch_n, native_id, payload, state, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    req.id.0,
                    req.agent_id.0,
                    launch,
                    req.native_id,
                    to_json(req),
                    RequestState::Open,
                    req.created_at.0 as i64
                ],
            )?;
            // A replay must not rewrite the privacy decision of the original open.
            if inserted == 1 {
                live::tag_request(&tx, req)?;
            }
            // Replayed open events keep their original route state; only a
            // request without a route record gets one pending parent delivery.
            tx.execute(
                "INSERT OR IGNORE INTO request_routes(request_id, state) VALUES (?1, ?2)",
                params![req.id.0, RouteState::Pending],
            )?;
            tx.commit()?;
            Ok(inserted == 1)
        })
    }

    /// Atomically reserves an open request for the first answer. The actor
    /// commits/reverts this intent around its serialized harness write.
    pub fn claim_request_answer(&self, id: &RequestId) -> Result<bool> {
        self.with(|c| {
            c.execute(
                "UPDATE requests SET state = ?1 WHERE id = ?2 AND state = ?3",
                params![RequestState::Answering, id.0, RequestState::Open],
            )
            .map(|changed| changed == 1)
        })
    }

    pub fn finish_request_answer(&self, id: &RequestId, accepted: bool) -> Result<()> {
        self.finish_request_answer_with_outcome(id, accepted, None)
    }

    pub(crate) fn finish_request_answer_with_outcome(
        &self,
        id: &RequestId,
        accepted: bool,
        outcome: Option<&demi_protocol::authority::ConfirmedOutcome>,
    ) -> Result<()> {
        self.with_tx(|tx| {
            let changed = tx.execute(
                "UPDATE requests SET state = ?1 WHERE id = ?2 AND state = ?3",
                params![
                    if accepted {
                        RequestState::Answered
                    } else {
                        RequestState::Open
                    },
                    id.0,
                    RequestState::Answering
                ],
            )?;
            if accepted
                && changed == 1
                && let Some(outcome) = outcome
            {
                authority::record_outcome_on(tx, outcome)?;
            }
            Ok(())
        })
    }

    pub fn close_request(&self, id: &RequestId, outcome: CloseOutcome) -> Result<()> {
        self.exec(
            // A request can be answered just before Pi reports its close.
            // Keep first-answer state and never overwrite a later outcome.
            "UPDATE requests SET state = ?1 WHERE id = ?2 AND state IN (?3, ?4)",
            params![
                RequestState::from(outcome),
                id.0,
                RequestState::Open,
                RequestState::Answering
            ],
        )
    }

    /// A request and its persisted state, including an in-flight answer claim.
    pub fn request(&self, id: &RequestId) -> Result<Option<(InteractionRequest, RequestState)>> {
        self.with(|c| {
            c.query_row(
                "SELECT id, payload, state FROM requests WHERE id = ?1",
                [&id.0],
                |r| {
                    Ok((
                        from_json(&r.get::<_, String>(1)?)?,
                        state_col::<RequestState>(r, "request", "requests.state")?,
                    ))
                },
            )
            .optional()
        })
    }

    pub fn open_requests(&self, agent: Option<&AgentId>) -> Result<Vec<InteractionRequest>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT payload FROM requests WHERE state = ?1 AND (?2 IS NULL OR agent_id = ?2)
                 ORDER BY created_at, id",
            )?;
            st.query_map(params![RequestState::Open, agent.map(|a| &a.0)], |r| {
                from_json(&r.get::<_, String>(0)?)
            })?
            .collect()
        })
    }

    /// Open requests awaiting their one parent push, paired with the direct
    /// parent's id. A human-parented request remains inbox-only.
    pub fn pending_request_routes(&self) -> Result<Vec<(AgentId, RoutedRequest)>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT parent.id, req.payload, worker.name
                 FROM request_routes route
                 JOIN requests req ON req.id = route.request_id
                 JOIN agents worker ON worker.id = req.agent_id
                 JOIN agents parent ON parent.id = worker.parent_id
                 WHERE route.state = ?1 AND req.state = ?2
                 ORDER BY req.created_at, req.id",
            )?;
            st.query_map(params![RouteState::Pending, RequestState::Open], |r| {
                Ok((
                    AgentId(r.get(0)?),
                    RoutedRequest {
                        request: from_json(&r.get::<_, String>(1)?)?,
                        agent_name: r.get(2)?,
                    },
                ))
            })?
            .collect()
        })
    }

    pub fn mark_request_routes_delivered(&self, ids: &[RequestId]) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            for id in ids {
                tx.execute(
                    "UPDATE request_routes SET state = ?1 WHERE request_id = ?2 AND state = ?3",
                    params![RouteState::Delivered, id.0, RouteState::Pending],
                )?;
            }
            tx.commit()
        })
    }

    pub fn row(&self, a: &AgentRecord) -> Result<AgentRow> {
        let open: u32 = self.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM requests WHERE state = ?1 AND agent_id = ?2",
                params![RequestState::Open, a.id.0],
                |r| r.get(0),
            )
        })?;
        let live = self
            .live
            .lock()
            .unwrap()
            .get(&a.id)
            .cloned()
            .unwrap_or_default();
        let reported = live.reported;
        let diffstat = a
            .workspace_id
            .as_ref()
            .map(|id| self.workspace_diffstat(id))
            .transpose()?
            .flatten();
        let ws = a
            .workspace_id
            .as_ref()
            .map(|id| self.workspace(id))
            .transpose()?
            .flatten();
        let stale = a
            .workspace_id
            .as_ref()
            .is_some_and(|id| self.stale.lock().unwrap().contains(id));
        let (name, lightweight_name_revision) = self.lightweight_name(&a.id)?.map_or_else(
            || (a.name.clone(), None),
            |(name, revision)| (name, Some(revision)),
        );
        Ok(AgentRow {
            id: a.id.clone(),
            conversation: None,
            name,
            role: a.role,
            parent_id: a.parent_id.clone(),
            project_authority: self.authority(&a.id)?,
            lightweight_name_revision,
            project_repository: None,
            held_recovery: None,
            last_held_recovery: None,
            depth: a.depth,
            harness: a.harness.clone(),
            model: reported
                .as_ref()
                .and_then(|r| r.model.clone())
                .or_else(|| a.model.clone()),
            thinking: reported
                .and_then(|r| r.thinking)
                .or_else(|| a.spec.thinking.clone()),
            cwd: a.cwd.clone(),
            workspace_id: a.workspace_id.clone(),
            workspace_creator: ws.as_ref().and_then(|w| w.creator_id.clone()),
            workspace_project_lead: ws.as_ref().and_then(|w| w.project_lead_id.clone()),
            workspace_base: ws.as_ref().and_then(|w| w.base_commit.clone()),
            lifecycle: a.lifecycle.clone(),
            status: a.run_status,
            last_settled_turn: None,
            blocked_handoff: None,
            attachment_writer: None,
            usage: a.usage.clone(),
            open_requests: open,
            last_activity: match &a.lifecycle {
                Lifecycle::Parked { auto: Some(info) } => Some(LastActivity {
                    at: info.at,
                    summary: format!("Auto-parked after {}m idle", info.idle_minutes),
                }),
                _ => None,
            },
            diffstat,
            jj_workspace: ws.filter(|w| w.state.is_active()).map(|w| w.jj_name),
            workspace_stale: stale,
            extension_status: live.status,
            widgets: live.widgets.into_values().collect(),
            held: self
                .held_prompts(&a.id)?
                .len()
                .saturating_sub(live.compaction_queue.len()) as u32,
            queued: live
                .queued
                .into_iter()
                .chain(live.compaction_queue)
                .collect(),
        })
    }
}

#[cfg(test)]
#[path = "registry_state_tests.rs"]
mod state_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::test_support::temp_registry;
    use demi_protocol::agent::Role;

    fn record(id: &str, name: &str) -> AgentRecord {
        AgentRecord {
            id: AgentId::from(id),
            name: name.into(),
            role: Role::Worker,
            parent_id: None,
            depth: 1,
            harness: HarnessId::Pi,
            model: None,
            cwd: "/repo".into(),
            workspace_id: None,
            session_ref: SessionRef::Pi {
                session_file: "/s/a.jsonl".into(),
            },
            lifecycle: Lifecycle::Starting,
            run_status: RunStatus::Starting,
            last_status_before_interrupt: None,
            usage: None,
            stop_intent: None,
            spec: SpawnSpec {
                no_queue: false,
                task: Some("t".into()),
                name: None,
                role: Role::Worker,
                parent_id: None,
                origin: None,
                harness: None,
                model: None,
                thinking: None,
                tools: None,
                cwd: "/repo".into(),
                workspace: None,
                mcp: None,
                env: Default::default(),
                limits: None,
            },
            created_at: Timestamp(1),
        }
    }

    #[test]
    fn resolve_prefers_a_name_and_refuses_an_ambiguous_prefix() {
        let (_dir, reg) = temp_registry();
        reg.insert_agent(&record("01AB", "01CD")).unwrap();
        reg.insert_agent(&record("01CD", "w2")).unwrap();
        // A name wins over an id prefix it happens to spell.
        assert_eq!(reg.resolve_agent("01CD").unwrap().id.0, "01AB");
        assert_eq!(reg.resolve_agent("w2").unwrap().id.0, "01CD");
        assert_eq!(reg.resolve_agent("01a").unwrap().id.0, "01AB");
        assert_eq!(reg.resolve_agent("01").unwrap_err(), "01 matches 2 agents");
        assert_eq!(reg.resolve_agent("x").unwrap_err(), "no agent named x");
    }

    #[test]
    fn scoped_resolution_ignores_out_of_scope_names_and_prefix_collisions() {
        let (_dir, reg) = temp_registry();
        let a = record("AB10", "visible");
        let b = record("AB20", "outsider");
        reg.insert_agent(&a).unwrap();
        reg.insert_agent(&b).unwrap();

        assert_eq!(
            Registry::resolve_agent_from("AB", vec![a.clone()])
                .unwrap()
                .id,
            a.id,
            "an out-of-scope prefix hit does not make a scoped result ambiguous"
        );
        assert_eq!(
            Registry::resolve_agent_from("outsider", vec![a.clone()]).unwrap_err(),
            "no agent named outsider",
            "out-of-scope names do not resolve"
        );
        assert_eq!(
            Registry::resolve_agent_from("visible", vec![a.clone(), b])
                .unwrap()
                .id,
            a.id,
            "an exact name wins within the supplied scope"
        );
    }

    #[test]
    fn tree_root_includes_roots_and_fails_closed_on_missing_links_and_cycles() {
        let (_dir, reg) = temp_registry();
        let root = director("ROOT", "root");
        let mut child = record("CHILD", "child");
        child.parent_id = Some(root.id.clone());
        reg.insert_agent(&root).unwrap();
        reg.insert_agent(&child).unwrap();
        assert_eq!(reg.tree_root(&root.id).unwrap(), root.id);
        assert_eq!(reg.tree_root(&child.id).unwrap(), root.id);
        assert!(
            reg.tree_root(&AgentId::from("missing"))
                .unwrap_err()
                .contains("unknown agent missing")
        );

        reg.with(|c| {
            c.execute(
                "UPDATE agents SET parent_id = 'missing-parent' WHERE id = 'CHILD'",
                [],
            )
            .map(drop)
        })
        .unwrap();
        assert!(
            reg.tree_root(&child.id)
                .unwrap_err()
                .contains("unknown agent missing-parent")
        );
        reg.with(|c| {
            c.execute(
                "UPDATE agents SET parent_id = 'CHILD' WHERE id = 'ROOT'",
                [],
            )?;
            c.execute(
                "UPDATE agents SET parent_id = 'ROOT' WHERE id = 'CHILD'",
                [],
            )
            .map(drop)
        })
        .unwrap();
        assert!(
            reg.tree_root(&child.id)
                .unwrap_err()
                .contains("ancestry cycle")
        );
    }

    #[test]
    fn artifact_lineage_requires_the_live_complete_path_without_crossing_directors() {
        use demi_protocol::artifact::ArtifactPublication;

        let (_dir, reg) = temp_registry();
        let first = director("FIRST", "first");
        let second = director("SECOND", "second");
        let mut edge = record("EDGE", "edge");
        let mut nested = record("NESTED", "nested");
        let mut leaf = record("LEAF", "leaf");
        edge.parent_id = Some(first.id.clone());
        nested.parent_id = Some(edge.id.clone());
        leaf.parent_id = Some(nested.id.clone());
        for row in [&first, &second, &edge, &nested, &leaf] {
            reg.insert_agent(row).unwrap();
        }
        let check_mode = |scope_kind, creator: &str, scope: &str, lineage: &[&str]| {
            reg.with_artifact_lineage(
                &ArtifactUnpublishParams {
                    creator: creator.into(),
                    key: "test".into(),
                    publication: ArtifactPublication {
                        instance: "test".into(),
                        edition: 1,
                    },
                    scope: scope.into(),
                    scope_kind,
                    lineage: lineage.iter().map(|id| (*id).into()).collect(),
                },
                || Ok(true),
            )
            .unwrap()
            .is_some()
        };
        let check = |creator, scope, lineage: &[&str]| {
            check_mode(ArtifactUnpublishScope::Subtree, creator, scope, lineage)
        };
        assert!(check(
            "LEAF",
            "NESTED",
            &["LEAF", "NESTED", "EDGE", "FIRST"]
        ));
        assert!(check("LEAF", "LEAF", &["LEAF", "NESTED", "EDGE", "FIRST"]));
        assert!(!check("FIRST", "FIRST", &["FIRST"]));
        assert!(check_mode(
            ArtifactUnpublishScope::General,
            "FIRST",
            "FIRST",
            &["FIRST"]
        ));
        assert!(!check_mode(
            ArtifactUnpublishScope::General,
            "FIRST",
            "FIRST",
            &["FIRST", "SECOND"]
        ));
        assert!(!check("LEAF", "NESTED", &["LEAF", "NESTED"]));
        assert!(!check(
            "LEAF",
            "FIRST",
            &["LEAF", "NESTED", "EDGE", "FIRST"]
        ));
        assert!(!check(
            "LEAF",
            "SECOND",
            &["LEAF", "NESTED", "EDGE", "FIRST"]
        ));
        assert!(!check(
            "NESTED",
            "NESTED",
            &["LEAF", "NESTED", "EDGE", "FIRST"]
        ));

        let reparent = |parent: Option<&str>| {
            reg.exec(
                "UPDATE agents SET parent_id = ?1 WHERE id = 'EDGE'",
                [parent],
            )
            .unwrap()
        };
        reparent(Some("SECOND"));
        assert!(!check(
            "LEAF",
            "NESTED",
            &["LEAF", "NESTED", "EDGE", "FIRST"]
        ));
        assert!(check(
            "LEAF",
            "NESTED",
            &["LEAF", "NESTED", "EDGE", "SECOND"]
        ));

        reparent(None);
        assert!(!check_mode(
            ArtifactUnpublishScope::General,
            "EDGE",
            "EDGE",
            &["EDGE"]
        ));
        assert!(check("EDGE", "EDGE", &["EDGE"]));
        assert!(check("LEAF", "EDGE", &["LEAF", "NESTED", "EDGE"]));
        reparent(Some("ABSENT"));
        assert!(!check(
            "LEAF",
            "EDGE",
            &["LEAF", "NESTED", "EDGE", "ABSENT"]
        ));
        reparent(Some("LEAF"));
        assert!(!check("LEAF", "EDGE", &["LEAF", "NESTED", "EDGE", "LEAF"]));

        reparent(Some("SECOND"));
        reg.exec(
            "UPDATE agents SET role = ?1 WHERE id = 'EDGE'",
            [to_json(&Role::Director)],
        )
        .unwrap();
        assert!(!check(
            "LEAF",
            "NESTED",
            &["LEAF", "NESTED", "EDGE", "SECOND"]
        ));
        assert!(!check("EDGE", "EDGE", &["EDGE", "SECOND"]));
    }

    #[test]
    fn primary_identity_is_durable_across_peers_and_replacement() {
        let (dir, reg) = temp_registry();
        let primary = director("primary", "Demi");
        reg.insert_scheduled_agent_with_workspace(&primary, None, None, None, true, (None, &[]))
            .unwrap();
        assert_eq!(reg.primary_director().unwrap().unwrap().id, primary.id);

        let peer = director("peer", "Review");
        reg.insert_agent(&peer).unwrap();
        reg.configure_director_name(Some("Main")).unwrap();
        assert_eq!(reg.agent(&primary.id).unwrap().unwrap().name, "Main");
        assert_eq!(reg.agent(&peer.id).unwrap().unwrap().name, "Review");
        drop(reg);

        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        assert_eq!(reg.primary_director().unwrap().unwrap().id, primary.id);
        let next = director("next", "Main");
        reg.replace_director(&primary.id, &next, None, None)
            .unwrap();
        assert_eq!(reg.primary_director().unwrap().unwrap().id, next.id);
        assert!(
            reg.remove_agent(&next.id)
                .unwrap_err()
                .contains("primary director cannot be removed")
        );
        reg.remove_agent(&peer.id).unwrap();
        drop(reg);

        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        assert_eq!(reg.primary_director().unwrap().unwrap().id, next.id);
    }

    #[test]
    fn a_single_legacy_root_is_backfilled_but_multiple_legacy_roots_are_not_guessed() {
        let (dir, reg) = temp_registry();
        let primary = director("legacy", "legacy");
        reg.insert_agent(&primary).unwrap();
        assert_eq!(reg.primary_director().unwrap().unwrap().id, primary.id);
        drop(reg);
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        assert_eq!(reg.primary_director().unwrap().unwrap().id, primary.id);
    }

    #[test]
    fn ambiguous_legacy_roots_do_not_guess_a_primary() {
        let (_dir, reg) = temp_registry();
        reg.insert_agent(&director("one", "One")).unwrap();
        reg.insert_agent(&director("two", "Two")).unwrap();
        assert!(
            reg.primary_director()
                .unwrap_err()
                .contains("multiple root directors exist without a primary identity")
        );
    }

    fn director(id: &str, name: &str) -> AgentRecord {
        let mut a = record(id, name);
        a.role = Role::Director;
        a.spec.role = Role::Director;
        a.spec.name = Some(name.into());
        a.depth = 0;
        a
    }

    fn workspace_record() -> WorkspaceRecord {
        WorkspaceRecord {
            id: WorkspaceId("ws-legacy".into()),
            repo_root: "/repo".into(),
            path: "/workspaces/ws-legacy".into(),
            jj_name: "demi-legacy".into(),
            base: "trunk()".into(),
            base_commit: None,
            colocated: None,
            source_root: None,
            creator_id: None,
            project_lead_id: None,
            owned: false,
            state: WorkspaceState::Creating,
        }
    }

    #[test]
    fn workspace_creator_project_lead_and_source_survive_as_orphan_metadata() {
        let (dir, reg) = temp_registry();
        let lead = record("lead", "lead");
        let mut creator = record("creator", "creator");
        creator.parent_id = Some(lead.id.clone());
        reg.insert_agent(&lead).unwrap();
        reg.insert_agent(&creator).unwrap();

        let mut workspace = workspace_record();
        workspace.source_root = Some(PathBuf::from("/repo/source"));
        workspace.creator_id = Some(creator.id.clone());
        workspace.project_lead_id = Some(lead.id.clone());
        reg.insert_workspace(&workspace).unwrap();
        assert_eq!(
            reg.workspace(&workspace.id).unwrap(),
            Some(workspace.clone())
        );
        assert_eq!(reg.workspaces().unwrap(), [workspace.clone()]);

        // Agent retirement must not erase provenance needed for retained-workspace cleanup.
        reg.remove_agent(&creator.id).unwrap();
        assert_eq!(
            reg.workspace(&workspace.id).unwrap(),
            Some(workspace.clone())
        );
        drop(reg);
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        assert_eq!(reg.workspaces().unwrap(), [workspace]);
    }

    #[test]
    fn workspace_state_sql_roundtrip_uses_stable_legacy_text() {
        let c = Connection::open_in_memory().unwrap();
        for (state, text) in [
            (WorkspaceState::Creating, "creating"),
            (WorkspaceState::Active, "active"),
            (WorkspaceState::Failed, "failed"),
            (WorkspaceState::Forgotten, "forgotten"),
        ] {
            assert_eq!(state.as_str(), text);
            assert_eq!(state.to_string(), text);
            assert_eq!(state.is_active(), text == "active");
            let (stored, kind): (String, String) = c
                .query_row("SELECT ?1, typeof(?1)", [state], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!((stored.as_str(), kind.as_str()), (text, "text"));
            let decoded: WorkspaceState = c.query_row("SELECT ?1", [text], |r| r.get(0)).unwrap();
            assert_eq!(decoded, state, "legacy plain SQL text, not JSON");
        }
    }

    #[test]
    fn workspace_transitions_queries_and_reopen_preserve_registry_behavior() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demi.db");
        let reg = Registry::open(&path).unwrap();
        let mut ws = workspace_record();
        ws.base_commit = Some("a".repeat(40)); // pinned before admission, never reset by creation
        let mut agent = record("A1", "legacy");
        agent.workspace_id = Some(ws.id.clone());
        reg.insert_agent(&agent).unwrap();
        reg.insert_workspace(&ws).unwrap();
        assert_eq!(reg.workspace(&ws.id).unwrap(), Some(ws.clone()));
        assert_eq!(reg.workspace_jj_names().unwrap(), [ws.jj_name.clone()]);
        assert!(reg.row(&agent).unwrap().jj_workspace.is_none());

        reg.set_workspace_state(&ws.id, WorkspaceState::Failed)
            .unwrap();
        ws.state = WorkspaceState::Failed;
        assert_eq!(reg.workspace(&ws.id).unwrap(), Some(ws.clone()));

        reg.set_workspace_created(&ws.id, true).unwrap();
        ws.state = WorkspaceState::Active;
        ws.owned = true;
        ws.colocated = Some(true);
        assert_eq!(reg.workspace(&ws.id).unwrap(), Some(ws.clone()));
        assert_eq!(
            reg.row(&agent).unwrap().jj_workspace,
            Some(ws.jj_name.clone())
        );
        reg.set_workspace_diffstat(
            &ws.id,
            &Diffstat {
                files: 1,
                added: 2,
                removed: 3,
            },
        )
        .unwrap();
        assert!(reg.workspace_diffstat(&ws.id).unwrap().is_some());
        reg.set_workspace_stale(&ws.id, true);
        reg.forget_workspace(&ws.id).unwrap();
        ws.state = WorkspaceState::Forgotten;
        assert_eq!(reg.workspace(&ws.id).unwrap(), Some(ws.clone()));
        assert!(reg.workspace_diffstat(&ws.id).unwrap().is_none());
        assert!(reg.workspace_jj_names().unwrap().is_empty());
        let row = reg.row(&agent).unwrap();
        assert!(row.jj_workspace.is_none());
        assert!(!row.workspace_stale);
        drop(reg);
        let reg = Registry::open(&path).unwrap();
        assert_eq!(reg.workspace(&ws.id).unwrap(), Some(ws));
        assert_eq!(
            reg.with(|c| c.query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get::<_, String>(0)
            ))
            .unwrap(),
            SCHEMA_VERSION
        );
    }

    #[test]
    fn workspace_legacy_rows_decode_and_invalid_stored_values_fail_with_context() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demi.db");
        let mut reg = Registry::open(&path).unwrap();
        let ws = workspace_record();
        reg.insert_workspace(&ws).unwrap();
        for (text, state) in [
            ("creating", WorkspaceState::Creating),
            ("active", WorkspaceState::Active),
            ("failed", WorkspaceState::Failed),
            ("forgotten", WorkspaceState::Forgotten),
        ] {
            // Simulate untyped workspace state in an otherwise valid registry.
            reg.with(|c| {
                c.execute("UPDATE workspaces SET state = ?1", [text])
                    .map(drop)
            })
            .unwrap();
            drop(reg);
            reg = Registry::open(&path).unwrap();
            assert_eq!(reg.workspace(&ws.id).unwrap().unwrap().state, state);
        }
        for invalid in ["", "Active", "\"active\"", "review", "typo"] {
            reg.with(|c| {
                c.execute("UPDATE workspaces SET state = ?1", [invalid])
                    .map(drop)
            })
            .unwrap();
            drop(reg);
            // Do not repair or discard an otherwise current DB with a bad row.
            reg = Registry::open(&path).unwrap();
            for error in [
                reg.workspace(&ws.id).unwrap_err(),
                reg.workspace_jj_names().unwrap_err(),
            ] {
                assert!(error.contains("workspace ws-legacy"), "{error}");
                assert!(error.contains("workspaces.state"), "{error}");
                assert!(error.contains(&format!("{invalid:?}")), "{error}");
                assert!(
                    error.contains("expected creating, active, failed, forgotten"),
                    "{error}"
                );
            }
        }
        reg.with(|c| {
            c.execute("UPDATE workspaces SET state = X'ff'", [])
                .map(drop)
        })
        .unwrap();
        for error in [
            reg.workspace(&ws.id).unwrap_err(),
            reg.workspace_jj_names().unwrap_err(),
        ] {
            assert!(
                error.contains("workspace ws-legacy") && error.contains("workspaces.state"),
                "{error}"
            );
        }
        // The existing NOT NULL guard is unchanged; no new SQL CHECK/migration.
        assert!(
            reg.with(|c| c
                .execute("UPDATE workspaces SET state = NULL", [])
                .map(drop))
                .is_err()
        );
    }

    type TableRows = Vec<Vec<rusqlite::types::Value>>;

    /// Include every column (including spec and updated_at), plus the routing
    /// and admission tables a replacement touches.
    fn director_state(reg: &Registry) -> Vec<TableRows> {
        reg.with(|c| {
            [
                "meta",
                "agents",
                "admissions",
                "requests",
                "request_routes",
                "turn_results",
                "result_routes",
                "lead_reply_attention",
            ]
            .into_iter()
            .map(|table| {
                let mut q = c.prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))?;
                let columns = q.column_count();
                q.query_map([], |r| (0..columns).map(|i| r.get(i)).collect())?
                    .collect()
            })
            .collect()
        })
        .unwrap()
    }

    #[test]
    fn admission_inserts_preserve_null_values_intent_paths_and_fifo_order() {
        use std::os::unix::ffi::OsStringExt;

        let (_dir, reg) = temp_registry();
        let old = director("D", "director");
        let worker = record("W", "worker");
        let next = director("N", "next");
        let intent = crate::admission::LaunchIntent {
            prompt: None,
            followups: vec![],
        };
        let repo = PathBuf::from(std::ffi::OsString::from_vec(b"/repo/\xff".to_vec()));
        reg.insert_scheduled_agent(&old, None, None).unwrap();
        reg.insert_scheduled_agent(&worker, Some(&repo), Some(&intent))
            .unwrap();
        let initial: Vec<(Option<String>, Option<String>)> = reg
            .with(|c| {
                let mut q = c.prepare("SELECT repo_root, intent FROM admissions ORDER BY seq")?;
                q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
            })
            .unwrap();
        assert_eq!(
            initial,
            vec![
                (None, None),
                (
                    Some(repo.to_string_lossy().into_owned()),
                    Some(to_json(&intent))
                ),
            ]
        );
        reg.replace_director(&old.id, &next, None, Some(&intent))
            .unwrap();
        reg.schedule(&worker.id, Some(&repo), None, false).unwrap();

        let rows: Vec<(i64, String, Option<String>, Option<String>)> = reg
            .with(|c| {
                let mut q = c.prepare(
                    "SELECT seq, agent_id, repo_root, intent FROM admissions ORDER BY seq",
                )?;
                q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                    .collect()
            })
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1, "N");
        assert_eq!(rows[0].2, None);
        assert_eq!(rows[0].3, Some(to_json(&intent)));
        assert_eq!(rows[1].1, "W");
        assert_eq!(rows[1].2.as_deref(), Some(repo.to_string_lossy().as_ref()));
        assert_eq!(rows[1].3, None);
        assert!(rows[0].0 > 1 && rows[1].0 > rows[0].0);
    }

    #[test]
    fn queue_preview_keeps_plain_and_incomplete_content_literal() {
        assert_eq!(queue_preview("my own\ntext", Some(Origin::Human)), "my own");
        let partial = "<agent-message from=\"x\">";
        assert_eq!(queue_preview(partial, Some(Origin::Agent)), partial);
        assert_eq!(queue_preview(&"x".repeat(300), None).len(), QUEUED_PREVIEW);
    }

    #[test]
    fn held_input_transfer_is_atomic_and_requires_a_matching_intent() {
        use crate::admission::{LaunchIntent, Prompt};
        use demi_protocol::{daemon::SendMode, meta::Origin};

        let (_dir, reg) = temp_registry();
        let worker = record("W", "worker");
        let empty = LaunchIntent {
            prompt: None,
            followups: vec![],
        };
        reg.insert_scheduled_agent(&worker, None, Some(&empty))
            .unwrap();
        let prompt = Prompt {
            files: None,
            text: "exact held input".into(),
            mode: SendMode::FollowUp,
            origin: Origin::Human,
        };
        reg.set_held_prompts(&worker.id, std::slice::from_ref(&prompt))
            .unwrap();
        let merged = LaunchIntent {
            prompt: Some(prompt),
            followups: vec![],
        };
        let existing = director_state(&reg);
        let held = to_json(&reg.held_prompts(&worker.id).unwrap());
        reg.with(|c| c.execute_batch("CREATE TEMP TRIGGER refuse_held_delete BEFORE DELETE ON held_prompts BEGIN SELECT RAISE(ABORT, 'held delete refused'); END;")).unwrap();

        let error = reg
            .set_queued_intent(&worker.id, &merged, true)
            .unwrap_err();
        assert!(error.contains("held delete refused"));
        assert_eq!(director_state(&reg), existing);
        assert_eq!(to_json(&reg.held_prompts(&worker.id).unwrap()), held);

        for intent in [Some(&merged), None] {
            let error = reg.schedule(&worker.id, None, intent, true).unwrap_err();
            assert!(error.contains("held delete refused"));
            assert_eq!(director_state(&reg), existing);
            assert_eq!(to_json(&reg.held_prompts(&worker.id).unwrap()), held);
        }

        // Unattended scheduling never tries to delete held input; a stale
        // append against the now-admitted row must not delete it either.
        reg.schedule(&worker.id, None, None, false).unwrap();
        assert!(!reg.set_queued_intent(&worker.id, &merged, true).unwrap());
        assert_eq!(to_json(&reg.held_prompts(&worker.id).unwrap()), held);

        reg.with(|c| c.execute_batch("DROP TRIGGER refuse_held_delete;"))
            .unwrap();
        reg.schedule(&worker.id, None, Some(&merged), true).unwrap();
        assert!(reg.held_prompts(&worker.id).unwrap().is_empty());
        assert_eq!(to_json(&reg.queue().unwrap()[0].2), to_json(&merged));
    }

    #[test]
    fn director_replacement_refusals_preserve_errors_and_all_persisted_state() {
        let (_dir, reg) = temp_registry();
        let old = director("D", "director");
        let next = director("N", "next");
        let stale = record("W", "worker");
        reg.insert_agent(&stale).unwrap();
        let before = director_state(&reg);
        assert_eq!(
            reg.replace_director(&old.id, &next, None, None)
                .unwrap_err(),
            "there is no primary director to replace"
        );
        assert_eq!(director_state(&reg), before);

        reg.insert_agent(&old).unwrap();
        let before = director_state(&reg);
        assert_eq!(
            reg.replace_director(&stale.id, &next, None, None)
                .unwrap_err(),
            "agent W is not the primary director; peer directors cannot be replaced with `director.new`"
        );
        assert_eq!(director_state(&reg), before);
    }

    #[test]
    fn director_replacement_sql_failure_rolls_back_retirement_children_routes_and_admissions() {
        use crate::daemon::test_support::{question, settle};
        use demi_protocol::delivery::TurnStatus;

        let (_dir, reg) = temp_registry();
        let old = director("D", "director");
        reg.insert_scheduled_agent(&old, Some(Path::new("/repo")), None)
            .unwrap();
        let mut child = record("W", "child");
        child.parent_id = Some(old.id.clone());
        child.spec.parent_id = child.parent_id.clone();
        reg.insert_agent(&child).unwrap();
        let request = question("question", &child.id, 1);
        reg.open_request(&request, 1).unwrap();
        reg.mark_request_routes_delivered(&[request.id]).unwrap();
        settle(&reg, &child, 1, TurnStatus::Done, "result");
        reg.insert_agent(&record("conflict", "Demi")).unwrap();
        let before = director_state(&reg);
        let error = reg
            .replace_director(&old.id, &director("N", "Demi"), None, None)
            .unwrap_err();
        assert!(
            error.starts_with("registry: UNIQUE constraint failed: agents.name"),
            "{error}"
        );
        assert_eq!(
            director_state(&reg),
            before,
            "a late SQL failure undoes every replacement write"
        );
        assert!(reg.agent(&AgentId::from("N")).unwrap().is_none());

        // The rolled-back transaction leaves the registry usable; the same
        // replacement succeeds when its name no longer collides.
        let next = director("N", "Envoy");
        assert_eq!(
            reg.replace_director(&old.id, &next, None, None).unwrap(),
            [child.id]
        );
        assert_eq!(
            reg.pending_deliveries().unwrap()[0].parent_id,
            Some(next.id.clone())
        );
        assert_eq!(reg.pending_request_routes().unwrap()[0].0, next.id);
    }

    #[test]
    fn replacing_director_terminalizes_only_its_queued_answer_relays() {
        use crate::daemon::test_support::question;
        use demi_protocol::authority::{
            ConfirmedOutcome, ProjectHandler, TakeParams, TransferDisposition,
        };

        let (_dir, reg) = temp_registry();
        let old = director("D", "director");
        let peer = director("P", "peer");
        let next = director("N", "next");
        reg.insert_scheduled_agent_with_workspace(&old, None, None, None, true, (None, &[]))
            .unwrap();
        reg.insert_agent(&peer).unwrap();
        let queue_answer = |id, director: &AgentRecord, request| {
            let mut child = record(id, id);
            child.parent_id = Some(director.id.clone());
            child.spec.parent_id = child.parent_id.clone();
            reg.insert_agent(&child).unwrap();
            let req = question(request, &child.id, 1);
            reg.open_request(&req, 1).unwrap();
            assert!(reg.claim_request_answer(&req.id).unwrap());
            reg.finish_request_answer_with_outcome(
                &req.id,
                true,
                Some(&ConfirmedOutcome {
                    request_id: req.id.clone(),
                    agent_id: child.id.clone(),
                    text: format!("Decision for {id}"),
                }),
            )
            .unwrap();
            (child.id, req.id)
        };
        let (lead, queued) = queue_answer("L", &old, "queued");
        let (_, attempting) = queue_answer("A", &old, "attempting");
        let (_, peer_question) = queue_answer("B", &peer, "peer-question");
        let relay = |id: &RequestId| {
            reg.with(|c| {
                c.query_row(
                    "SELECT director_id, revision, note, note_state
                     FROM project_answer_notes WHERE operation_id=?1",
                    [&id.0],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    },
                )
            })
            .unwrap()
        };
        let queued_before = relay(&queued);
        let peer_before = relay(&peer_question);
        let mut outbox = reg.queued_returns().unwrap();
        let attempt = outbox.remove(
            outbox
                .iter()
                .position(|delivery| delivery.operation == attempting.0)
                .unwrap(),
        );
        assert!(reg.begin_return_note(&attempt).unwrap());
        let in_flight = relay(&attempting);
        assert!(reg.director_has_boundary(&old.id).unwrap());
        assert!(reg.coordination.replace(&reg, &old.id).is_err());
        assert!(
            reg.replace_director(&old.id, &next, None, None)
                .unwrap_err()
                .contains("in-flight project deliveries")
        );
        assert_eq!(relay(&attempting), in_flight);
        assert_eq!(relay(&queued), queued_before);
        assert_eq!(reg.authority(&lead).unwrap().unwrap().director_id, old.id);

        reg.finish_return_note(&attempt, true).unwrap();
        let acknowledged = relay(&attempting);
        reg.replace_director(&old.id, &next, None, None).unwrap();
        assert_eq!(
            relay(&queued),
            (
                queued_before.0,
                queued_before.1,
                queued_before.2,
                "unconfirmed".into()
            )
        );
        assert_eq!(
            reg.request(&queued).unwrap().unwrap().1,
            RequestState::Answered
        );
        assert_eq!(relay(&attempting), acknowledged);
        assert_eq!(relay(&peer_question), peer_before);
        assert_eq!(
            reg.queued_returns()
                .unwrap()
                .into_iter()
                .map(|delivery| delivery.operation)
                .collect::<Vec<_>>(),
            [peer_question.0]
        );
        let old_offer = outbox
            .iter()
            .find(|offer| offer.operation == queued.0)
            .unwrap();
        assert!(!reg.begin_return_note(old_offer).unwrap());
        let current = reg.authority(&lead).unwrap().unwrap();
        assert_eq!(current.director_id, next.id);
        let (taken, _) = reg
            .transfer_authority(
                &authority::Transfer::TakeQuiet(&TakeParams {
                    lead_id: lead,
                    director_id: next.id,
                    expected_revision: current.revision,
                    operation_id: "new-take".into(),
                    expected_open_request_id: None,
                }),
                None,
            )
            .unwrap();
        assert_eq!(taken.disposition, TransferDisposition::Applied);
        assert_eq!(taken.authority.handler, ProjectHandler::Owner);
    }

    #[test]
    fn round_trips_agents_launches_and_names() {
        let (_dir, reg) = temp_registry();
        assert_eq!(reg.next_name().unwrap(), "w1");
        assert_eq!(reg.next_name().unwrap(), "w2");
        reg.insert_agent(&record("A", "w1")).unwrap();
        reg.set_lifecycle(&AgentId::from("A"), &Lifecycle::Parked { auto: None })
            .unwrap();
        reg.set_status(&AgentId::from("A"), RunStatus::Idle)
            .unwrap();
        let a = reg.agent(&AgentId::from("A")).unwrap().unwrap();
        assert_eq!(
            (a.lifecycle, a.run_status),
            (Lifecycle::Parked { auto: None }, RunStatus::Idle)
        );
        assert!(
            reg.insert_agent(&record("B", "w1")).is_err(),
            "names are unique"
        );

        reg.insert_launch(&a.id, 1).unwrap();
        reg.set_last_seq(&a.id, 1, 9).unwrap();
        reg.set_last_seq(&a.id, 1, 4).unwrap();
        assert_eq!(
            reg.launches(&a.id).unwrap()[0].last_seq,
            9,
            "never goes back"
        );
    }

    #[test]
    fn legacy_stop_intent_sql_rows_remain_readable_without_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demi.db");
        let mut reg = Registry::open(&path).unwrap();
        let agent = record("A", "w1");
        reg.insert_agent(&agent).unwrap();

        for (raw, mode) in [("\"park\"", StopMode::Park), ("\"kill\"", StopMode::Kill)] {
            // Seed the old representation directly, independently of today's writer.
            reg.with(|c| {
                c.execute(
                    "UPDATE agents SET stop_intent = ?1 WHERE id = ?2",
                    params![raw, agent.id.0],
                )
            })
            .unwrap();
            drop(reg);
            reg = Registry::open(&path).unwrap();
            let intent = reg.agent(&agent.id).unwrap().unwrap().stop_intent.unwrap();
            assert_eq!(intent.mode, mode);
            assert!(intent.auto_park.is_none());
            assert_eq!(
                reg.with(|c| c.query_row(
                    "SELECT stop_intent FROM agents WHERE id = ?1",
                    [&agent.id.0],
                    |r| r.get::<_, String>(0),
                ))
                .unwrap(),
                raw,
                "reading legacy rows does not rewrite them"
            );
            assert_eq!(
                reg.with(|c| c.query_row(
                    "SELECT value FROM meta WHERE key = 'schema_version'",
                    [],
                    |r| r.get::<_, String>(0),
                ))
                .unwrap(),
                SCHEMA_VERSION
            );
        }
    }

    #[test]
    fn manual_stop_intents_write_objects_and_clear_to_sql_null() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demi.db");
        let mut reg = Registry::open(&path).unwrap();
        let agent = record("A", "w1");
        reg.insert_agent(&agent).unwrap();

        for (mode, expected) in [
            (StopMode::Park, serde_json::json!({"mode": "park"})),
            (StopMode::Kill, serde_json::json!({"mode": "kill"})),
        ] {
            reg.set_auto_park_intent(
                &agent.id,
                &AutoPark {
                    idle_minutes: 1,
                    at: Timestamp(42_000),
                },
            )
            .unwrap();
            reg.set_stop_intent(&agent.id, Some(mode)).unwrap();
            drop(reg);
            reg = Registry::open(&path).unwrap();
            let raw = reg
                .with(|c| {
                    c.query_row(
                        "SELECT stop_intent FROM agents WHERE id = ?1",
                        [&agent.id.0],
                        |r| r.get::<_, String>(0),
                    )
                })
                .unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&raw).unwrap(),
                expected
            );
            let intent = reg.agent(&agent.id).unwrap().unwrap().stop_intent.unwrap();
            assert_eq!(intent.mode, mode);
            assert!(
                intent.auto_park.is_none(),
                "manual stop replaces auto-park metadata"
            );

            reg.set_stop_intent(&agent.id, None).unwrap();
            assert!(reg.agent(&agent.id).unwrap().unwrap().stop_intent.is_none());
            assert!(
                reg.with(|c| c.query_row(
                    "SELECT stop_intent IS NULL FROM agents WHERE id = ?1",
                    [&agent.id.0],
                    |r| r.get::<_, bool>(0),
                ))
                .unwrap(),
                "clearing writes SQL NULL, not JSON null"
            );
        }
    }

    #[test]
    fn auto_park_reason_activity_and_inflight_intent_round_trip() {
        let (_dir, reg) = temp_registry();
        let agent = record("A", "w1");
        reg.insert_agent(&agent).unwrap();

        let info = AutoPark {
            idle_minutes: 1,
            at: Timestamp(42_000),
        };
        reg.set_auto_park_intent(&agent.id, &info).unwrap();
        let raw = reg
            .with(|c| {
                c.query_row(
                    "SELECT stop_intent FROM agents WHERE id = ?1",
                    [&agent.id.0],
                    |r| r.get::<_, String>(0),
                )
            })
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&raw).unwrap(),
            serde_json::json!({
                "mode": "park", "autoPark": {"idleMinutes": 1, "at": 42_000}
            })
        );
        let intent = reg.agent(&agent.id).unwrap().unwrap().stop_intent.unwrap();
        assert_eq!(intent.mode, StopMode::Park);
        assert_eq!(intent.auto_park, Some(info.clone()));

        reg.set_lifecycle(
            &agent.id,
            &Lifecycle::Parked {
                auto: Some(info.clone()),
            },
        )
        .unwrap();
        reg.set_stop_intent(&agent.id, None).unwrap();
        let row = reg.row(&reg.agent(&agent.id).unwrap().unwrap()).unwrap();
        assert_eq!(
            row.last_activity.unwrap(),
            LastActivity {
                at: info.at,
                summary: "Auto-parked after 1m idle".into(),
            }
        );
    }

    #[test]
    fn incompatible_registry_is_refused_before_schema_or_journal_changes() {
        // Also refuse a partial registry claiming the current version.
        for version in [
            Some("1"),
            Some("10"),
            Some("11"),
            Some("999"),
            None,
            Some(SCHEMA_VERSION),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("demi.db");
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "PRAGMA journal_mode = DELETE;
                 CREATE TABLE marker(value TEXT);
                 INSERT INTO marker VALUES ('intact');",
            )
            .unwrap();
            if let Some(value) = version {
                db.execute_batch("CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
                    .unwrap();
                db.execute("INSERT INTO meta VALUES ('schema_version', ?1)", [value])
                    .unwrap();
            }
            drop(db);

            let error = Registry::open(&path).err().expect("must refuse");
            assert!(error.contains("incompatible registry schema"), "{error}");
            let original = Connection::open(&path).unwrap();
            let intact: bool = original
                .query_row(
                    "SELECT (SELECT value FROM marker) = 'intact'
                     AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'agents')
                     AND (SELECT journal_mode FROM pragma_journal_mode) = 'delete'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(intact);
        }
    }
}
