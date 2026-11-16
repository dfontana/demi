//! The registry (DESIGN §5): agents, launches, workspaces and open requests
//! in SQLite (WAL). Harness session files stay the truth; this is
//! rebuildable metadata. An unknown schema version is renamed aside, never
//! migrated and never deleted.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use demi_protocol::agent::{
    AgentRow, AutoPark, Diffstat, ExtensionWidget, HarnessId, LastActivity, Lifecycle, Role,
    RunStatus, SessionRef, SpawnSpec, UsageSnapshot,
};
use demi_protocol::daemon::StopMode;
use demi_protocol::delivery::{AgentResult, Delivery, RESULT_TEXT_CAP};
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

const SCHEMA_VERSION: &str = "1";

const DDL: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS agents(
  id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, role TEXT NOT NULL, parent_id TEXT,
  depth INTEGER NOT NULL, harness TEXT NOT NULL, model TEXT, cwd TEXT NOT NULL,
  workspace_id TEXT, session_ref TEXT NOT NULL, lifecycle TEXT NOT NULL,
  run_status TEXT NOT NULL, last_status_before_interrupt TEXT, usage TEXT,
  stop_intent TEXT, spec TEXT NOT NULL, created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL);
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
CREATE TABLE IF NOT EXISTS attach_leases(
  lease_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, payload TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS requests(
  id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, launch_n INTEGER NOT NULL,
  native_id TEXT NOT NULL, payload TEXT NOT NULL, state TEXT NOT NULL,
  created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS request_routes(
  request_id TEXT PRIMARY KEY, state TEXT NOT NULL DEFAULT 'pending');
CREATE TABLE IF NOT EXISTS deliveries(
  id TEXT PRIMARY KEY, worker_id TEXT NOT NULL, parent_id TEXT,
  turn INTEGER NOT NULL, launch_n INTEGER NOT NULL, settle_seq INTEGER NOT NULL,
  payload TEXT NOT NULL, full_text TEXT NOT NULL, state TEXT NOT NULL,
  UNIQUE(worker_id, turn), UNIQUE(worker_id, launch_n, settle_seq));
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
    pub shim_sock: Option<PathBuf>,
    pub last_seq: u64,
    pub exit: Option<serde_json::Value>,
}

impl LaunchRecord {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            n: r.get(0)?,
            shim_sock: r.get::<_, Option<String>>(1)?.map(PathBuf::from),
            last_seq: r.get::<_, i64>(2)? as u64,
            exit: opt_json(r.get(3)?)?,
        })
    }
}

/// Registry-only state. These SQL strings predate the enum and stay stable:
/// no schema migration or wire-format change is needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceState {
    /// Intent persisted before `jj workspace add`.
    Creating,
    Active,
    Failed,
    Forgotten,
}

impl WorkspaceState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Active => "active",
            Self::Failed => "failed",
            Self::Forgotten => "forgotten",
        }
    }

    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }

    /// Decode with the workspace id as well as the column/value in the error.
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        let id: String = r.get("id")?;
        let column = r.as_ref().column_index("state")?;
        let value = r.get_ref(column)?;
        Self::column_result(value).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                column,
                value.data_type(),
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("workspace {id} workspaces.state: {error}"),
                )),
            )
        })
    }
}

impl std::fmt::Display for WorkspaceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl ToSql for WorkspaceState {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::Text(
            self.as_str().as_bytes(),
        )))
    }
}

impl FromSql for WorkspaceState {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        match value.as_str()? {
            "creating" => Ok(Self::Creating),
            "active" => Ok(Self::Active),
            "failed" => Ok(Self::Failed),
            "forgotten" => Ok(Self::Forgotten),
            invalid => Err(FromSqlError::Other(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "invalid workspaces.state {invalid:?}; expected creating, active, failed or forgotten"
                ),
            )))),
        }
    }
}

