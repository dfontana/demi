//! SQLite-backed durable agent state. Every transition runs on the database worker.
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tokio_rusqlite::{
    Connection,
    rusqlite::{self, OptionalExtension, Transaction, params},
};
use uuid::Uuid;

use crate::model::{
    Agent, AgentState, Command, Event, Mail, Message, Receipt, SearchHit, Snapshot, Work,
};

mod approval;
mod approval_calls;
mod client;
pub(crate) mod compaction;
mod context;
mod control_result;
mod conversation;
mod delegation;
mod ledger;
mod managed_workspace;
mod native;
mod native_policy;
#[cfg(test)]
mod preparation_tests;
mod recovery;
mod tasks;
mod workspace_registry;
pub use approval::{
    ApprovalDecision, ApprovalRequest, ApprovedDispatch, EffectGrant, EffectKind, PendingApproval,
};
pub use approval_calls::{ApprovalProposal, ParkedApproval, ParkedDispatch, WriteProposal};
pub use delegation::RootPolicy;
pub use native::{NativeDispatch, WorkspaceGrant};
pub(crate) use native_policy::is_control_operation;
pub use workspace_registry::WorkspaceRegistration;

type NativeCapacity = std::sync::Mutex<Option<(usize, Arc<tokio::sync::Semaphore>)>>;

#[derive(Clone)]
pub struct Store {
    db: Connection,
    // Never unlink: a waiting opener may already hold an fd to this inode.
    _lock: Option<Arc<LockLease>>,
    supervisor_running: Arc<AtomicBool>,
    // Detached blocking workers outlive supervisors. Share capacity across generations.
    native_capacity: Arc<NativeCapacity>,
    identity: Arc<()>,
}

/// Opaque host-only run handle. Never pass it to a provider or model payload.
/// Public `Work` fields are only a snapshot, not an authorization credential.
pub struct RunAuthority {
    identity: Arc<()>,
    run_id: String,
    agent_id: String,
    generation: i64,
}

// A cancelled call_raw future leaves its already-enqueued SQLite work running. Keep
// the file lock through the worker's close, not just through the last Store handle.
struct LockLease {
    db: Connection,
    file: Option<Arc<File>>,
}

impl Drop for LockLease {
    fn drop(&mut self) {
        let db = self.db.clone();
        let file = self.file.take().expect("lock file present");
        // Drop must not block an async executor waiting for the SQLite worker.
        // Use a separate runtime solely to await the worker's close barrier.
        let retained = Arc::clone(&file);
        let result = std::thread::Builder::new()
            .name("demi-db-close".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread().build();
                match runtime {
                    Ok(runtime) => {
                        if let Err(error) = runtime.block_on(db.close()) {
                            // Never allow another opener while this connection may still live.
                            eprintln!("database close failed, retaining lock: {error}");
                            std::mem::forget(retained);
                        }
                    }
                    Err(error) => {
                        eprintln!("database close runtime failed, retaining lock: {error}");
                        std::mem::forget(retained);
                    }
                }
            });
        if let Err(error) = result {
            // Thread creation failed; the worker may still drain queued writes.
            eprintln!("database close thread failed, retaining lock: {error}");
            std::mem::forget(file);
        }
    }
}

