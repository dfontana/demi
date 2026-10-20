//! Narrow SQLite-worker hooks for the frontend capability. No external waits here.
use super::*;
use crate::client::{
    Acceptance, CLIENT_SCHEMA_VERSION, ClientSnapshot, Cursor, EventBatch, EventEnvelope,
    EventOrigin, Scope,
};

fn authorize_agent(db: &rusqlite::Connection, scope: &Scope, id: &str) -> Result<Agent> {
    let agent = get_agent(db, id)?;
    if let Scope::Root(root) = scope {
        ensure!(agent.root_id == *root, "client scope denied");
    }
    Ok(agent)
}

pub(super) fn authorize_root(db: &rusqlite::Connection, scope: &Scope, root: &str) -> Result<()> {
    ensure!(
        authorize_agent(db, scope, root)?.parent_id.is_none(),
        "root required"
    );
    Ok(())
}

pub(super) fn authorize_command(
    db: &rusqlite::Connection,
    scope: &Scope,
    command: &Command,
) -> Result<()> {
    match command {
        Command::CreateRoot { .. } => {
            ensure!(matches!(scope, Scope::LocalOwner), "client scope denied")
        }
        Command::Spawn { parent_id, .. } => {
            authorize_agent(db, scope, parent_id)?;
        }
        Command::Send {
            target_id,
            source_id,
            ..
        } => {
            // ClientCommand cannot construct an actor; retain this check at the worker boundary.
            ensure!(source_id.is_none(), "client actor denied");
            authorize_agent(db, scope, target_id)?;
        }
        Command::SubmitTask { root_id, .. } => authorize_root(db, scope, root_id)?,
        Command::Steer { target_id, .. }
        | Command::Cancel { target_id }
        | Command::Retry { target_id } => {
            authorize_agent(db, scope, target_id)?;
        }
    }
    Ok(())
}

fn root_filter(scope: &Scope) -> Option<&str> {
    match scope {
        Scope::LocalOwner => None,
        Scope::Root(root) => Some(root),
    }
}

fn agents(db: &rusqlite::Connection, scope: &Scope) -> Result<Vec<Agent>> {
    let mut stmt = db.prepare("SELECT id,parent_id,root_id,name,state,generation FROM agents WHERE (?1 IS NULL OR root_id=?1) ORDER BY rowid")?;
    Ok(stmt
        .query_map([root_filter(scope)], agent_row)?
        .collect::<rusqlite::Result<_>>()?)
}

fn head(db: &rusqlite::Connection) -> Result<Cursor> {
    Ok(Cursor(db.query_row(
        "SELECT coalesce(max(id),0) FROM events",
        [],
        |r| r.get(0),
    )?))
}

impl Store {
    pub(crate) fn client_identity(&self) -> Arc<()> {
        Arc::clone(&self.identity)
    }

