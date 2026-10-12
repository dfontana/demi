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

mod ledger;

#[derive(Clone)]
pub struct Store {
    db: Connection,
    // Never unlink: a waiting opener may already hold an fd to this inode.
    _lock: Option<Arc<LockLease>>,
    supervisor_running: Arc<AtomicBool>,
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
        })
    }

    pub(crate) fn supervisor_running(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.supervisor_running)
    }

    pub async fn execute(&self, command_id: &str, command: Command) -> Result<Receipt> {
        bounded(command_id, 128, "command id")?;
        validate(&command)?;
        let key = command_id.to_owned();
        let serialized = serde_json::to_string(&command)?;
        self.db
            .call_raw(move |db| -> Result<Receipt> {
                let tx = db.transaction()?;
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
                let (agent_id, kind, payload) = apply_command(&tx, command)?;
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

    pub async fn search(&self, root_id: &str, query: &str, limit: usize) -> Result<Vec<SearchHit>> {
        bounded(root_id, 128, "root id")?;
        ensure!(
            query.len() <= 512 && !query.contains('\0'),
            "search query must be at most 512 bytes without NUL"
        );
        let root = root_id.to_owned();
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        // Search for literal text, not user-supplied FTS5 operators. A quote
        // inside the query must be doubled in an FTS5 quoted phrase.
        let query = format!("\"{}\"", query.replace('"', "\"\""));
        let limit = capped(limit, 100);
        self.db.call_raw(move |db| -> Result<_> {
            let mut stmt = db.prepare("SELECT m.id,m.agent_id,m.content FROM message_fts f JOIN messages m ON m.id=f.rowid JOIN agents a ON a.id=m.agent_id WHERE message_fts MATCH ?1 AND a.root_id=?2 ORDER BY m.id LIMIT ?3")?;
            Ok(stmt.query_map(params![query, root, limit], |r| Ok(SearchHit {
                message_id: r.get(0)?, agent_id: r.get(1)?, content: r.get(2)?,
            }))?.collect::<rusqlite::Result<Vec<_>>>()?)
        }).await?
    }

    pub async fn claim(&self, agent_id: &str) -> Result<Option<Work>> {
        let id = agent_id.to_owned();
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let agent = get_agent(&tx, &id)?;
            if agent.state != AgentState::Ready { return Ok(None); }
            let run_id = Uuid::new_v4().to_string();
            tx.execute("UPDATE agents SET state='running', active_run=?2 WHERE id=?1", params![id, run_id])?;
            tx.execute("INSERT INTO runs(id,agent_id,generation,state) VALUES (?1,?2,?3,'running')",
                params![run_id, id, agent.generation])?;
            tx.execute("UPDATE mail SET status='claimed', run_id=?2 WHERE target_id=?1 AND status='pending'", params![id, run_id])?;
            let mut running = agent;
            running.state = AgentState::Running;
            let work = Work { run_id: run_id.clone(), generation: running.generation,
                messages: messages(&tx, &id)?, mail: mail(&tx, &id, "claimed")?, agent: running };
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
            }
            tx.commit()?;
            Ok(running.len())
        }).await?
    }
}