impl Store {
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_owned();
        // Canonicalize before deriving the lock name, including when the DB does not exist.
        // The locking and filesystem operations must not block the async executor.
        let (path, lock) = tokio::task::spawn_blocking(move || -> Result<(PathBuf, File)> {
            let absolute = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()?.join(path)
            };
            // symlink_metadata notices dangling symlinks too: never treat one as a new DB.
            let absolute = if absolute.symlink_metadata().is_ok() {
                absolute.canonicalize()?
            } else {
                let parent = absolute
                    .parent()
                    .context("database has no parent directory")?
                    .canonicalize()?;
                parent.join(absolute.file_name().context("database has no file name")?)
            };
            let mut lock_name = absolute.as_os_str().to_os_string();
            lock_name.push(".lock");
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(PathBuf::from(lock_name))?;
            lock.try_lock()
                .context("database is already open by another store")?;
            Ok((absolute, lock))
        })
        .await??;
        let db = Connection::open(&path).await?;
        let store = Self {
            _lock: Some(Arc::new(LockLease {
                db: db.clone(),
                file: Some(Arc::new(lock)),
            })),
            db,
            supervisor_running: Arc::new(AtomicBool::new(false)),
            native_capacity: Arc::new(std::sync::Mutex::new(None)),
            identity: Arc::new(()),
        };
        init(&store.db, false).await?;
        Ok(store)
    }

    pub async fn memory() -> Result<Self> {
        let db = Connection::open_in_memory().await?;
        init(&db, true).await?;
        Ok(Self {
            db,
            _lock: None,
            supervisor_running: Arc::new(AtomicBool::new(false)),
            native_capacity: Arc::new(std::sync::Mutex::new(None)),
            identity: Arc::new(()),
        })
    }

    pub(crate) fn supervisor_running(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.supervisor_running)
    }

    /// A prior read-host supervisor may have detached blocking native calls on
    /// shutdown. Their permits remain owned until their external work stops.
    pub(crate) fn native_workers_active(&self) -> bool {
        self.native_capacity
            .lock()
            .expect("native capacity poisoned")
            .as_ref()
            .is_some_and(|(size, permits)| permits.available_permits() < *size)
    }

    pub(crate) fn native_worker_capacity(
        &self,
        size: usize,
    ) -> Result<Arc<tokio::sync::Semaphore>> {
        let mut capacity = self
            .native_capacity
            .lock()
            .expect("native capacity poisoned");
        match &*capacity {
            Some((existing, semaphore)) if *existing == size => Ok(Arc::clone(semaphore)),
            Some(_) => anyhow::bail!("native worker capacity cannot change for a live Store"),
            None => {
                let semaphore = Arc::new(tokio::sync::Semaphore::new(size));
                *capacity = Some((size, Arc::clone(&semaphore)));
                Ok(semaphore)
            }
        }
    }

    pub async fn execute(&self, command_id: &str, command: Command) -> Result<Receipt> {
        self.execute_as(command_id, command, None).await
    }

    async fn execute_as(
        &self,
        command_id: &str,
        command: Command,
        scope: Option<crate::client::Scope>,
    ) -> Result<Receipt> {
        bounded(command_id, 128, "command id")?;
        validate(&command)?;
        let key = match &scope {
            None => command_id.to_owned(),
            Some(crate::client::Scope::LocalOwner) => {
                serde_json::to_string(&("client-v1", "owner", command_id))?
            }
            Some(crate::client::Scope::Root(root)) => {
                serde_json::to_string(&("client-v1", "root", root, command_id))?
            }
        };
        let serialized = serde_json::to_string(&command)?;
        self.db
            .call_raw(move |db| -> Result<Receipt> {
                let tx = db.transaction()?;
                if let Some(scope) = &scope {
                    client::authorize_command(&tx, scope, &command)?;
                }
                if let Some((old, agent_id, event_id)) = tx
                    .query_row(
                        "SELECT command, agent_id, event_id FROM commands WHERE id=?1",
                        [&key],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, i64>(2)?,
                            ))
                        },
                    )
                    .optional()?
                {
                    ensure!(
                        old == serialized,
                        "command id reused with different content"
                    );
                    return Ok(Receipt { agent_id, event_id });
                }
                let target = match &command {
                    Command::CreateRoot { .. } => None,
                    Command::Spawn { parent_id, .. } => Some(parent_id.as_str()),
                    Command::SubmitTask { root_id, .. } => Some(root_id.as_str()),
                    Command::Send { target_id, .. }
                    | Command::Steer { target_id, .. }
                    | Command::Cancel { target_id }
                    | Command::Retry { target_id } => Some(target_id.as_str()),
                }
                .map(str::to_owned);
                let (agent_id, kind, payload) = match apply_command(&tx, command) {
                    Ok(value) => value,
                    Err(error) => {
                        tx.rollback()?;
                        if let Some(target) = target {
                            let tx = db.transaction()?;
                            let known: bool = tx.query_row(
                                "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1)",
                                [&target],
                                |r| r.get(0),
                            )?;
                            if known {
                                let code = match error.root_cause().to_string().as_str() {
                                    "agent_limit" => "agent_limit",
                                    "depth_limit" => "depth_limit",
                                    "child_limit" => "child_limit",
                                    "mail_limit" => "mail_limit",
                                    "fanout_limit" => "fanout_limit",
                                    "root_busy" => "root_busy",
                                    "root_required" => "root_required",
                                    _ => "rejected",
                                };
                                event(&tx, &target, "command_denied", json!({"reason":code}))?;
                            }
                            tx.commit()?;
                        }
                        return Err(error);
                    }
                };
                let event_id = event(&tx, &agent_id, kind, payload)?;
                tx.execute(
                    "INSERT INTO commands(id, command, agent_id, event_id) VALUES (?1, ?2, ?3, ?4)",
                    params![key, serialized, agent_id, event_id],
                )?;
                tx.commit()?;
                Ok(Receipt { agent_id, event_id })
            })
            .await?
    }

    pub async fn agents(&self) -> Result<Vec<Agent>> {
        self.db
            .call_raw(|db| -> Result<_> {
                let mut stmt = db.prepare(
                    "SELECT id,parent_id,root_id,name,state,generation FROM agents ORDER BY rowid",
                )?;
                Ok(stmt
                    .query_map([], agent_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?
    }

    pub async fn snapshot(&self, agent_id: &str) -> Result<Snapshot> {
        let id = agent_id.to_owned();
        self.db
            .call_raw(move |db| -> Result<_> {
                // One worker connection serializes these reads against writes on this Store.
                let agent = get_agent(db, &id)?;
                let messages = messages(db, &id)?;
                let mailbox = mail(db, &id, "pending")?;
                Ok(Snapshot {
                    agent,
                    messages,
                    mailbox,
                })
            })
            .await?
    }

    pub async fn events(&self, after: i64, limit: usize) -> Result<Vec<Event>> {
        let limit = capped(limit, 1000);
        self.db
            .call_raw(move |db| -> Result<_> {
                let mut stmt = db.prepare(
                    "SELECT id,agent_id,kind,payload FROM events WHERE id>?1 ORDER BY id LIMIT ?2",
                )?;
                let rows = stmt
                    .query_map(params![after, limit], |r| {
                        let payload: String = r.get(3)?;
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, payload))
                    })?
                    .collect::<rusqlite::Result<Vec<(i64, String, String, String)>>>()?;
                rows.into_iter()
                    .map(|(id, agent_id, kind, payload)| {
                        Ok(Event {
                            id,
                            agent_id,
                            kind,
                            payload: serde_json::from_str(&payload)?,
                        })
                    })
                    .collect()
            })
            .await?
    }

    /// Compatibility first-page retrieval. Like the original API, a missing or
    /// non-root ID matches no root scope; `search_page` validates scopes strictly.
    pub async fn search(&self, root_id: &str, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        bounded(root_id, 128, "root id")?;
        ensure!(
            query.len() <= 512 && !query.contains('\0'),
            "search query must be at most 512 bytes without NUL"
        );
        if limit == 0 || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let root = root_id.to_owned();
        let exists = self
            .db
            .call_raw(move |db| -> Result<bool> {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1 AND parent_id IS NULL)",
                    [&root],
                    |r| r.get(0),
                )?)
            })
            .await??;
        if !exists {
            return Ok(Vec::new());
        }
        Ok(self
            .search_page(crate::context::SearchRequest {
                root_id: root_id.into(),
                agent_id: None,
                query: query.into(),
                after: 0,
                through: None,
                limit: limit.min(100),
            })
            .await?
            .hits)
    }

    /// Mint a store/run/generation-bound handle inaccessible to a provider.
    pub async fn claim_authorized(&self, agent_id: &str) -> Result<Option<(Work, RunAuthority)>> {
        Ok(self.claim(agent_id).await?.map(|work| {
            let authority = RunAuthority {
                identity: Arc::clone(&self.identity),
                run_id: work.run_id.clone(),
                agent_id: work.agent.id.clone(),
                generation: work.generation,
            };
            (work, authority)
        }))
    }

    pub async fn claim(&self, agent_id: &str) -> Result<Option<Work>> {
        let id = agent_id.to_owned();
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let agent = get_agent(&tx, &id)?;
            if agent.state != AgentState::Ready || !conversation::claim_allowed(&tx, &id)? { return Ok(None); }
            if !turn_slot_available(&tx, &agent)? {
                let reason = if agent.parent_id.is_some() { "child_slot" } else { "root_slot" };
                delegation::defer_claim(&tx, &id, reason)?;
                tx.commit()?;
                return Ok(None);
            }
            let maintenance = compaction::pending_request(&tx, &id, agent.generation)?;
            if maintenance.is_none() {
                delegation::flush_deferred(&tx, &id)?;
            }
            let run_id = Uuid::new_v4().to_string();
            tx.execute("UPDATE agents SET state='running', active_run=?2 WHERE id=?1", params![id, run_id])?;
            tx.execute("INSERT INTO runs(id,agent_id,generation,state,task_epoch,task_attempt) SELECT ?1,?2,?3,'running',task_epoch,task_attempt FROM agents WHERE id=?2",
                params![run_id, id, agent.generation])?;
            if let Some(request_id) = maintenance {
                tx.execute("DELETE FROM temp.context_maintenance_live WHERE request_id=?1",[request_id])?;
                event(&tx, &id, "context_maintenance_claimed", json!({"request_id":request_id,"run_id":run_id}))?;
            } else {
                tx.execute("UPDATE mail SET status='claimed', run_id=?2 WHERE target_id=?1 AND status='pending'", params![id, run_id])?;
            }
            let mut running = agent;
            running.state = AgentState::Running;
            let work = Work { run_id: run_id.clone(), generation: running.generation,
                messages: messages(&tx, &id)?, mail: if maintenance.is_some() { Vec::new() } else { mail(&tx, &id, "claimed")? }, agent: running };
            event(&tx, &id, "claimed", json!({"run_id": run_id, "generation": work.generation}))?;
            tx.commit()?;
            Ok(Some(work))
        }).await?
    }

    pub async fn finish(&self, work: &Work, text: &str, waiting_input: bool) -> Result<bool> {
        ensure!(
            text.len() <= 65536 && !text.contains('\0'),
            "reply exceeds 64 KiB or contains NUL"
        );
        let (id, run_id, generation, text) = (
            work.agent.id.clone(),
            work.run_id.clone(),
            work.generation,
            text.to_owned(),
        );
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                if !active(&tx, &id, &run_id, generation)? {
                    return Ok(false);
                }
                ensure!(
                    !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM invocations WHERE run_id=?1)",
                        [&run_id],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "legacy finish cannot bypass a ledgered run"
                );
                finish_tx(&tx, &id, &run_id, &text, waiting_input, false)?;
                tx.commit()?;
                Ok(true)
            })
            .await?
    }

    pub async fn interrupt(&self, work: &Work, reason: &str) -> Result<bool> {
        bounded(reason, 65536, "reason")?;
        let (id, run_id, generation, reason) = (
            work.agent.id.clone(),
            work.run_id.clone(),
            work.generation,
            reason.to_owned(),
        );
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            if !active(&tx, &id, &run_id, generation)? { return Ok(false); }
            settle_run_invocations(&tx, &id, false)?;
            tx.execute("UPDATE agents SET state='needs_attention', active_run=NULL, generation=generation+1 WHERE id=?1", [&id])?;
            tx.execute("UPDATE runs SET state='interrupted' WHERE id=?1", [&run_id])?;
            event(&tx, &id, "interrupted", json!({"run_id": run_id, "reason": reason}))?;
            // Maintenance owns neither the completed prior goal nor newly queued
            // input, even if that input advanced the task epoch before its claim.
            if !compaction::maintenance_run(&tx, &id, &run_id)? {
                delegation::terminal_task(&tx, &id, Some(&run_id), "", "error")?;
            }
            tx.commit()?;
            Ok(true)
        }).await?
    }

    pub async fn recover(&self) -> Result<usize> {
        self.db.call_raw(|db| -> Result<_> {
            let tx = db.transaction()?;
            let running: Vec<(String, String)> = {
                let mut stmt = tx.prepare("SELECT id,active_run FROM agents WHERE state='running'")?;
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
            };
            for (id, run) in &running {
                settle_run_invocations(&tx, id, false)?;
                tx.execute("UPDATE agents SET state='needs_attention', active_run=NULL, generation=generation+1 WHERE id=?1", [id])?;
                tx.execute("UPDATE runs SET state='interrupted' WHERE id=?1", [run])?;
                event(&tx, id, "interrupted", json!({"run_id": run, "reason": "recovery"}))?;
                if !compaction::maintenance_run(&tx, id, run)? {
                    delegation::terminal_task(&tx, id, Some(run), "", "error")?;
                }
            }
            tx.commit()?;
            Ok(running.len())
        }).await?
    }
}

