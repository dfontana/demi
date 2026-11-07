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
use rusqlite::{Connection, OptionalExtension, Row, params};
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
    pub child_pid: Option<i32>,
    pub last_seq: u64,
    pub exit: Option<serde_json::Value>,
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
    /// `creating` (intent written, jj not yet run), `active`, `failed`,
    /// `forgotten`.
    pub state: String,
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
                    now().0 as i64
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
             SELECT id, 'pending' FROM requests WHERE state = 'open'",
            [],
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
            tx.execute("INSERT OR IGNORE INTO deliveries(id, worker_id, parent_id, turn, launch_n, settle_seq, payload, full_text, state) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'pending')",
                params![format!("{}/{launch}/{seq}", a.id), a.id.0, a.parent_id.as_ref().map(|p| &p.0), turn, launch, seq as i64, to_json(&result), s.text])?;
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
            let mut st = c.prepare("SELECT id, parent_id, payload FROM deliveries WHERE state = 'pending' ORDER BY rowid")?;
            st.query_map([], |r| {
                let a: AgentResult = from_json(&r.get::<_, String>(2)?)?;
                Ok(Delivery { id: DeliveryId(r.get(0)?), parent_id: r.get::<_, Option<String>>(1)?.map(AgentId), worker_id: a.id, worker_name: a.name,
                    turn: a.turn, status: a.status, text: a.text, truncated: a.truncated, error: a.error, usage: a.usage, settled_at: a.settled_at })
            })?.collect()
        })
    }

    pub fn delivery_state(&self, ids: &[DeliveryId], state: &str) -> Result<()> {
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            for id in ids {
                tx.execute(
                    "UPDATE deliveries SET state = ?1 WHERE id = ?2 AND state = 'pending'",
                    params![state, id.0],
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
            tx.execute(
                "INSERT INTO admissions(agent_id, repo_root, intent) VALUES (?1, ?2, ?3)",
                params![
                    a.id.0,
                    repo.map(|p| p.to_string_lossy()),
                    intent.map(to_json)
                ],
            )?;
            tx.commit()
        })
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
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            let directors = {
                let mut q = tx.prepare("SELECT * FROM agents WHERE role = ?1")?;
                q.query_map([to_json(&Role::Director)], AgentRecord::from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            if directors.len() > 1 {
                return Err(rusqlite::Error::InvalidParameterName(
                    "director.name: multiple global directors exist; refusing to rename an ambiguous director".into(),
                ));
            }
            let conflicting: Option<String> = tx.query_row(
                "SELECT id FROM agents WHERE name = ?1", [name], |r| r.get(0),
            ).optional()?;
            if let Some(id) = conflicting
                && !directors.iter().any(|a| a.id.0 == id)
            {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "director.name {name:?} is already used by agent {id}; choose another name or remove that agent first",
                )));
            }
            if let Some(mut director) = directors.into_iter().next()
                && director.name != name
            {
                director.spec.name = Some(name.to_owned());
                tx.execute(
                    "UPDATE agents SET name = ?1, spec = ?2, updated_at = ?3 WHERE id = ?4",
                    params![name, to_json(&director.spec), now().0 as i64, director.id.0],
                )?;
            }
            tx.commit()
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
        self.with(|c| {
            let tx = c.unchecked_transaction()?;
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM agents WHERE role = ?1",
                [to_json(&Role::Director)],
                |row| row.get(0),
            )?;
            if count != 1 {
                return Err(rusqlite::Error::InvalidParameterName(
                    "expected exactly one director to replace".into(),
                ));
            }
            let mut old = tx.query_row(
                "SELECT * FROM agents WHERE id = ?1",
                [&old_id.0],
                AgentRecord::from_row,
            )?;
            if old.role != Role::Director {
                return Err(rusqlite::Error::InvalidParameterName(
                    "agent is no longer the global director".into(),
                ));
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
                    now().0 as i64,
                    old_id.0,
                ],
            )?;

            let children = {
                let mut statement = tx.prepare("SELECT * FROM agents WHERE parent_id = ?1")?;
                statement
                    .query_map([&old_id.0], AgentRecord::from_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            let child_ids = children.iter().map(|child| child.id.clone()).collect();
            for mut child in children {
                child.parent_id = Some(new.id.clone());
                child.depth = 1;
                child.spec.parent_id = Some(new.id.clone());
                tx.execute(
                    "UPDATE agents SET parent_id = ?1, depth = 1, spec = ?2,
                       updated_at = ?3 WHERE id = ?4",
                    params![new.id.0, to_json(&child.spec), now().0 as i64, child.id.0],
                )?;
            }

            // Questions the retired director received but nobody answered
            // are still open: offer them to the new director too.
            tx.execute(
                "UPDATE request_routes SET state = 'pending'
                 WHERE state = 'delivered' AND request_id IN (
                   SELECT req.id FROM requests req JOIN agents child ON child.id = req.agent_id
                   WHERE req.state = 'open' AND child.parent_id = ?1)",
                [&new.id.0],
            )?;

            // Settled results already exist independently of agent rows.
            // Move their destination in the same transaction as child links.
            tx.execute(
                "UPDATE deliveries SET parent_id = ?1 WHERE parent_id = ?2",
                params![new.id.0, old_id.0],
            )?;
            tx.execute("DELETE FROM admissions WHERE agent_id = ?1", [&old_id.0])?;
            Self::insert_agent_on(&tx, new)?;
            tx.execute(
                "INSERT INTO admissions(agent_id, repo_root, intent) VALUES (?1, ?2, ?3)",
                params![
                    new.id.0,
                    repo.map(|p| p.to_string_lossy()),
                    intent.map(to_json)
                ],
            )?;
            tx.commit()?;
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
                params![model, to_json(&spec), now().0 as i64, id.0],
            )
            .map(drop)
        })
    }

    fn set(&self, id: &AgentId, column: &str, value: Option<String>) -> Result<()> {
        // `column` is always a literal from this module.
        let sql = format!("UPDATE agents SET {column} = ?1, updated_at = ?2 WHERE id = ?3");
        self.with(|c| {
            c.execute(&sql, params![value, now().0 as i64, id.0])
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
            tx.execute(
                "INSERT INTO admissions(agent_id, repo_root, intent) VALUES (?1, ?2, ?3)",
                params![id.0, repo.map(|p| p.to_string_lossy()), intent.map(to_json)],
            )?;
            tx.execute(
                "UPDATE agents SET lifecycle = ?1, run_status = ?2, updated_at = ?3 WHERE id = ?4",
                params![
                    to_json(&if intent.is_some() {
                        Lifecycle::Queued
                    } else {
                        Lifecycle::Starting
                    }),
                    to_json(&RunStatus::Starting),
                    now().0 as i64,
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
                    now().0 as i64,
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
        self.set(id, "stop_intent", mode.as_ref().map(to_json))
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
                params![id.0, n, now().0 as i64],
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
                "SELECT n, shim_sock, last_seq, exit, child_pid FROM launches WHERE agent_id = ?1 ORDER BY n",
            )?;
            st.query_map([&id.0], |r| {
                Ok(LaunchRecord {
                    n: r.get(0)?,
                    shim_sock: r.get::<_, Option<String>>(1)?.map(PathBuf::from),
                    child_pid: r.get(4)?,
                    last_seq: r.get::<_, i64>(2)? as u64,
                    exit: r
                        .get::<_, Option<String>>(3)?
                        .map(|s| from_json(&s))
                        .transpose()?,
                })
            })?
            .collect()
        })
    }

    /// Only the current launch is needed at startup, regardless of lifetime history.
    pub fn latest_launch(&self, id: &AgentId) -> Result<Option<LaunchRecord>> {
        self.with(|c| {
            c.query_row(
                "SELECT n, shim_sock, last_seq, exit, child_pid FROM launches WHERE agent_id = ?1 ORDER BY n DESC LIMIT 1",
                [&id.0],
                |r| Ok(LaunchRecord {
                    n: r.get(0)?,
                    shim_sock: r.get::<_, Option<String>>(1)?.map(PathBuf::from),
                    child_pid: r.get(4)?,
                    last_seq: r.get::<_, i64>(2)? as u64,
                    exit: opt_json(r.get(3)?)?,
                }),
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
                "UPDATE requests SET state = 'expired' WHERE agent_id = ?1 AND state IN ('open', 'answering')",
                [&id.0],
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
                    now().0 as i64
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
                "UPDATE workspaces SET state = 'active', owned = 1, base_commit = ?1, colocated = ?2 WHERE id = ?3",
                params![base_commit, colocated, id.0],
            )
            .map(drop)
        })
    }

    pub fn set_workspace_state(&self, id: &WorkspaceId, state: &str) -> Result<()> {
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
                "UPDATE workspaces SET state = 'forgotten' WHERE id = ?1",
                [&id.0],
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
            let mut q = c.prepare("SELECT jj_name FROM workspaces WHERE state != 'forgotten'")?;
            q.query_map([], |r| r.get(0))?.collect()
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
                        state: r.get(7)?,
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
                 VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6)",
                params![
                    req.id.0,
                    req.agent_id.0,
                    launch,
                    req.native_id,
                    to_json(req),
                    req.created_at.0 as i64
                ],
            )?;
            // Replayed open events keep their original route state; only a
            // request without a route record gets one pending parent delivery.
            tx.execute(
                "INSERT OR IGNORE INTO request_routes(request_id, state) VALUES (?1, 'pending')",
                [&req.id.0],
            )?;
            tx.commit()
        })
    }

    /// Atomically reserves an open request for the first answer. The actor
    /// commits/reverts this intent around its serialized harness write.
    pub fn claim_request_answer(&self, id: &RequestId) -> Result<bool> {
        self.with(|c| {
            c.execute(
                "UPDATE requests SET state = 'answering' WHERE id = ?1 AND state = 'open'",
                [&id.0],
            )
            .map(|changed| changed == 1)
        })
    }

    pub fn finish_request_answer(&self, id: &RequestId, accepted: bool) -> Result<()> {
        self.with(|c| {
            c.execute(
                "UPDATE requests SET state = ?1 WHERE id = ?2 AND state = 'answering'",
                params![if accepted { "answered" } else { "open" }, id.0],
            )
            .map(drop)
        })
    }

    pub fn close_request(&self, id: &RequestId, outcome: CloseOutcome) -> Result<()> {
        self.with(|c| {
            c.execute(
                // A request can be answered just before Pi reports its close.
                // Keep first-answer state and never overwrite a later outcome.
                "UPDATE requests SET state = ?1 WHERE id = ?2 AND state IN ('open', 'answering')",
                params![to_json(&outcome).trim_matches('"'), id.0],
            )
            .map(drop)
        })
    }

    /// A request and its state (`open`, `answered`, `cancelled`, `expired`).
    pub fn request(&self, id: &RequestId) -> Result<Option<(InteractionRequest, String)>> {
        self.with(|c| {
            c.query_row(
                "SELECT payload, state FROM requests WHERE id = ?1",
                [&id.0],
                |r| Ok((from_json(&r.get::<_, String>(0)?)?, r.get(1)?)),
            )
            .optional()
        })
    }

    pub fn open_requests(&self, agent: Option<&AgentId>) -> Result<Vec<InteractionRequest>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT payload FROM requests WHERE state = 'open' AND (?1 IS NULL OR agent_id = ?1)
                 ORDER BY created_at, id",
            )?;
            st.query_map([agent.map(|a| &a.0)], |r| {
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
                 WHERE route.state = 'pending' AND req.state = 'open'
                 ORDER BY req.created_at, req.id",
            )?;
            st.query_map([], |r| {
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
                    "UPDATE request_routes SET state = 'delivered' WHERE request_id = ?1 AND state = 'pending'",
                    [&id.0],
                )?;
            }
            tx.commit()
        })
    }

    pub fn row(&self, a: &AgentRecord) -> Result<AgentRow> {
        let open: u32 = self.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM requests WHERE state = 'open' AND agent_id = ?1",
                [&a.id.0],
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
            jj_workspace: ws.filter(|w| w.state == "active").map(|w| w.jj_name),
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
    fn auto_park_reason_activity_and_inflight_intent_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(&dir.path().join("demi.db")).unwrap();
        let agent = record("A", "w1");
        reg.insert_agent(&agent).unwrap();

        // Legacy in-progress manual stops remain readable.
        reg.set_stop_intent(&agent.id, Some(StopMode::Park))
            .unwrap();
        let intent = reg.agent(&agent.id).unwrap().unwrap().stop_intent.unwrap();
        assert_eq!(intent.mode, StopMode::Park);
        assert!(intent.auto_park.is_none());

        let info = AutoPark {
            idle_minutes: 1,
            at: Timestamp(42_000),
        };
        reg.set_auto_park_intent(&agent.id, &info).unwrap();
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