// These states are registry-only plain SQL text, not protocol/serde enums.
// Keep the legacy values and query predicates: invalid rows excluded by a
// state filter are not read or globally scanned for validation.
macro_rules! sql_state {
    ($name:ident, $column:literal, { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($variant),+ }

        impl $name {
            pub const fn as_str(self) -> &'static str {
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
sql_state!(DeliveryState, "deliveries.state", {
    Pending => "pending",
    Delivered => "delivered",
    Claimed => "claimed",
});

impl From<CloseOutcome> for RequestState {
    fn from(outcome: CloseOutcome) -> Self {
        match outcome {
            CloseOutcome::Answered => Self::Answered,
            CloseOutcome::Cancelled => Self::Cancelled,
            CloseOutcome::Expired => Self::Expired,
        }
    }
}

impl RequestState {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        let id: String = r.get("id")?;
        let column = r.as_ref().column_index("state")?;
        let value = r.get_ref(column)?;
        Self::column_result(value).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                column,
                value.data_type(),
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("request {id} requests.state: {error}"),
                )),
            )
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceRecord {
    pub id: WorkspaceId,
    pub repo_root: PathBuf,
    pub path: PathBuf,
    pub jj_name: String,
    pub base: String,
    pub base_commit: Option<String>,
    pub colocated: Option<bool>,
    /// True only after Demi's `jj workspace add` succeeded.
    pub owned: bool,
    pub state: WorkspaceState,
}

pub struct Registry {
    conn: Mutex<Connection>,
    /// What each harness process last reported: shown in rows, never
    /// persisted or inherited.
    live: Mutex<HashMap<AgentId, Live>>,
    /// Workspace staleness (M3-02) as Demi last observed it: in memory only.
    /// After a restart the check before each turn finds it again.
    stale: Mutex<HashMap<WorkspaceId, StaleState>>,
}

/// What Demi knows about a workspace's staleness.
#[derive(Debug, Clone, Default)]
struct StaleState {
    stale: bool,
    /// The last update-stale's notice for the owner, until the next check.
    notice: Option<String>,
}

/// Characters of each queued message a row carries (its first line).
const QUEUED_PREVIEW: usize = 240;

/// One harness process's display state. The model/thinking report outlives
/// the process (a parked row shows what it last ran); extension UI and the
/// queue end with it.
#[derive(Debug, Clone, Default)]
struct Live {
    reported: Option<Reported>,
    status: BTreeMap<String, String>,
    widgets: BTreeMap<String, ExtensionWidget>,
    queued: Vec<QueuedMessage>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reported {
    pub model: Option<String>,
    pub thinking: Option<String>,
}

impl Registry {
    /// Opens or creates the database. A database with another schema version
    /// is renamed to `<name>.<version>.<ms>.old` and a fresh one is created.
    pub fn open(path: &Path) -> Result<Registry> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(ctx("state dir"))?;
        }
        let conn = Self::connect(path)?;
        let version: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        match version.as_deref() {
            Some(SCHEMA_VERSION) => {}
            None if Self::is_empty(&conn)? => {
                conn.execute(
                    "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)",
                    [SCHEMA_VERSION],
                )
                .map_err(ctx("meta"))?;
            }
            other => {
                drop(conn);
                let aside = PathBuf::from(format!(
                    "{}.{}.{}.old",
                    path.display(),
                    other.unwrap_or("unknown"),
                    now_epoch_ms()
                ));
                std::fs::rename(path, &aside).map_err(ctx("rename old registry"))?;
                for ext in ["-wal", "-shm"] {
                    let side = PathBuf::from(format!("{}{ext}", path.display()));
                    let _ = std::fs::rename(&side, format!("{}{ext}", aside.display()));
                }
                return Self::open(path);
            }
        }
        Ok(Registry {
            conn: Mutex::new(conn),
            live: Mutex::default(),
            stale: Mutex::default(),
        })
    }

    fn connect(path: &Path) -> Result<Connection> {
        let conn = Connection::open(path).map_err(ctx("open registry"))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;",
        )
        .map_err(ctx("pragmas"))?;
        conn.execute_batch(DDL).map_err(ctx("schema"))?;
        conn.execute(
            "INSERT OR IGNORE INTO request_routes(request_id, state)
             SELECT id, ?1 FROM requests WHERE state = ?2",
            params![RouteState::Pending, RequestState::Open],
        )
        .map_err(ctx("request routes"))?;
        Ok(conn)
    }

    fn is_empty(conn: &Connection) -> Result<bool> {
        conn.query_row("SELECT COUNT(*) FROM agents", [], |r| r.get::<_, i64>(0))
            .map(|n| n == 0)
            .map_err(ctx("count agents"))
    }

    fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        let conn = self.conn.lock().unwrap();
        f(&conn).map_err(|e| format!("registry: {e}"))
    }

    /// Commit only on success; a refusal rolls back and keeps its domain error.
    /// SQL failures use the same registry context as `with`.
    fn with_tx<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction().map_err(ctx("registry"))?;
        let value = f(&tx)?;
        tx.commit().map_err(ctx("registry"))?;
        Ok(value)
    }

    /// Idempotent even if demid dies before advancing last_seq. Old replay
    /// records never call this, so upgrading does not replay historical results.
    pub fn settle(
        &self,
        a: &AgentRecord,
        launch: u32,
        seq: u64,
        at: Timestamp,
        s: demi_adapters::driver::Settlement,
    ) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            let turn: u32 = tx.query_row("SELECT COALESCE(MAX(turn), 0) + 1 FROM deliveries WHERE worker_id = ?1", [&a.id.0], |r| r.get(0))?;
            let mut text = s.text.clone();
            let truncated = text.len() > RESULT_TEXT_CAP;
            if truncated {
                let mut end = RESULT_TEXT_CAP;
                while !text.is_char_boundary(end) { end -= 1; }
                text.truncate(end);
            }
            let result = AgentResult {
                id: a.id.clone(), name: a.name.clone(), turn, status: s.status,
                text, truncated, error: s.error, usage: s.usage, session: Some(a.session_ref.clone()), settled_at: at,
            };
            tx.execute("INSERT OR IGNORE INTO deliveries(id, worker_id, parent_id, turn, launch_n, settle_seq, payload, full_text, state) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                params![format!("{}/{launch}/{seq}", a.id), a.id.0, a.parent_id.as_ref().map(|p| &p.0), turn, launch, seq as i64, to_json(&result), s.text, DeliveryState::Pending])?;
            tx.commit()
        })
    }

    pub fn result(&self, id: &AgentId, full: bool) -> Result<Option<AgentResult>> {
        self.with(|c| c.query_row("SELECT payload, full_text FROM deliveries WHERE worker_id = ?1 ORDER BY turn DESC LIMIT 1", [&id.0], |r| {
            let mut result: AgentResult = from_json(&r.get::<_, String>(0)?)?;
            if full { result.text = r.get(1)?; result.truncated = false; }
            Ok(result)
        }).optional())
    }

    pub fn pending_deliveries(&self) -> Result<Vec<Delivery>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT id, parent_id, payload FROM deliveries WHERE state = ?1 ORDER BY rowid",
            )?;
            st.query_map([DeliveryState::Pending], |r| {
                let a: AgentResult = from_json(&r.get::<_, String>(2)?)?;
                Ok(Delivery {
                    id: DeliveryId(r.get(0)?),
                    parent_id: r.get::<_, Option<String>>(1)?.map(AgentId),
                    worker_id: a.id,
                    worker_name: a.name,
                    turn: a.turn,
                    status: a.status,
                    text: a.text,
                    truncated: a.truncated,
                    error: a.error,
                    usage: a.usage,
                    settled_at: a.settled_at,
                })
            })?
            .collect()
        })
    }

    /// Pending recipient work blocks idle parking, including reserved but
    /// unacknowledged result batches and request routes. Errors fail closed
    /// at the caller; there is no parallel delivery state.
    pub fn has_pending_delivery(&self, recipient: &AgentId) -> Result<bool> {
        Ok(self
            .pending_deliveries()?
            .iter()
            .any(|delivery| delivery.parent_id.as_ref() == Some(recipient))
            || self
                .pending_request_routes()?
                .iter()
                .any(|(parent, _)| parent == recipient))
    }

    pub fn delivery_state(&self, ids: &[DeliveryId], state: DeliveryState) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            for id in ids {
                tx.execute(
                    "UPDATE deliveries SET state = ?1 WHERE id = ?2 AND state = ?3",
                    params![state, id.0, DeliveryState::Pending],
                )?;
            }
            tx.commit()
        })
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

    pub(crate) fn insert_scheduled_agent(
        &self,
        a: &AgentRecord,
        repo: Option<&Path>,
        intent: Option<&crate::admission::LaunchIntent>,
    ) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            Self::insert_agent_on(&tx, a)?;
            Self::insert_admission_on(&tx, &a.id, repo, intent)?;
            tx.commit()
        })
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

    /// Apply an explicit configured name before actors start. Changing the
    /// display/lookup name never replaces a session, id, or parent link.
    /// Without an explicit setting, keep the persisted identity unchanged.
    pub(crate) fn configure_director_name(&self, name: Option<&str>) -> Result<()> {
        let Some(name) = name else { return Ok(()) };
        self.with_tx(|tx| {
            let directors = {
                let mut q = tx.prepare("SELECT * FROM agents WHERE role = ?1").map_err(ctx("registry"))?;
                q.query_map([to_json(&Role::Director)], AgentRecord::from_row)
                    .map_err(ctx("registry"))?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(ctx("registry"))?
            };
            if directors.len() > 1 {
                return Err("director.name: multiple global directors exist; refusing to rename an ambiguous director".into());
            }
            let conflicting: Option<String> = tx.query_row(
                "SELECT id FROM agents WHERE name = ?1", [name], |r| r.get(0),
            ).optional().map_err(ctx("registry"))?;
            if let Some(id) = conflicting
                && !directors.iter().any(|a| a.id.0 == id)
            {
                return Err(format!(
                    "director.name {name:?} is already used by agent {id}; choose another name or remove that agent first",
                ));
            }
            if let Some(mut director) = directors.into_iter().next()
                && director.name != name
            {
                director.spec.name = Some(name.to_owned());
                tx.execute(
                    "UPDATE agents SET name = ?1, spec = ?2, updated_at = ?3 WHERE id = ?4",
                    params![name, to_json(&director.spec), now_epoch_ms(), director.id.0],
                ).map_err(ctx("registry"))?;
            }
            Ok(())
        })
    }

    /// Atomically retire the current director, reparent its direct children,
    /// and insert the next global director without deleting either session.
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
            let count: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM agents WHERE role = ?1",
                    [to_json(&Role::Director)],
                    |row| row.get(0),
                )
                .map_err(ctx("registry"))?;
            if count != 1 {
                return Err("expected exactly one director to replace".into());
            }
            let mut old = tx
                .query_row(
                    "SELECT * FROM agents WHERE id = ?1",
                    [&old_id.0],
                    AgentRecord::from_row,
                )
                .map_err(ctx("registry"))?;
            if old.role != Role::Director {
                return Err("agent is no longer the global director".into());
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
            )
            .map_err(ctx("registry"))?;

            let children = {
                let mut statement = tx
                    .prepare("SELECT * FROM agents WHERE parent_id = ?1")
                    .map_err(ctx("registry"))?;
                statement
                    .query_map([&old_id.0], AgentRecord::from_row)
                    .map_err(ctx("registry"))?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(ctx("registry"))?
            };
            let child_ids = children.iter().map(|child| child.id.clone()).collect();
            for mut child in children {
                child.parent_id = Some(new.id.clone());
                child.depth = 1;
                child.spec.parent_id = Some(new.id.clone());
                tx.execute(
                    "UPDATE agents SET parent_id = ?1, depth = 1, spec = ?2,
                       updated_at = ?3 WHERE id = ?4",
                    params![new.id.0, to_json(&child.spec), now_epoch_ms(), child.id.0],
                )
                .map_err(ctx("registry"))?;
            }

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
            )
            .map_err(ctx("registry"))?;

            // Settled results already exist independently of agent rows.
            // Move their destination in the same transaction as child links.
            tx.execute(
                "UPDATE deliveries SET parent_id = ?1 WHERE parent_id = ?2",
                params![new.id.0, old_id.0],
            )
            .map_err(ctx("registry"))?;
            tx.execute("DELETE FROM admissions WHERE agent_id = ?1", [&old_id.0])
                .map_err(ctx("registry"))?;
            Self::insert_agent_on(tx, new).map_err(ctx("registry"))?;
            Self::insert_admission_on(tx, &new.id, repo, intent).map_err(ctx("registry"))?;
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

    /// Required-row lookup for RPC validation; optional reads keep using `agent`.
    /// Registry errors pass through unchanged, distinct from an absent row.
    pub(crate) fn require_agent(&self, id: &AgentId) -> Result<AgentRecord> {
        self.agent(id)?.ok_or_else(|| format!("unknown agent {id}"))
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
        self.with(|c| {
            c.execute(&sql, params![value, now_epoch_ms(), id.0])
                .map(drop)
        })
    }

    /// Durable FIFO intent and lifecycle change are one transaction. Admitted
    /// rows retain only the writer's repository key, never replayable work.
    pub(crate) fn schedule(
        &self,
        id: &AgentId,
        repo: Option<&Path>,
        intent: Option<&crate::admission::LaunchIntent>,
    ) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            tx.execute("DELETE FROM admissions WHERE agent_id = ?1", [&id.0])?;
            Self::insert_admission_on(&tx, id, repo, intent)?;
            tx.execute(
                "UPDATE agents SET lifecycle = ?1, run_status = ?2, updated_at = ?3 WHERE id = ?4",
                params![
                    to_json(&if intent.is_some() {
                        Lifecycle::Queued
                    } else {
                        Lifecycle::Starting
                    }),
                    to_json(&RunStatus::Starting),
                    now_epoch_ms(),
                    id.0
                ],
            )?;
            tx.commit()
        })
    }

    pub(crate) fn remember_repo(&self, id: &AgentId, repo: &Path) -> Result<()> {
        self.with(|c| c.execute(
            "INSERT INTO admissions(agent_id, repo_root) VALUES (?1, ?2) ON CONFLICT(agent_id) DO UPDATE SET repo_root = excluded.repo_root",
            params![id.0, repo.to_string_lossy()],
        ).map(drop))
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
            let mut st = c.prepare("SELECT agent_id, repo_root, intent FROM admissions WHERE intent IS NOT NULL ORDER BY seq")?;
            st.query_map([], |r| Ok((AgentId(r.get(0)?), r.get::<_, Option<String>>(1)?.map(PathBuf::from),
                from_json(&r.get::<_, String>(2)?)?)))?.collect()
        })
    }

    /// Rewrite a still-queued intent. False if it was admitted or cancelled.
    pub(crate) fn set_queued_intent(
        &self,
        id: &AgentId,
        intent: &crate::admission::LaunchIntent,
    ) -> Result<bool> {
        self.with(|c| {
            c.execute(
                "UPDATE admissions SET intent = ?1 WHERE agent_id = ?2 AND intent IS NOT NULL",
                params![to_json(intent), id.0],
            )
            .map(|n| n > 0)
        })
    }

    /// Messages a stopped queued agent still holds (`cancel_queued`).
    pub(crate) fn held_prompts(&self, id: &AgentId) -> Result<Vec<crate::admission::Prompt>> {
        self.with(|c| {
            c.query_row(
                "SELECT prompts FROM held_prompts WHERE agent_id = ?1",
                [&id.0],
                |r| from_json(&r.get::<_, String>(0)?),
            )
            .optional()
            .map(Option::unwrap_or_default)
        })
    }

    /// Replace the held messages; an empty list deletes the row.
    pub(crate) fn set_held_prompts(
        &self,
        id: &AgentId,
        prompts: &[crate::admission::Prompt],
    ) -> Result<()> {
        self.with(|c| {
            if prompts.is_empty() {
                c.execute("DELETE FROM held_prompts WHERE agent_id = ?1", [&id.0])
            } else {
                c.execute(
                    "INSERT OR REPLACE INTO held_prompts(agent_id, prompts) VALUES (?1, ?2)",
                    params![id.0, to_json(&prompts)],
                )
            }
            .map(drop)
        })
    }

    pub(crate) fn clear_admission(&self, id: &AgentId, lifecycle: &Lifecycle) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            tx.execute(
                "UPDATE admissions SET intent = NULL WHERE agent_id = ?1",
                [&id.0],
            )?;
            tx.execute(
                "UPDATE agents SET lifecycle = ?1, updated_at = ?2, run_status = ?4 WHERE id = ?3",
                params![
                    to_json(lifecycle),
                    now_epoch_ms(),
                    id.0,
                    to_json(&if *lifecycle == Lifecycle::Starting {
                        RunStatus::Starting
                    } else {
                        RunStatus::Idle
                    })
                ],
            )?;
            tx.commit()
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
        self.with(|c| {
            c.execute(
                "INSERT INTO attach_leases(lease_id, agent_id, payload) VALUES (?1, ?2, ?3)
             ON CONFLICT(lease_id) DO UPDATE SET payload = excluded.payload",
                params![lease.status.lease_id, id.0, to_json(lease)],
            )
            .map(drop)
        })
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
                        // An agent's message previews as `from <name>: <body>`,
                        // not its envelope's opening tag.
                        text: crate::delivery::queued_text(&q.text)
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .chars()
                            .take(QUEUED_PREVIEW)
                            .collect(),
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
        let mut map = self.stale.lock().unwrap();
        let entry = map.entry(id.clone()).or_default();
        std::mem::replace(&mut entry.stale, stale) != stale
    }

    /// Set or clear the owner-facing notice of the last update-stale.
    pub fn set_workspace_notice(&self, id: &WorkspaceId, notice: Option<String>) -> bool {
        let mut map = self.stale.lock().unwrap();
        let entry = map.entry(id.clone()).or_default();
        std::mem::replace(&mut entry.notice, notice.clone()) != notice
    }

    /// Whether the owner's (human) steering message waits in the agent's
    /// harness queue, i.e. arrives once its current tool call returns.
    pub fn owner_steer_queued(&self, id: &AgentId) -> bool {
        self.live.lock().unwrap().get(id).is_some_and(|live| {
            live.queued
                .iter()
                .any(|q| !q.follow_up && q.origin == Some(Origin::Human))
        })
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
        let changed =
            !live.status.is_empty() || !live.widgets.is_empty() || !live.queued.is_empty();
        live.status.clear();
        live.widgets.clear();
        live.queued.clear();
        changed
    }

    pub fn set_usage(&self, id: &AgentId, u: &UsageSnapshot) -> Result<()> {
        self.set(id, "usage", Some(to_json(u)))
    }

    pub fn set_cwd(&self, id: &AgentId, cwd: &Path, ws: Option<&WorkspaceId>) -> Result<()> {
        self.set(id, "cwd", Some(cwd.to_string_lossy().into_owned()))?;
        self.set(id, "workspace_id", ws.map(|w| w.0.clone()))
    }

    pub fn insert_launch(&self, id: &AgentId, n: u32) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO launches(agent_id, n, started_at) VALUES (?1, ?2, ?3)",
                params![id.0, n, now_epoch_ms()],
            )
            .map(drop)
        })
    }

    pub fn set_launch_shim(
        &self,
        id: &AgentId,
        n: u32,
        sock: &Path,
        shim: i32,
        child: i32,
    ) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE launches SET shim_sock = ?1, shim_pid = ?2, child_pid = ?3
                 WHERE agent_id = ?4 AND n = ?5",
                params![sock.to_string_lossy(), shim, child, id.0, n],
            )
            .map(drop)
        })
    }

    pub fn set_last_seq(&self, id: &AgentId, n: u32, seq: u64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE launches SET last_seq = ?1 WHERE agent_id = ?2 AND n = ?3 AND last_seq < ?1",
                params![seq as i64, id.0, n],
            )
            .map(drop)
        })
    }

    pub fn set_launch_exit(&self, id: &AgentId, n: u32, exit: &serde_json::Value) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE launches SET exit = ?1 WHERE agent_id = ?2 AND n = ?3",
                params![exit.to_string(), id.0, n],
            )
            .map(drop)
        })
    }

    pub fn launches(&self, id: &AgentId) -> Result<Vec<LaunchRecord>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT n, shim_sock, last_seq, exit FROM launches WHERE agent_id = ?1 ORDER BY n",
            )?;
            st.query_map([&id.0], LaunchRecord::from_row)?.collect()
        })
    }

    /// Only the current launch is needed at startup, regardless of lifetime history.
    pub fn latest_launch(&self, id: &AgentId) -> Result<Option<LaunchRecord>> {
        self.with(|c| {
            c.query_row(
                "SELECT n, shim_sock, last_seq, exit FROM launches WHERE agent_id = ?1 ORDER BY n DESC LIMIT 1",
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
        self.with(|c| {
            c.execute(
                "UPDATE requests SET state = ?1 WHERE agent_id = ?2 AND state IN (?3, ?4)",
                params![
                    RequestState::Expired,
                    id.0,
                    RequestState::Open,
                    RequestState::Answering
                ],
            )
            .map(drop)
        })
    }

    /// Delete only registry metadata. Harness sessions and workspaces are separate.
    pub fn remove_agent(&self, id: &AgentId) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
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
            ] {
                tx.execute(&format!("DELETE FROM {table} WHERE agent_id = ?1"), [&id.0])?;
            }
            tx.execute("DELETE FROM deliveries WHERE worker_id = ?1", [&id.0])?;
            tx.execute("DELETE FROM agents WHERE id = ?1", [&id.0])?;
            tx.commit()
        })
    }

    pub fn insert_workspace(&self, w: &WorkspaceRecord) -> Result<()> {
        self.with(|c| {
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
            )
            .map(drop)
        })
    }

    pub fn set_workspace_created(
        &self,
        id: &WorkspaceId,
        base_commit: &str,
        colocated: bool,
    ) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE workspaces SET state = ?1, owned = 1, base_commit = ?2, colocated = ?3 WHERE id = ?4",
                params![WorkspaceState::Active, base_commit, colocated, id.0],
            )
            .map(drop)
        })
    }

    pub fn set_workspace_state(&self, id: &WorkspaceId, state: WorkspaceState) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE workspaces SET state = ?1 WHERE id = ?2",
                params![state, id.0],
            )
            .map(drop)
        })
    }

    pub fn set_workspace_base(&self, id: &WorkspaceId, base: &str) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE workspaces SET base = ?1 WHERE id = ?2",
                params![base, id.0],
            )
            .map(drop)
        })
    }

    pub fn set_workspace_diffstat(&self, id: &WorkspaceId, diffstat: &Diffstat) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT INTO workspace_stats(workspace_id, diffstat) VALUES (?1, ?2)
                 ON CONFLICT(workspace_id) DO UPDATE SET diffstat = excluded.diffstat",
                params![id.0, to_json(diffstat)],
            )
            .map(drop)
        })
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
                WorkspaceState::from_row(r)?;
                r.get("jj_name")
            })?
            .collect()
        })
    }

    pub fn workspace(&self, id: &WorkspaceId) -> Result<Option<WorkspaceRecord>> {
        self.with(|c| {
            c.query_row(
                "SELECT id, repo_root, path, jj_name, base, base_commit, colocated, state, owned
                 FROM workspaces WHERE id = ?1",
                [&id.0],
                |r| {
                    Ok(WorkspaceRecord {
                        id: WorkspaceId(r.get(0)?),
                        repo_root: PathBuf::from(r.get::<_, String>(1)?),
                        path: PathBuf::from(r.get::<_, String>(2)?),
                        jj_name: r.get(3)?,
                        base: r.get(4)?,
                        base_commit: r.get(5)?,
                        colocated: r.get(6)?,
                        state: WorkspaceState::from_row(r)?,
                        owned: r.get(8)?,
                    })
                },
            )
            .optional()
        })
    }

    /// Records an open request; replaying the same request is a no-op.
    pub fn open_request(&self, req: &InteractionRequest, launch: u32) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            tx.execute(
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
            // Replayed open events keep their original route state; only a
            // request without a route record gets one pending parent delivery.
            tx.execute(
                "INSERT OR IGNORE INTO request_routes(request_id, state) VALUES (?1, ?2)",
                params![req.id.0, RouteState::Pending],
            )?;
            tx.commit()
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
        self.with(|c| {
            c.execute(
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
            )
            .map(drop)
        })
    }

    pub fn close_request(&self, id: &RequestId, outcome: CloseOutcome) -> Result<()> {
        self.with(|c| {
            c.execute(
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
            .map(drop)
        })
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
                        RequestState::from_row(r)?,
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
            .and_then(|id| self.stale.lock().unwrap().get(id).cloned())
            .unwrap_or_default();
        Ok(AgentRow {
            id: a.id.clone(),
            name: a.name.clone(),
            role: a.role,
            parent_id: a.parent_id.clone(),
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
            lifecycle: a.lifecycle.clone(),
            status: a.run_status,
            usage: a.usage.clone(),
            open_requests: open,
            subagents_running: 0,
            last_activity: match &a.lifecycle {
                Lifecycle::Parked { auto: Some(info) } => Some(LastActivity {
                    at: info.at,
                    summary: format!("Auto-parked after {}m idle", info.idle_minutes),
                }),
                _ => None,
            },
            diffstat,
            jj_workspace: ws.filter(|w| w.state.is_active()).map(|w| w.jj_name),
            workspace_stale: stale.stale,
            workspace_notice: stale.notice,
            extension_status: live.status,
            widgets: live.widgets.into_values().collect(),
            queued: live.queued,
            held: self.held_prompts(&a.id)?.len() as u32,
        })
    }
}