async fn init(db: &Connection, memory: bool) -> Result<()> {
    db.call_raw(move |db| -> Result<()> {
        db.busy_timeout(Duration::from_secs(5))?;
        // Refuse unrelated/old state before even changing persistent journal mode.
        // GLOB treats '_' literally, unlike LIKE's single-character wildcard.
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let empty: bool = db.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type IN ('table','view','index','trigger') AND lower(name) NOT GLOB 'sqlite_*')", [], |r| r.get(0))?;
        ensure!(version == 11 || (version == 0 && empty), "unsupported flat conversation storage; use new disposable state (no files were deleted)");
        db.pragma_update(None, "foreign_keys", "ON")?;
        if !memory { db.pragma_update(None, "journal_mode", "WAL")?; }
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction()?;
        if version == 0 {
            tx.execute_batch("\
                CREATE TABLE agents(id TEXT PRIMARY KEY, parent_id TEXT REFERENCES agents(id), root_id TEXT NOT NULL,
                    name TEXT NOT NULL, state TEXT NOT NULL, generation INTEGER NOT NULL DEFAULT 0,
                    active_run TEXT, depth INTEGER NOT NULL);
                CREATE INDEX agents_root ON agents(root_id);
                CREATE INDEX agents_parent ON agents(parent_id);
                CREATE TABLE runs(id TEXT PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents(id),
                    generation INTEGER NOT NULL, state TEXT NOT NULL);
                CREATE TABLE messages(id INTEGER PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents(id),
                    role TEXT NOT NULL, content TEXT NOT NULL);
                CREATE INDEX messages_agent ON messages(agent_id,id);
                CREATE VIRTUAL TABLE message_fts USING fts5(content, content='messages', content_rowid='id');
                CREATE TRIGGER message_fts_insert AFTER INSERT ON messages BEGIN
                    INSERT INTO message_fts(rowid,content) VALUES (new.id,new.content);
                END;
                CREATE TRIGGER message_fts_delete AFTER DELETE ON messages BEGIN
                    INSERT INTO message_fts(message_fts,rowid,content) VALUES('delete',old.id,old.content);
                END;
                CREATE TABLE mail(id INTEGER PRIMARY KEY, target_id TEXT NOT NULL REFERENCES agents(id),
                    source_id TEXT REFERENCES agents(id), kind TEXT NOT NULL, content TEXT NOT NULL,
                    status TEXT NOT NULL, triggering INTEGER NOT NULL, run_id TEXT REFERENCES runs(id));
                CREATE INDEX mail_target ON mail(target_id,status,id);
                CREATE TABLE events(id INTEGER PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents(id),
                    kind TEXT NOT NULL, payload TEXT NOT NULL);
                CREATE TABLE commands(id TEXT PRIMARY KEY, command TEXT NOT NULL,
                    agent_id TEXT NOT NULL REFERENCES agents(id), event_id INTEGER NOT NULL REFERENCES events(id));
                PRAGMA user_version=1;")?;
        }
        if version < 2 {
            tx.execute_batch("CREATE TABLE invocations(
                seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, run_id TEXT NOT NULL REFERENCES runs(id),
                agent_id TEXT NOT NULL REFERENCES agents(id), generation INTEGER NOT NULL,
                intent TEXT NOT NULL, state TEXT NOT NULL CHECK(state IN
                    ('intent','started','not_started','cancelled','unknown','succeeded','failed')),
                evidence TEXT);
                CREATE INDEX invocations_agent ON invocations(agent_id,seq);")?;
            tx.pragma_update(None, "user_version", 2)?;
        }
        if version < 3 {
            tx.execute_batch("CREATE TABLE provider_turns(
                invocation_id TEXT PRIMARY KEY REFERENCES invocations(id),
                provider TEXT NOT NULL, model TEXT NOT NULL,
                response TEXT, error TEXT);
                PRAGMA user_version=3;")?;
        }
        if version < 4 {
            if tx.prepare("SELECT task_epoch FROM agents LIMIT 0").is_err() {
                tx.execute_batch("ALTER TABLE agents ADD COLUMN task_epoch INTEGER NOT NULL DEFAULT 0")?;
            }
            if tx.prepare("SELECT task_attempt FROM agents LIMIT 0").is_err() {
                tx.execute_batch("ALTER TABLE agents ADD COLUMN task_attempt INTEGER NOT NULL DEFAULT 1")?;
            }
            if tx.prepare("SELECT task_epoch,task_attempt FROM runs LIMIT 0").is_err() {
                tx.execute_batch("ALTER TABLE runs ADD COLUMN task_epoch INTEGER NOT NULL DEFAULT 0;
                    ALTER TABLE runs ADD COLUMN task_attempt INTEGER NOT NULL DEFAULT 1")?;
            }
            if tx.prepare("SELECT deferred_message FROM mail LIMIT 0").is_err() {
                tx.execute_batch("ALTER TABLE mail ADD COLUMN deferred_message INTEGER NOT NULL DEFAULT 0")?;
            }
            tx.execute_batch("CREATE TABLE IF NOT EXISTS root_policy(root_id TEXT PRIMARY KEY REFERENCES agents(id),
                version INTEGER NOT NULL DEFAULT 1 CHECK(version=1), max_agents INTEGER NOT NULL DEFAULT 64, max_depth INTEGER NOT NULL DEFAULT 4,
                max_pending_mail INTEGER NOT NULL DEFAULT 128, max_children INTEGER NOT NULL DEFAULT 8,
                max_child_turns INTEGER NOT NULL DEFAULT 4, max_parent_turns INTEGER NOT NULL DEFAULT 2, max_tool_rounds INTEGER NOT NULL DEFAULT 8);
                CREATE TABLE IF NOT EXISTS agent_grants(agent_id TEXT PRIMARY KEY REFERENCES agents(id),
                version INTEGER NOT NULL DEFAULT 1 CHECK(version=1), can_spawn INTEGER NOT NULL DEFAULT 0, can_message_sibling INTEGER NOT NULL DEFAULT 0,
                remaining_spawns INTEGER NOT NULL DEFAULT 0);
                CREATE TABLE IF NOT EXISTS control_calls(agent_id TEXT NOT NULL REFERENCES agents(id), call_id TEXT NOT NULL,
                version INTEGER NOT NULL DEFAULT 1 CHECK(version=1), run_id TEXT NOT NULL REFERENCES runs(id), name TEXT NOT NULL, arguments TEXT NOT NULL,
                task_epoch INTEGER NOT NULL, result TEXT, PRIMARY KEY(agent_id,call_id));
                CREATE TABLE IF NOT EXISTS waits(agent_id TEXT NOT NULL REFERENCES agents(id),
                version INTEGER NOT NULL DEFAULT 1 CHECK(version=1), child_id TEXT REFERENCES agents(id), child_epoch INTEGER, child_attempt INTEGER, call_id TEXT NOT NULL, kind TEXT NOT NULL,
                PRIMARY KEY(agent_id,child_id), UNIQUE(agent_id,call_id));
                CREATE TABLE IF NOT EXISTS task_results(agent_id TEXT NOT NULL REFERENCES agents(id), task_epoch INTEGER NOT NULL, task_attempt INTEGER NOT NULL,
                    run_id TEXT REFERENCES runs(id), generation INTEGER NOT NULL, status TEXT NOT NULL CHECK(status IN ('completed','error','cancelled')),
                    text TEXT NOT NULL, PRIMARY KEY(agent_id,task_epoch,task_attempt));
                INSERT OR IGNORE INTO root_policy(root_id) SELECT id FROM agents WHERE parent_id IS NULL;
                INSERT OR IGNORE INTO agent_grants(agent_id,can_spawn,remaining_spawns) SELECT id, CASE WHEN parent_id IS NULL THEN 1 ELSE 0 END, CASE WHEN parent_id IS NULL THEN 1 ELSE 0 END FROM agents;
                PRAGMA user_version=4;")?;
            // A partially present schema must fail the upgrade atomically, even when
            // legacy fixture databases retained newer tables while rewinding user_version.
            tx.prepare("SELECT version,max_agents,max_parent_turns FROM root_policy LIMIT 0")?;
            tx.prepare("SELECT version,can_spawn,remaining_spawns FROM agent_grants LIMIT 0")?;
            tx.prepare("SELECT version,agent_id,call_id,run_id,task_epoch,result FROM control_calls LIMIT 0")?;
            tx.prepare("SELECT version,agent_id,child_id,child_epoch,child_attempt,call_id,kind FROM waits LIMIT 0")?;
            tx.prepare("SELECT agent_id,task_epoch,task_attempt,run_id,generation,status,text FROM task_results LIMIT 0")?;
        }
        if version < 5 {
            tx.execute_batch("CREATE TABLE workspace_grants(agent_id TEXT PRIMARY KEY REFERENCES agents(id), scope TEXT, epoch INTEGER NOT NULL DEFAULT 0);
                CREATE TABLE native_calls(invocation_id TEXT PRIMARY KEY REFERENCES invocations(id), agent_id TEXT NOT NULL REFERENCES agents(id), call_id TEXT NOT NULL,
                    name TEXT NOT NULL, arguments TEXT NOT NULL, grant_epoch INTEGER, result TEXT,
                    UNIQUE(agent_id,call_id));
                CREATE INDEX native_calls_agent ON native_calls(agent_id,call_id);
                PRAGMA user_version=5;")?;
            tx.prepare("SELECT agent_id,scope,epoch FROM workspace_grants LIMIT 0")?;
            tx.prepare("SELECT invocation_id,agent_id,call_id,name,arguments,grant_epoch,result FROM native_calls LIMIT 0")?;
        }
        if version < 6 {
            tx.execute_batch("ALTER TABLE native_calls ADD COLUMN recovery_evidence TEXT;
                PRAGMA user_version=6;")?;
            tx.prepare("SELECT invocation_id,recovery_evidence FROM native_calls LIMIT 0")?;
        }
        if version < 7 {
            tx.execute_batch("CREATE TABLE IF NOT EXISTS workspace_registrations(
                scope TEXT PRIMARY KEY, root TEXT NOT NULL, descriptor TEXT NOT NULL,
                CHECK(length(scope) BETWEEN 1 AND 128),
                CHECK(length(root) BETWEEN 1 AND 4096),
                CHECK(length(descriptor) BETWEEN 1 AND 8192));
                PRAGMA user_version=7;")?;
            tx.prepare("SELECT scope,root,descriptor FROM workspace_registrations LIMIT 0")?;
        }
        if version < 8 {
            tx.execute_batch("CREATE TABLE effect_grants(agent_id TEXT NOT NULL REFERENCES agents(id),
                    kind TEXT NOT NULL CHECK(kind IN ('write','process')), scope TEXT, epoch INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY(agent_id,kind));
                CREATE TABLE approvals(id TEXT PRIMARY KEY REFERENCES invocations(id),
                    request BLOB NOT NULL CHECK(length(request) BETWEEN 1 AND 70000),
                    kind TEXT NOT NULL CHECK(kind IN ('write','process')),
                    scope TEXT NOT NULL, grant_epoch INTEGER NOT NULL,
                    decision TEXT NOT NULL DEFAULT 'pending' CHECK(decision IN ('pending','approved','denied')));
                PRAGMA user_version=8;")?;
            tx.prepare("SELECT agent_id,kind,scope,epoch FROM effect_grants LIMIT 0")?;
            tx.prepare("SELECT id,request,kind,scope,grant_epoch,decision FROM approvals LIMIT 0")?;
        }
        if version < 9 {
            tx.execute_batch("CREATE TABLE approval_calls(
                approval_id TEXT PRIMARY KEY REFERENCES approvals(id),
                provider_invocation_id TEXT NOT NULL UNIQUE REFERENCES provider_turns(invocation_id),
                agent_id TEXT NOT NULL REFERENCES agents(id), call_id TEXT NOT NULL,
                result TEXT, recovery_evidence TEXT,
                UNIQUE(agent_id,call_id));
                CREATE INDEX approval_calls_agent ON approval_calls(agent_id,call_id);
                PRAGMA user_version=9;")?;
            tx.prepare("SELECT approval_id,provider_invocation_id,agent_id,call_id,result,recovery_evidence FROM approval_calls LIMIT 0")?;
        }
        if version < 10 {
            context::migrate(&tx)?;
        }
        if version == 0 { tx.pragma_update(None, "user_version", 11)?; }
        tx.commit()?;
        conversation::init(db)?;
        compaction::init(db)?;
        // Ephemeral worker ownership, not durable effect state. Fences can change
        // agents/runs before external cleanup joins; retain their admission identity
        // on this Store's single worker connection without touching the main schema.
        tasks::init(db)?;
        managed_workspace::init(db)?;
        db.execute_batch("CREATE TEMP TABLE effect_worker_holds(
            run_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL,
            root_id TEXT NOT NULL, parent_id TEXT,
            task_preparation INTEGER NOT NULL DEFAULT 0)")?;
        Ok(())
    }).await?
}

fn finish_tx(
    tx: &Transaction<'_>,
    id: &str,
    run_id: &str,
    text: &str,
    waiting_input: bool,
    proposed_calls: bool,
) -> Result<()> {
    message(tx, id, "assistant", text)?;
    tx.execute(
        "UPDATE mail SET status='consumed' WHERE target_id=?1 AND status='claimed' AND run_id=?2",
        params![id, run_id],
    )?;
    let queued: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM mail WHERE target_id=?1 AND status='pending' AND triggering=1)", [id], |r| r.get(0))?;
    let state = if proposed_calls {
        "needs_attention"
    } else if queued {
        "ready"
    } else if waiting_input {
        "waiting_input"
    } else {
        "idle"
    };
    tx.execute(
        "UPDATE agents SET state=?2, active_run=NULL WHERE id=?1",
        params![id, state],
    )?;
    tx.execute("UPDATE runs SET state='completed' WHERE id=?1", [run_id])?;
    event(
        tx,
        id,
        if state == "waiting_input" {
            "waiting_input"
        } else {
            "finished"
        },
        json!({"run_id": run_id, "state": state}),
    )?;
    if proposed_calls {
        // A child with an unresolved proposal is terminal for this task, not an
        // invisible wait that strands its parked parent.
        delegation::terminal_task(tx, id, Some(run_id), "", "error")?;
    }
    if !waiting_input && !proposed_calls {
        let awaited = if state == "idle" {
            delegation::terminal_task(tx, id, Some(run_id), text, "completed")?
        } else {
            false
        };
        let parent: Option<String> =
            tx.query_row("SELECT parent_id FROM agents WHERE id=?1", [id], |r| {
                r.get(0)
            })?;
        // Assigned native workers report task completion only through the exact
        // terminal-task path. A turn followed by queued input is not completion.
        let assigned = tasks::record(tx, id)?.is_some();
        if let Some(parent) = parent.filter(|_| !awaited && !assigned) {
            let summary: String = text.chars().take(2048).collect();
            let notice = format!("Child {id} completed: {summary}");
            // Non-triggering notices must not evade the same pending-mail cap as
            // owner/model input. If full, retain an audit marker without more mail.
            let root: String =
                tx.query_row("SELECT root_id FROM agents WHERE id=?1", [&parent], |r| {
                    r.get(0)
                })?;
            let (pending, limit): (i64, i64) = tx.query_row("SELECT (SELECT count(*) FROM mail m JOIN agents a ON a.id=m.target_id WHERE a.root_id=?1 AND m.status='pending'), max_pending_mail FROM root_policy WHERE root_id=?1", [&root], |r| Ok((r.get(0)?, r.get(1)?)))?;
            if pending < limit {
                insert_mail(tx, &parent, Some(id), "child_completed", &notice, false)?;
                project_inbound(tx, &parent, &notice)?;
            }
            event(
                tx,
                &parent,
                "child_completed",
                json!({"child_id": id, "run_id": run_id, "notice_queued": pending < limit}),
            )?;
        }
    }
    Ok(())
}

/// Fence a run's pending dispatches. A started call may already have had an effect.
fn settle_run_invocations(tx: &Transaction<'_>, agent: &str, cancelled: bool) -> Result<()> {
    tx.execute(
        "UPDATE invocations SET state=?2 WHERE agent_id=?1 AND state='intent'",
        params![
            agent,
            if cancelled {
                "cancelled"
            } else {
                "not_started"
            }
        ],
    )?;
    tx.execute(
        "UPDATE invocations SET state='unknown' WHERE agent_id=?1 AND state='started'",
        [agent],
    )?;
    Ok(())
}

pub(crate) fn bounded(s: &str, max: usize, label: &str) -> Result<()> {
    ensure!(
        !s.trim().is_empty() && s.len() <= max && !s.contains('\0'),
        "{label} must be nonempty, at most {max} bytes, without NUL"
    );
    Ok(())
}
fn validate(command: &Command) -> Result<()> {
    match command {
        Command::CreateRoot { name } => bounded(name, 256, "name")?,
        Command::Spawn {
            parent_id,
            name,
            prompt,
        } => {
            bounded(parent_id, 128, "parent id")?;
            bounded(name, 256, "name")?;
            bounded(prompt, 65536, "prompt")?;
        }
        Command::Send {
            target_id,
            source_id,
            text,
        } => {
            bounded(target_id, 128, "target id")?;
            if let Some(source) = source_id {
                bounded(source, 128, "source id")?;
            }
            bounded(text, 65536, "text")?;
        }
        Command::Steer { target_id, text } => {
            bounded(target_id, 128, "target id")?;
            bounded(text, 65536, "text")?;
        }
        Command::Cancel { target_id } | Command::Retry { target_id } => {
            bounded(target_id, 128, "target id")?
        }
        Command::SubmitTask {
            root_id,
            text,
            fanout,
            ..
        } => {
            bounded(root_id, 128, "root id")?;
            bounded(text, 65536, "text")?;
            ensure!(*fanout <= 8, "fanout exceeds hard limit");
        }
    }
    Ok(())
}
fn capped(n: usize, cap: usize) -> i64 {
    n.min(cap) as i64
}

fn apply_command(tx: &Transaction<'_>, command: Command) -> Result<(String, &'static str, Value)> {
    match command {
        Command::CreateRoot { name } => {
            let roots: i64 = tx.query_row(
                "SELECT count(*) FROM agents WHERE parent_id IS NULL",
                [],
                |r| r.get(0),
            )?;
            ensure!(roots < 256, "root_limit");
            let id = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO agents(id,root_id,name,state,depth) VALUES (?1,?1,?2,'idle',0)",
                params![id, name],
            )?;
            tx.execute("INSERT INTO root_policy(root_id) VALUES (?1)", [&id])?;
            tx.execute(
                "INSERT INTO agent_grants(agent_id,can_spawn,remaining_spawns) VALUES (?1,1,1)",
                [&id],
            )?;
            conversation::create_root(tx, &id)?;
            Ok((id, "created", json!({"version":1})))
        }
        Command::Spawn {
            parent_id,
            name,
            prompt,
        } => {
            let parent = get_agent(tx, &parent_id)?;
            ensure!(
                parent.state != AgentState::Cancelled,
                "cannot spawn under cancelled parent"
            );
            let depth: i64 =
                tx.query_row("SELECT depth FROM agents WHERE id=?1", [&parent_id], |r| {
                    r.get(0)
                })?;
            delegation::check_spawn_quota(tx, &parent, depth)?;
            let id = Uuid::new_v4().to_string();
            tx.execute("INSERT INTO agents(id,parent_id,root_id,name,state,depth,task_epoch) VALUES (?1,?2,?3,?4,'ready',?5,1)",
                params![id,parent_id,parent.root_id,name,depth+1])?;
            tx.execute("INSERT INTO agent_grants(agent_id) VALUES (?1)", [&id])?;
            insert_mail(tx, &id, Some(&parent_id), "prompt", &prompt, true)?;
            message(tx, &id, "user", &prompt)?;
            Ok((id, "spawned", json!({"parent_id": parent_id})))
        }
        Command::Send {
            target_id,
            source_id,
            text,
        } => {
            inbound(tx, &target_id, source_id.as_deref(), &text, "send")?;
            Ok((target_id, "sent", json!({"source_id": source_id})))
        }
        Command::Steer { target_id, text } => {
            inbound(tx, &target_id, None, &text, "steer")?;
            Ok((target_id, "steered", json!({"queued": true})))
        }
        Command::Cancel { target_id } => {
            let count = cancel_subtree(tx, &target_id, false)?;
            Ok((target_id, "cancel_subtree", json!({"count": count})))
        }
        Command::SubmitTask {
            root_id,
            text,
            kind,
            fanout,
        } => {
            delegation::submit_task(tx, &root_id, &text, kind, fanout)?;
            Ok((
                root_id,
                "task_submitted",
                json!({"kind":kind,"fanout":fanout}),
            ))
        }
        Command::Retry { target_id } => {
            let agent = get_agent(tx, &target_id)?;
            ensure!(
                agent.state == AgentState::NeedsAttention,
                "only needs_attention agents can retry"
            );
            let blocked: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM invocations WHERE agent_id=?1 AND state='unknown' AND (json_extract(intent,'$.class') IN ('unsafe','reconcilable')))", [&target_id], |r| r.get(0))?;
            ensure!(
                !blocked,
                "resolve unknown unsafe/reconcilable effects before retry"
            );
            let proposals: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_turns p JOIN invocations i ON i.id=p.invocation_id
                 WHERE i.agent_id=?1 AND p.response IS NOT NULL
                   AND json_array_length(json_extract(p.response,'$.tool_calls'))>0
                   AND NOT EXISTS (SELECT 1 FROM control_calls c WHERE c.agent_id=i.agent_id
                       AND c.run_id=i.run_id AND c.result IS NOT NULL)
                   AND NOT EXISTS (SELECT 1 FROM native_calls n WHERE n.agent_id=i.agent_id
                       AND n.invocation_id IN (SELECT id FROM invocations WHERE run_id=i.run_id)
                       AND n.result IS NOT NULL
                       AND EXISTS (SELECT 1 FROM messages m WHERE m.agent_id=n.agent_id AND m.role='tool_result' AND json_extract(m.content,'$.call_id')=n.call_id))
                   AND NOT EXISTS (SELECT 1 FROM approval_calls ac WHERE ac.provider_invocation_id=i.id AND ac.result IS NOT NULL))",
                [&target_id], |r| r.get(0))?;
            ensure!(
                !proposals,
                "unresolved model tool proposals cannot be retried or replayed as executed history"
            );
            // Retry is a distinct attempt of the SAME owner task: the epoch (and
            // its finite control-call budget) cannot be reset by acknowledgement.
            tx.execute(
                "UPDATE agents SET state='ready', generation=generation+1, task_attempt=task_attempt+1 WHERE id=?1",
                [&target_id],
            )?;
            tx.execute("UPDATE mail SET status='pending', run_id=NULL WHERE target_id=?1 AND status='claimed'", [&target_id])?;
            Ok((
                target_id,
                "retry",
                json!({"acknowledged_duplicate_cost": true}),
            ))
        }
    }
}