async fn init(db: &Connection, memory: bool) -> Result<()> {
    db.call_raw(move |db| -> Result<()> {
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", "ON")?;
        if !memory { db.pragma_update(None, "journal_mode", "WAL")?; }
        db.pragma_update(None, "synchronous", "FULL")?;
        let tx = db.transaction()?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!((0..=3).contains(&version), "unsupported database schema version {version}");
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
        tx.commit()?;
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
    if !waiting_input && !proposed_calls {
        let parent: Option<String> =
            tx.query_row("SELECT parent_id FROM agents WHERE id=?1", [id], |r| {
                r.get(0)
            })?;
        if let Some(parent) = parent {
            let summary: String = text.chars().take(2048).collect();
            let notice = format!("Child {id} completed: {summary}");
            insert_mail(tx, &parent, Some(id), "child_completed", &notice, false)?;
            message(tx, &parent, "user", &notice)?;
            event(
                tx,
                &parent,
                "child_completed",
                json!({"child_id": id, "run_id": run_id}),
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

fn bounded(s: &str, max: usize, label: &str) -> Result<()> {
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
    }
    Ok(())
}
fn capped(n: usize, cap: usize) -> i64 {
    n.min(cap) as i64
}

fn apply_command(tx: &Transaction<'_>, command: Command) -> Result<(String, &'static str, Value)> {
    match command {
        Command::CreateRoot { name } => {
            let id = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO agents(id,root_id,name,state,depth) VALUES (?1,?1,?2,'idle',0)",
                params![id, name],
            )?;
            Ok((id, "created", json!({"name": name})))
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
            ensure!(depth < 16, "maximum agent depth exceeded");
            let count: i64 = tx.query_row(
                "SELECT count(*) FROM agents WHERE root_id=?1",
                [&parent.root_id],
                |r| r.get(0),
            )?;
            ensure!(count < 256, "maximum agents per root exceeded");
            let id = Uuid::new_v4().to_string();
            tx.execute("INSERT INTO agents(id,parent_id,root_id,name,state,depth) VALUES (?1,?2,?3,?4,'ready',?5)",
                params![id,parent_id,parent.root_id,name,depth+1])?;
            insert_mail(tx, &id, Some(&parent_id), "prompt", &prompt, true)?;
            message(tx, &id, "user", &prompt)?;
            Ok((id, "spawned", json!({"parent_id": parent_id, "name": name})))
        }
        Command::Send {
            target_id,
            source_id,
            text,
        } => {
            inbound(tx, &target_id, source_id.as_deref(), &text, "send")?;
            Ok((
                target_id,
                "sent",
                json!({"source_id": source_id, "text": text}),
            ))
        }
        Command::Steer { target_id, text } => {
            inbound(tx, &target_id, None, &text, "steer")?;
            Ok((target_id, "steered", json!({"text": text})))
        }
        Command::Cancel { target_id } => {
            get_agent(tx, &target_id)?;
            // The tree is depth-bounded at insertion. Fence every descendant even if already
            // idle; preserve unconsumed input as evidence for inspection.
            let ids: Vec<String> = {
                let mut stmt = tx.prepare("WITH RECURSIVE subtree(id) AS (SELECT id FROM agents WHERE id=?1 UNION ALL SELECT a.id FROM agents a JOIN subtree s ON a.parent_id=s.id) SELECT id FROM subtree")?;
                stmt.query_map([&target_id], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?
            };
            for id in &ids {
                settle_run_invocations(tx, id, true)?;
                tx.execute("UPDATE runs SET state='cancelled'  WHERE id=(SELECT active_run FROM agents WHERE id=?1)", [id])?;
                tx.execute("UPDATE agents SET state='cancelled', generation=generation+1, active_run=NULL WHERE id=?1", [id])?;
                tx.execute("UPDATE mail SET status='pending', run_id=NULL WHERE target_id=?1 AND status='claimed'", [id])?;
                event(tx, id, "cancelled", json!({"by": target_id}))?;
            }
            Ok((target_id, "cancel_subtree", json!({"count": ids.len()})))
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
                   AND json_array_length(json_extract(p.response,'$.tool_calls'))>0)",
                [&target_id], |r| r.get(0))?;
            ensure!(
                !proposals,
                "unresolved model tool proposals cannot be retried or replayed as executed history"
            );
            tx.execute(
                "UPDATE agents SET state='ready', generation=generation+1 WHERE id=?1",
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
    insert_mail(tx, target, source, kind, text, true)?;
    message(tx, target, "user", text)?;
    tx.execute(
        "UPDATE agents SET state='ready' WHERE id=?1 AND state IN ('idle','waiting_input')",
        [target],
    )?;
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
    let mut stmt =
        db.prepare("SELECT id,agent_id,role,content FROM messages WHERE agent_id=?1 ORDER BY id")?;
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