#[cfg(test)]
#[path = "registry_state_tests.rs"]
mod state_tests;

#[cfg(test)]
mod tests {
    use super::*;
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
            owned: false,
            state: WorkspaceState::Creating,
        }
    }

    #[test]
    fn required_agent_lookup_preserves_rows_absence_and_registry_errors() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        let agent = record("A1", "worker");
        reg.insert_agent(&agent).unwrap();
        let loaded = reg.require_agent(&agent.id).unwrap();
        assert_eq!(
            format!("{loaded:?}"),
            format!("{:?}", reg.agent(&agent.id).unwrap().unwrap())
        );
        let missing = AgentId("missing".into());
        assert!(reg.agent(&missing).unwrap().is_none());
        assert_eq!(
            reg.require_agent(&missing).unwrap_err(),
            "unknown agent missing"
        );

        // A malformed existing row is a registry error, not an unknown id.
        reg.with(|conn| conn.execute("UPDATE agents SET spec = 'not json' WHERE id = 'A1'", []))
            .unwrap();
        let expected = reg.agent(&agent.id).unwrap_err();
        assert!(expected.starts_with("registry: "));
        assert_eq!(reg.require_agent(&agent.id).unwrap_err(), expected);

        reg.with(|conn| conn.execute_batch("DROP TABLE agents"))
            .unwrap();
        assert_eq!(
            reg.require_agent(&missing).unwrap_err(),
            reg.agent(&missing).unwrap_err()
        );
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
        assert_eq!(reg.workspace_jj_names().unwrap(), [ws.jj_name.clone()]);
        assert!(reg.row(&agent).unwrap().jj_workspace.is_none());

        reg.set_workspace_created(&ws.id, "fixed-base", true)
            .unwrap();
        ws.state = WorkspaceState::Active;
        ws.owned = true;
        ws.base_commit = Some("fixed-base".into());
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
        drop(reg);
        let reg = Registry::open(&path).unwrap();
        assert_eq!(reg.workspace(&ws.id).unwrap(), Some(ws.clone()));
        assert!(reg.workspace_diffstat(&ws.id).unwrap().is_some());
        reg.set_workspace_stale(&ws.id, true);
        reg.set_workspace_notice(&ws.id, Some("kept edits".into()));
        reg.forget_workspace(&ws.id).unwrap();
        ws.state = WorkspaceState::Forgotten;
        assert_eq!(reg.workspace(&ws.id).unwrap(), Some(ws.clone()));
        assert!(reg.workspace_diffstat(&ws.id).unwrap().is_none());
        assert!(reg.workspace_jj_names().unwrap().is_empty());
        let row = reg.row(&agent).unwrap();
        assert!(row.jj_workspace.is_none());
        assert!(!row.workspace_stale);
        assert!(row.workspace_notice.is_none());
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
            "1"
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
            // Simulate schema-1 rows written before the enum existed.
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
            // Do not migrate, repair, or discard a schema-1 DB with a bad row.
            reg = Registry::open(&path).unwrap();
            for error in [
                reg.workspace(&ws.id).unwrap_err(),
                reg.workspace_jj_names().unwrap_err(),
            ] {
                assert!(error.contains("workspace ws-legacy"), "{error}");
                assert!(error.contains("workspaces.state"), "{error}");
                assert!(error.contains(&format!("{invalid:?}")), "{error}");
                assert!(
                    error.contains("expected creating, active, failed or forgotten"),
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
                "deliveries",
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

        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        let old = director("D", "director");
        let worker = record("W", "worker");
        let next = director("N", "next");
        let intent = crate::admission::LaunchIntent {
            prepare: true,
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
        reg.schedule(&worker.id, Some(&repo), None).unwrap();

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
    fn director_transaction_preserves_domain_errors_and_rolls_back_writes() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        let before = director_state(&reg);
        let error = reg
            .with_tx::<()>(|tx| {
                tx.execute("INSERT INTO meta VALUES ('test', 'uncommitted')", [])
                    .map_err(ctx("registry"))?;
                Err("director.name: rename refused".into())
            })
            .unwrap_err();
        assert_eq!(error, "director.name: rename refused");
        assert_eq!(director_state(&reg), before, "refusals roll back writes");

        let value = reg
            .with_tx(|tx| {
                tx.execute("INSERT INTO meta VALUES ('test', 'committed')", [])
                    .map_err(ctx("registry"))?;
                Ok(42)
            })
            .unwrap();
        assert_eq!(value, 42);
        assert_eq!(
            reg.with(
                |c| c.query_row("SELECT value FROM meta WHERE key = 'test'", [], |r| r
                    .get::<_, String>(0))
            )
            .unwrap(),
            "committed"
        );
    }

    #[test]
    fn director_rename_refusals_preserve_errors_and_all_persisted_state() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        reg.insert_agent(&director("D", "director")).unwrap();
        reg.insert_agent(&record("W", "Demi")).unwrap();
        let before = director_state(&reg);
        assert_eq!(
            reg.configure_director_name(Some("Demi")).unwrap_err(),
            "director.name \"Demi\" is already used by agent W; choose another name or remove that agent first"
        );
        assert_eq!(director_state(&reg), before);

        reg.insert_agent(&director("D2", "other")).unwrap();
        let before = director_state(&reg);
        assert_eq!(
            reg.configure_director_name(Some("Envoy")).unwrap_err(),
            "director.name: multiple global directors exist; refusing to rename an ambiguous director"
        );
        assert_eq!(director_state(&reg), before);
    }

    #[test]
    fn director_replacement_refusals_preserve_errors_and_all_persisted_state() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        let old = director("D", "director");
        let next = director("N", "next");
        let stale = record("W", "worker");
        reg.insert_agent(&stale).unwrap();
        let before = director_state(&reg);
        assert_eq!(
            reg.replace_director(&old.id, &next, None, None)
                .unwrap_err(),
            "expected exactly one director to replace"
        );
        assert_eq!(director_state(&reg), before);

        reg.insert_agent(&old).unwrap();
        let before = director_state(&reg);
        assert_eq!(
            reg.replace_director(&stale.id, &next, None, None)
                .unwrap_err(),
            "agent is no longer the global director"
        );
        assert_eq!(director_state(&reg), before);

        reg.insert_agent(&director("D2", "other")).unwrap();
        let before = director_state(&reg);
        assert_eq!(
            reg.replace_director(&old.id, &next, None, None)
                .unwrap_err(),
            "expected exactly one director to replace"
        );
        assert_eq!(director_state(&reg), before);
    }

    #[test]
    fn director_replacement_sql_failure_rolls_back_retirement_children_routes_and_admissions() {
        use demi_adapters::driver::Settlement;
        use demi_protocol::delivery::TurnStatus;
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        let old = director("D", "director");
        reg.insert_scheduled_agent(&old, Some(Path::new("/repo")), None)
            .unwrap();
        let mut child = record("W", "child");
        child.parent_id = Some(old.id.clone());
        child.spec.parent_id = child.parent_id.clone();
        reg.insert_agent(&child).unwrap();
        let request: InteractionRequest = serde_json::from_value(json!({
            "id":"question", "agentId":child.id, "createdAt":1, "nativeId":"ui-1",
            "body":{"kind":"elicitation", "request":{
                "mode":"form", "sessionId":"test", "message":"Which?",
                "requestedSchema":{"type":"object", "properties":{}}
            }}
        }))
        .unwrap();
        reg.open_request(&request, 1).unwrap();
        reg.mark_request_routes_delivered(&[request.id]).unwrap();
        reg.settle(
            &child,
            1,
            1,
            Timestamp(2),
            Settlement {
                status: TurnStatus::Done,
                text: "result".into(),
                error: None,
                usage: None,
            },
        )
        .unwrap();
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
    fn round_trips_agents_launches_and_names() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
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
    fn launch_queries_preserve_order_nulls_values_and_malformed_exit_errors() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        let id = AgentId::from("A");
        let other = AgentId::from("B");
        assert_eq!(reg.launches(&id).unwrap(), vec![]);
        assert_eq!(reg.latest_launch(&id).unwrap(), None);

        // Insert out of order, with a different agent's row interleaved.
        reg.insert_launch(&id, 3).unwrap();
        reg.insert_launch(&other, 4).unwrap();
        reg.insert_launch(&id, 1).unwrap();
        reg.set_launch_shim(&id, 1, Path::new("/socket"), 10, 11)
            .unwrap();
        reg.set_last_seq(&id, 1, 42).unwrap();
        let exit = serde_json::json!({"code": 7, "signal": null});
        reg.set_launch_exit(&id, 1, &exit).unwrap();
        let first = LaunchRecord {
            n: 1,
            shim_sock: Some(PathBuf::from("/socket")),
            last_seq: 42,
            exit: Some(exit),
        };
        let latest = LaunchRecord {
            n: 3,
            shim_sock: None,
            last_seq: 0,
            exit: None,
        };
        assert_eq!(
            reg.launches(&id).unwrap(),
            vec![first.clone(), latest.clone()]
        );
        assert_eq!(reg.latest_launch(&id).unwrap(), Some(latest));

        reg.set_launch_shim(&id, 3, Path::new("/latest"), 12, 13)
            .unwrap();
        reg.set_launch_exit(&id, 3, &serde_json::Value::Null)
            .unwrap();
        // Preserve the existing signed-to-unsigned cast even for a corrupt sequence.
        reg.with(|c| {
            c.execute(
                "UPDATE launches SET last_seq = -1 WHERE agent_id = ?1 AND n = 3",
                [&id.0],
            )
        })
        .unwrap();
        let latest = LaunchRecord {
            n: 3,
            shim_sock: Some(PathBuf::from("/latest")),
            last_seq: u64::MAX,
            exit: Some(serde_json::Value::Null),
        };
        assert_eq!(reg.launches(&id).unwrap(), vec![first, latest.clone()]);
        assert_eq!(reg.latest_launch(&id).unwrap(), Some(latest));

        // A corrupt older row breaks the list but not the latest-only query.
        reg.with(|c| {
            c.execute(
                "UPDATE launches SET exit = '{' WHERE agent_id = ?1 AND n = 1",
                [&id.0],
            )
        })
        .unwrap();
        let list_error = reg.launches(&id).unwrap_err();
        assert_eq!(
            list_error,
            "registry: Conversion error from type Text at index: 0, EOF while parsing an object at line 1 column 1"
        );
        assert!(reg.latest_launch(&id).unwrap().is_some());

        reg.with(|c| {
            c.execute(
                "UPDATE launches SET exit = '{' WHERE agent_id = ?1 AND n = 3",
                [&id.0],
            )
        })
        .unwrap();
        assert_eq!(reg.latest_launch(&id).unwrap_err(), list_error);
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
                "1"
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
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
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
    fn unknown_schema_versions_are_renamed_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demi.db");
        {
            let reg = Registry::open(&path).unwrap();
            reg.insert_agent(&record("A", "w1")).unwrap();
            reg.with(|c| {
                c.execute(
                    "UPDATE meta SET value = '0' WHERE key = 'schema_version'",
                    [],
                )
            })
            .unwrap();
        }
        let reg = Registry::open(&path).unwrap();
        assert!(reg.agents().unwrap().is_empty());
        let aside: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("demi.db.0.") && n.ends_with(".old"))
            .collect();
        assert_eq!(aside.len(), 1, "the old database is kept");
    }
}