    pub(crate) async fn client_progress_allowed(
        &self,
        scope: Scope,
        progress: &crate::ProviderProgress,
    ) -> Result<bool> {
        let (agent, run) = (progress.agent_id.clone(), progress.run_id.clone());
        self.db.call_raw(move |db| -> Result<_> {
            Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM agents a JOIN runs r ON r.agent_id=a.id WHERE a.id=?1 AND r.id=?2 AND (?3 IS NULL OR a.root_id=?3))", params![agent, run, root_filter(&scope)], |r| r.get(0))?)
        }).await?
    }

    pub(crate) async fn client_execute(
        &self,
        scope: Scope,
        key: &str,
        command: Command,
    ) -> Result<Acceptance> {
        let receipt = self.execute_as(key, command, Some(scope)).await?;
        Ok(Acceptance {
            schema_version: CLIENT_SCHEMA_VERSION,
            command_id: key.to_owned(),
            agent_id: receipt.agent_id,
            cursor: Cursor(receipt.event_id),
        })
    }

    pub(crate) async fn client_check_root(&self, scope: Scope, root: &str) -> Result<()> {
        bounded(root, 128, "root id")?;
        let root = root.to_owned();
        self.db
            .call_raw(move |db| authorize_root(db, &scope, &root))
            .await?
    }

    pub(crate) async fn client_agents(&self, scope: Scope) -> Result<Vec<Agent>> {
        self.db.call_raw(move |db| agents(db, &scope)).await?
    }

    pub(crate) async fn client_snapshot(&self, scope: Scope, id: &str) -> Result<ClientSnapshot> {
        bounded(id, 128, "agent id")?;
        let id = id.to_owned();
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let agent = authorize_agent(&tx, &scope, &id)?;
                let snapshot = Snapshot {
                    agent,
                    messages: messages(&tx, &id)?,
                    mailbox: mail(&tx, &id, "pending")?,
                };
                let result = ClientSnapshot {
                    schema_version: CLIENT_SCHEMA_VERSION,
                    branch_id: super::conversation::branch(&tx, &id)?,
                    conversation: if super::conversation::branch(&tx, &id)?.is_some() {
                        Some(super::conversation::view(&tx, &snapshot.agent.root_id)?)
                    } else {
                        None
                    },
                    snapshot,
                    agents: agents(&tx, &scope)?,
                    cursor: head(&tx)?,
                    retention_floor: Cursor(0),
                };
                tx.commit()?;
                Ok(result)
            })
            .await?
    }

    pub(crate) async fn client_search(
        &self,
        scope: Scope,
        root: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        bounded(root, 128, "root id")?;
        ensure!(
            query.len() <= 512 && !query.contains('\0'),
            "invalid search query"
        );
        let root = root.to_owned();
        let empty = query.trim().is_empty() || limit == 0;
        let query = format!("\"{}\"", query.replace('"', "\"\""));
        let limit = capped(limit, 100);
        self.db.call_raw(move |db| -> Result<_> {
            // Even empty/zero-limit queries must enforce authorization.
            authorize_root(db, &scope, &root)?;
            if empty { return Ok(Vec::new()); }
            let mut stmt = db.prepare("SELECT m.id,m.agent_id,m.content FROM message_fts f JOIN messages m ON m.id=f.rowid JOIN agents a ON a.id=m.agent_id WHERE message_fts MATCH ?1 AND a.root_id=?2 ORDER BY m.id LIMIT ?3")?;
            Ok(stmt.query_map(params![query, root, limit], |r| Ok(SearchHit { message_id: r.get(0)?, agent_id: r.get(1)?, content: r.get(2)? }))?.collect::<rusqlite::Result<_>>()?)
        }).await?
    }

    pub(crate) async fn client_replay(
        &self,
        scope: Scope,
        after: Cursor,
        limit: usize,
    ) -> Result<EventBatch> {
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let head = head(&tx)?;
                ensure!(after <= head, "event cursor is ahead of this database");
                // There is no pruning API; every cursor >= 0 is retained. Filtering is
                // applied before LIMIT, so another root's traffic cannot starve this one.
                let mut stmt = tx.prepare(
                    "SELECT e.id,e.agent_id,e.kind,e.payload,
                EXISTS(SELECT 1 FROM commands c WHERE c.event_id=e.id)
                FROM events e JOIN agents a ON a.id=e.agent_id
                WHERE e.id>?1 AND (?2 IS NULL OR a.root_id=?2) ORDER BY e.id LIMIT ?3",
                )?;
                let rows = stmt
                    .query_map(
                        params![after.0, root_filter(&scope), (limit + 1) as i64],
                        |r| {
                            Ok((
                                r.get::<_, i64>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, bool>(4)?,
                            ))
                        },
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let has_more = rows.len() > limit;
                let mut events = Vec::with_capacity(rows.len().min(limit));
                for (id, agent_id, kind, payload, command) in rows.into_iter().take(limit) {
                    let payload: Value = serde_json::from_str(&payload)?;
                    let run_id = recorded_run(&tx, id, &agent_id, &kind, &payload)?;
                    let origin = if command {
                        EventOrigin::RecordedCommand
                    } else if run_id.is_some() {
                        EventOrigin::RecordedRun
                    } else {
                        EventOrigin::Kernel
                    };
                    events.push(EventEnvelope {
                        schema_version: CLIENT_SCHEMA_VERSION,
                        cursor: Cursor(id),
                        branch_id: super::conversation::branch(&tx, &agent_id)?,
                        agent_id,
                        run_id,
                        origin,
                        kind,
                        payload,
                    });
                }
                let cursor = if has_more {
                    events.last().expect("positive batch limit").cursor
                } else {
                    head
                };
                Ok(EventBatch {
                    schema_version: CLIENT_SCHEMA_VERSION,
                    events,
                    cursor,
                    has_more,
                    head,
                    retention_floor: Cursor(0),
                })
            })
            .await?
    }
}