/// Stop work with the existing run/effect fences. Conversation activation may
/// leave an idle foreground alone; workers are fenced even when already idle.
fn cancel_subtree(
    tx: &Transaction<'_>,
    target: &str,
    preserve_idle_foreground: bool,
) -> Result<usize> {
    get_agent(tx, target)?;
    let ids: Vec<String> = {
        let mut stmt = tx.prepare("WITH RECURSIVE subtree(id) AS (SELECT id FROM agents WHERE id=?1 UNION ALL SELECT a.id FROM agents a JOIN subtree s ON a.parent_id=s.id) SELECT id FROM subtree")?;
        stmt.query_map([target], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    for id in &ids {
        let agent = get_agent(tx, id)?;
        if preserve_idle_foreground
            && id == target
            && agent.state == AgentState::Idle
            && conversation::foreground(tx, id)?
        {
            continue;
        }
        let (run, epoch, attempt): (Option<String>, i64, i64) = tx.query_row(
            "SELECT active_run,task_epoch,task_attempt FROM agents WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        settle_run_invocations(tx, id, true)?;
        tx.execute("UPDATE runs SET state='cancelled' WHERE id=(SELECT active_run FROM agents WHERE id=?1)", [id])?;
        tx.execute("UPDATE agents SET state='cancelled', generation=generation+1, active_run=NULL WHERE id=?1", [id])?;
        tx.execute(
            "UPDATE mail SET status='pending', run_id=NULL WHERE target_id=?1 AND status='claimed'",
            [id],
        )?;
        // This accepted cancellation intent is distinct from the immutable FIRST
        // terminal result (which may already be error). Bind its durable proof to
        // this exact task attempt, never to the agent's future assignment. The
        // event and fences commit atomically; rejected/idempotent commands cannot
        // create or retarget it, and activation may safely remove pending intent.
        event(
            tx,
            id,
            "cancelled",
            json!({"by":target,"task_epoch":epoch,"task_attempt":attempt}),
        )?;
        // Stop also cancels queued user work, but a maintenance run never ran
        // that goal. Attribute its unstarted cancellation to no executing run.
        let task_run = match run.as_deref() {
            Some(run) if compaction::maintenance_run(tx, id, run)? => None,
            run => run,
        };
        delegation::terminal_task(tx, id, task_run, "", "cancelled")?;
    }
    Ok(ids.len())
}

fn inbound(
    tx: &Transaction<'_>,
    target: &str,
    source: Option<&str>,
    text: &str,
    kind: &str,
) -> Result<()> {
    let agent = get_agent(tx, target)?;
    ensure!(
        agent.state != AgentState::Cancelled,
        "cannot send to cancelled agent"
    );
    if let Some(source) = source {
        let sender = get_agent(tx, source)?;
        ensure!(
            sender.state != AgentState::Cancelled && sender.root_id == agent.root_id,
            "unauthorized source agent"
        );
    }
    if source.is_none() && kind == "send" && delegation::owner_input(tx, target, text)? {
        return Ok(());
    }
    if source.is_none() {
        ensure!(
            !conversation::draining(tx, target)?
                || (agent.state == AgentState::WaitingInput && kind == "send"),
            "conversation activation is draining"
        );
    }
    // Maintenance is not user work. Its first queued owner input starts a new
    // task just as Idle input does; further queued input cannot reset its budget.
    let maintenance_input = source.is_none()
        && compaction::reserved(tx, &agent)?
        && !tx.query_row("SELECT EXISTS(SELECT 1 FROM mail WHERE target_id=?1 AND status='pending' AND triggering=1)", [target], |r| r.get::<_, bool>(0))?;
    if source.is_none() && (agent.state == AgentState::Idle || maintenance_input) {
        tx.execute(
            "UPDATE agents SET task_epoch=task_epoch+1, task_attempt=1 WHERE id=?1",
            [target],
        )?;
        tx.execute("INSERT INTO task_assignments(agent_id,task_epoch,role,model,assigned_by,call_id,origin) SELECT t.agent_id,a.task_epoch,t.role,t.model,t.assigned_by,t.call_id,t.origin FROM task_assignments t JOIN agents a ON a.id=t.agent_id WHERE t.agent_id=?1 AND t.task_epoch=a.task_epoch-1",[target])?;
        tx.execute("INSERT INTO task_executions SELECT t.agent_id,a.task_epoch,t.execution FROM task_executions t JOIN agents a ON a.id=t.agent_id WHERE t.agent_id=?1 AND t.task_epoch=a.task_epoch-1",[target])?;
        tx.execute("INSERT INTO task_managed_workspaces SELECT t.agent_id,a.task_epoch,t.workspace_id FROM task_managed_workspaces t JOIN agents a ON a.id=t.agent_id WHERE t.agent_id=?1 AND t.task_epoch=a.task_epoch-1",[target])?;
        if agent.parent_id.is_none() {
            tx.execute(
                "UPDATE agent_grants SET remaining_spawns=1 WHERE agent_id=?1 AND can_spawn=1",
                [target],
            )?;
        }
    }
    delegation::check_mail_quota(tx, &agent.root_id)?;
    // Agent-to-agent mail is visible and ordered but never schedules an autonomous
    // echo turn. Only owner input (or an explicit delegated task) triggers work.
    insert_mail(tx, target, source, kind, text, source.is_none())?;
    project_inbound(tx, target, text)?;
    tx.execute(
        "UPDATE agents SET state='ready' WHERE id=?1 AND ?2=1 AND (state='idle' OR (state='waiting_input' AND NOT EXISTS(SELECT 1 FROM waits WHERE agent_id=?1)))",
        params![target, source.is_none()],
    )?;
    Ok(())
}
// Called immediately after insert_mail. While a provider/native pair is open,
// hold all owner, agent and child notifications behind its result, including
// after the run is interrupted. The mail's provenance/order are durable.
fn project_inbound(tx: &Transaction<'_>, target: &str, text: &str) -> Result<()> {
    let state: String = tx.query_row("SELECT state FROM agents WHERE id=?1", [target], |r| {
        r.get(0)
    })?;
    let parked = state == "waiting_input"
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM waits WHERE agent_id=?1)",
            [target],
            |r| r.get::<_, bool>(0),
        )?;
    let open_native_pair: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_calls n JOIN invocations i ON i.id=n.invocation_id WHERE n.agent_id=?1 AND (n.result IS NULL OR (json_extract(i.intent,'$.version')='ordinary-native-v1' AND NOT EXISTS(SELECT 1 FROM messages m WHERE m.agent_id=n.agent_id AND m.role='tool_result' AND json_extract(m.content,'$.call_id')=n.call_id))) UNION SELECT 1 FROM approval_calls WHERE agent_id=?1 AND result IS NULL)",
        [target],
        |r| r.get(0),
    )?;
    if state == "running" || state == "waiting_child" || parked || open_native_pair {
        tx.execute(
            "UPDATE mail SET deferred_message=1 WHERE id=last_insert_rowid()",
            [],
        )?;
    } else {
        message(tx, target, "user", text)?;
    }
    Ok(())
}
fn event(tx: &Transaction<'_>, agent: &str, kind: &str, payload: Value) -> Result<i64> {
    tx.execute(
        "INSERT INTO events(agent_id,kind,payload) VALUES (?1,?2,?3)",
        params![agent, kind, payload.to_string()],
    )?;
    Ok(tx.last_insert_rowid())
}
fn message(tx: &Transaction<'_>, agent: &str, role: &str, text: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO messages(agent_id,role,content) VALUES (?1,?2,?3)",
        params![agent, role, text],
    )?;
    Ok(())
}
fn insert_mail(
    tx: &Transaction<'_>,
    target: &str,
    source: Option<&str>,
    kind: &str,
    text: &str,
    triggering: bool,
) -> Result<()> {
    tx.execute("INSERT INTO mail(target_id,source_id,kind,content,status,triggering) VALUES (?1,?2,?3,?4,'pending',?5)",
        params![target,source,kind,text,triggering])?;
    Ok(())
}
fn state(s: String) -> rusqlite::Result<AgentState> {
    serde_json::from_value(Value::String(s)).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
    })
}
fn agent_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Agent> {
    Ok(Agent {
        id: r.get(0)?,
        parent_id: r.get(1)?,
        root_id: r.get(2)?,
        name: r.get(3)?,
        state: state(r.get(4)?)?,
        generation: r.get(5)?,
    })
}
fn get_agent(db: &rusqlite::Connection, id: &str) -> Result<Agent> {
    db.query_row(
        "SELECT id,parent_id,root_id,name,state,generation FROM agents WHERE id=?1",
        [id],
        agent_row,
    )
    .optional()?
    .with_context(|| format!("unknown agent {id}"))
}
fn messages(db: &rusqlite::Connection, id: &str) -> Result<Vec<Message>> {
    let sql = if conversation::foreground(db, id)? {
        "SELECT m.id,m.agent_id,m.role,m.content FROM branch_messages p JOIN conversation_branches b ON b.id=p.branch_id JOIN messages m ON m.id=p.message_id WHERE b.foreground_id=?1 ORDER BY p.position"
    } else {
        "SELECT id,agent_id,role,content FROM messages WHERE agent_id=?1 ORDER BY id"
    };
    let mut stmt = db.prepare(sql)?;
    Ok(stmt
        .query_map([id], |r| {
            Ok(Message {
                id: r.get(0)?,
                agent_id: r.get(1)?,
                role: r.get(2)?,
                content: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}
fn mail(db: &rusqlite::Connection, id: &str, status: &str) -> Result<Vec<Mail>> {
    let mut stmt = db.prepare("SELECT id,target_id,source_id,kind,content FROM mail WHERE target_id=?1 AND status=?2 ORDER BY id")?;
    Ok(stmt
        .query_map(params![id, status], |r| {
            Ok(Mail {
                id: r.get(0)?,
                target_id: r.get(1)?,
                source_id: r.get(2)?,
                kind: r.get(3)?,
                content: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}
// Shared admission for new provider turns and explicitly resumed parked effects.
// Callers perform the state transition in the same transaction as this check.
fn turn_slot_available(tx: &Transaction<'_>, agent: &Agent) -> Result<bool> {
    // A single-use maintenance claim has no native execution context/tools and
    // cannot touch the blocked repository. Retain ordinary lease checks for all
    // native work; maintenance still obeys the same real worker-slot holds below.
    if agent.parent_id.is_some()
        && compaction::pending_request(tx, &agent.id, agent.generation)?.is_none()
    {
        let epoch: i64 = tx.query_row(
            "SELECT task_epoch FROM agents WHERE id=?1",
            [&agent.id],
            |r| r.get(0),
        )?;
        let mut execution = tasks::execution_at(tx, &agent.id, epoch)?;
        // Trusted host-created children may not have bound their inherited pin
        // yet. Admission must check that same parent context before claiming.
        if execution.is_none()
            && let Some(parent) = &agent.parent_id
        {
            let parent_epoch: i64 =
                tx.query_row("SELECT task_epoch FROM agents WHERE id=?1", [parent], |r| {
                    r.get(0)
                })?;
            execution = tasks::execution_at(tx, parent, parent_epoch)?;
        }
        if let Some(execution) = execution
            && !managed_workspace::execution_available(tx, &execution)?
        {
            return Ok(false);
        }
    }
    // A fenced-but-unjoined preparation still owns this agent, even if the
    // caller requests a new attempt and other worker capacity remains available.
    // Independently dispatched legacy effects retain their existing quota rules.
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM temp.effect_worker_holds WHERE agent_id=?1 AND task_preparation=1 UNION ALL SELECT 1 FROM temp.conversation_worker_holds h JOIN runs r ON r.id=h.run_id WHERE r.agent_id=?1)",
        [&agent.id],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(false);
    }
    // UNION counts a live run plus its hold once, but retains a fenced old run
    // independently of any new run for the same agent. Parent/root identities in
    // the hold are frozen at start, never inferred from a later active_run.
    let occupied = "WITH occupied AS (
        SELECT active_run AS run_id,id AS agent_id,root_id,parent_id FROM agents WHERE state='running'
        UNION SELECT run_id,agent_id,root_id,parent_id FROM temp.effect_worker_holds
        UNION SELECT h.run_id,a.id,a.root_id,a.parent_id FROM temp.conversation_worker_holds h JOIN runs r ON r.id=h.run_id JOIN agents a ON a.id=r.agent_id
    )";
    if let Some(parent) = &agent.parent_id {
        if let Some(limits) = tasks::limits(tx, &agent.root_id)? {
            return Ok(tx.query_row(&format!("{occupied} SELECT count(*) < ?2 FROM occupied WHERE parent_id IS NOT NULL AND root_id=?1"),params![agent.root_id,limits.concurrent],|r|r.get(0))?);
        }
        Ok(tx.query_row(
            &format!("{occupied} SELECT (SELECT count(*) FROM occupied WHERE parent_id IS NOT NULL) < (SELECT min(max_child_turns) FROM root_policy) AND (SELECT count(*) FROM occupied WHERE parent_id=?2) < (SELECT max_parent_turns FROM root_policy WHERE root_id=?1)"),
            params![agent.root_id, parent], |r| r.get(0),
        )?)
    } else {
        Ok(tx.query_row(
            &format!(
                "{occupied} SELECT NOT EXISTS(SELECT 1 FROM occupied WHERE parent_id IS NULL)"
            ),
            [],
            |r| r.get(0),
        )?)
    }
}

fn active(tx: &Transaction<'_>, id: &str, run: &str, generation: i64) -> Result<bool> {
    Ok(tx.query_row("SELECT EXISTS(SELECT 1 FROM agents a JOIN runs r ON r.id=a.active_run WHERE a.id=?1 AND a.state='running' AND a.generation=?3 AND r.id=?2 AND r.generation=?3 AND r.state='running')",
        params![id,run,generation], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{sleep, timeout};

    #[tokio::test]
    async fn dropped_future_keeps_file_locked_until_queued_write_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pending.db");
        let store = Store::open(&path).await.unwrap();
        let root = store
            .execute(
                "root",
                Command::CreateRoot {
                    name: "root".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let db = store.db.clone();
        let pending = tokio::spawn(async move {
            db.call_raw(move |db| {
                entered_tx.send(()).unwrap();
                let _ = release_rx.recv();
                db.execute(
                    "INSERT INTO messages(agent_id,role,content) VALUES (?1,'user','queued')",
                    [&root],
                )
            })
            .await
        });
        timeout(Duration::from_secs(3), async {
            while entered_rx.try_recv().is_err() {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        pending.abort();
        let _ = pending.await;
        drop(store);
        let blocked = Store::open(&path)
            .await
            .err()
            .expect("lock released while a write is in flight");
        assert!(
            blocked.to_string().contains("already open"),
            "unexpected open error: {blocked:#}"
        );
        release_tx.send(()).unwrap();
        let reopened = timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(store) = Store::open(&path).await {
                    break store;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker failed to close");
        assert_eq!(
            reopened
                .search(&reopened.agents().await.unwrap()[0].id, "queued", 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }
}