// Field names alone are not foreign identities: batch waits, for example, put a
// child ID in call_id. Require the producer's event semantics, immutable record
// correlation, and durable ordering evidence; never consult current/latest work.
fn recorded_run(
    db: &rusqlite::Connection,
    event: i64,
    agent: &str,
    kind: &str,
    payload: &Value,
) -> Result<Option<String>> {
    let run_actor = if kind == "child_completed" {
        payload.get("child_id").and_then(Value::as_str)
    } else {
        Some(agent)
    };
    if matches!(
        kind,
        "claimed"
            | "finished"
            | "waiting_input"
            | "interrupted"
            | "control_dispatched"
            | "child_completed"
    ) && let (Some(run), Some(actor)) =
        (payload.get("run_id").and_then(Value::as_str), run_actor)
    {
        return Ok(db
            .query_row(
                "SELECT r.id FROM runs r JOIN agents a ON a.id=r.agent_id
             WHERE r.id=?1 AND r.agent_id=?2 AND (a.id=?3 OR a.parent_id=?3)
             AND EXISTS(SELECT 1 FROM events e WHERE e.agent_id=r.agent_id AND e.kind='claimed'
                 AND e.id<=?4 AND json_extract(e.payload,'$.run_id')=r.id)",
                params![run, actor, agent, event],
                |r| r.get(0),
            )
            .optional()?);
    }
    if matches!(
        kind,
        "invocation_intent"
            | "invocation_started"
            | "invocation_succeeded"
            | "invocation_error"
            | "invocation_late_result"
            | "invocation_reconciled"
            | "approval_pending"
            | "approval_parked"
            | "approval_decided"
            | "approval_call_closed"
    ) && let Some(id) = payload.get("id").and_then(Value::as_str)
    {
        return Ok(db
            .query_row(
                "SELECT i.run_id FROM invocations i WHERE i.id=?1 AND i.agent_id=?2
             AND EXISTS(SELECT 1 FROM events e WHERE e.agent_id=i.agent_id AND e.id<=?3
                 AND e.kind IN ('invocation_intent','approval_pending','approval_parked')
                 AND json_extract(e.payload,'$.id')=i.id)",
                params![id, agent, event],
                |r| r.get(0),
            )
            .optional()?);
    }
    // These producers really reference control calls. Other call_id fields (native
    // and approval results, and especially batch waits) must not fall through here.
    let (actor, operation) = match kind {
        "delegated" => (
            payload.get("parent_id").and_then(Value::as_str),
            "spawn_agent",
        ),
        "waiting_input" | "input_answered" => (Some(agent), "request_input"),
        "child_wait_delivered" => (Some(agent), "await_agent"),
        _ => return Ok(None),
    };
    let (Some(actor), Some(call)) = (actor, payload.get("call_id").and_then(Value::as_str)) else {
        return Ok(None);
    };
    Ok(db.query_row(
        "SELECT c.run_id FROM control_calls c WHERE c.agent_id=?1 AND c.call_id=?2 AND c.name=?3
         AND EXISTS(SELECT 1 FROM events e WHERE e.agent_id=c.agent_id AND e.kind='claimed'
             AND e.id<=?4 AND json_extract(e.payload,'$.run_id')=c.run_id)
         AND (?3<>'spawn_agent' OR json_extract(c.result,'$.child_id')=?5)
         AND (?3<>'await_agent' OR (
             json_extract(c.result,'$.child_id')=?6
             AND json_extract(c.result,'$.task_epoch')=?7
             AND json_extract(c.result,'$.task_attempt')=?8
             AND EXISTS(SELECT 1 FROM events e WHERE e.agent_id=c.agent_id
                 AND e.kind='control_dispatched' AND e.id<?4
                 AND json_extract(e.payload,'$.run_id')=c.run_id
                 AND json_extract(e.payload,'$.call_id')=c.call_id
                 AND json_extract(e.payload,'$.operation')=c.name)))",
        params![actor, call, operation, event, agent,
            payload.get("child_id").and_then(Value::as_str),
            payload.get("task_epoch").and_then(Value::as_i64),
            payload.get("task_attempt").and_then(Value::as_i64)],
        |r| r.get(0),
    ).optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ambiguous_legacy_fields_never_resolve_against_future_records() {
        let store = Store::memory().await.unwrap();
        store.db.call_raw(|db| -> Result<()> {
            // Use the real schema, but model historical rows lacking a provable
            // relationship. Later records must not retroactively supply one.
            db.execute_batch("INSERT INTO agents(id,root_id,name,state,depth)
                    VALUES ('parent','parent','parent','idle',0);
                INSERT INTO agents(id,parent_id,root_id,name,state,depth)
                    VALUES ('child','parent','parent','child','idle',1);
                INSERT INTO runs(id,agent_id,generation,state) VALUES ('early','parent',0,'completed');
                INSERT INTO events(id,agent_id,kind,payload)
                    VALUES (1,'parent','claimed','{\"run_id\":\"early\"}');")?;
            let cases = [
                ("unknown_legacy", json!({"run_id":"late","id":"late-inv","call_id":"late-call"})),
                ("finished", json!({"run_id":"late"})),
                ("invocation_started", json!({"id":"late-inv"})),
                ("child_wait_delivered", json!({"child_id":"child","call_id":"late-call","task_epoch":1,"task_attempt":1})),
                ("native_result", json!({"invocation_id":"late-inv","call_id":"late-call"})),
            ];
            for (kind, payload) in &cases {
                assert_eq!(recorded_run(db, 2, "parent", kind, payload)?, None);
            }
            db.execute_batch("INSERT INTO runs(id,agent_id,generation,state) VALUES ('late','parent',0,'completed');
                INSERT INTO invocations(id,run_id,agent_id,generation,intent,state)
                    VALUES ('late-inv','late','parent',0,'{}','succeeded');
                INSERT INTO control_calls(agent_id,call_id,run_id,name,arguments,task_epoch,result)
                    VALUES ('parent','late-call','early','await_agent','{}',1,
                        '{\"child_id\":\"child\",\"task_epoch\":1,\"task_attempt\":1}');
                INSERT INTO events(id,agent_id,kind,payload) VALUES
                    (3,'parent','claimed','{\"run_id\":\"late\"}'),
                    (4,'parent','invocation_intent','{\"id\":\"late-inv\",\"run_id\":\"late\"}'),
                    (5,'parent','control_dispatched','{\"run_id\":\"early\",\"call_id\":\"late-call\",\"operation\":\"await_agent\"}');")?;
            for (kind, payload) in &cases {
                assert_eq!(recorded_run(db, 2, "parent", kind, payload)?, None, "{kind}");
            }
            // Actual record identity/order still resolves, without guessing from
            // the agent's now-newest run. Cross-agent run fields are not evidence.
            assert_eq!(recorded_run(db, 6, "parent", "child_wait_delivered", &cases[3].1)?, Some("early".into()));
            assert_eq!(recorded_run(db, 6, "parent", "invocation_started", &cases[2].1)?, Some("late".into()));
            assert_eq!(recorded_run(db, 6, "parent", "finished", &cases[1].1)?, Some("late".into()));
            assert_eq!(recorded_run(db, 6, "child", "finished", &cases[1].1)?, None);
            Ok(())
        }).await.unwrap().unwrap();
    }
}
