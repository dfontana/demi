//! Context/search operations run entirely on the Store's SQLite worker.
use super::*;
use crate::context::{
    self, CompactionBasis, CompactionSource, ContextSummary, SearchPage, SearchRequest,
    SummaryMetadata,
};

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS search_retention(
            agent_id TEXT PRIMARY KEY REFERENCES agents(id), through_id INTEGER NOT NULL CHECK(through_id>=0));
        CREATE TABLE IF NOT EXISTS context_summaries(
            id TEXT PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents(id), revision INTEGER NOT NULL,
            record TEXT NOT NULL, UNIQUE(agent_id,revision));
        CREATE TABLE IF NOT EXISTS selected_context(
            agent_id TEXT PRIMARY KEY REFERENCES agents(id), summary_id TEXT REFERENCES context_summaries(id));")?;
    tx.prepare("SELECT agent_id,through_id FROM search_retention LIMIT 0")?;
    tx.prepare("SELECT id,agent_id,revision,record FROM context_summaries LIMIT 0")?;
    tx.prepare("SELECT agent_id,summary_id FROM selected_context LIMIT 0")?;
    // External content is the same filtered view used by rebuild. No private
    // approvals, closure evidence, events, mail duplicates or summaries enter it.
    tx.execute_batch("DROP TRIGGER IF EXISTS message_fts_insert;
        DROP TRIGGER IF EXISTS message_fts_delete;
        DROP TABLE message_fts;
        DROP VIEW IF EXISTS searchable_messages;
        CREATE VIEW searchable_messages AS
            SELECT m.id,m.content FROM messages m LEFT JOIN search_retention s ON s.agent_id=m.agent_id
            WHERE m.id>coalesce(s.through_id,0) AND m.role IN ('user','assistant','assistant_calls','tool_result');
        CREATE VIRTUAL TABLE message_fts USING fts5(content, content='searchable_messages', content_rowid='id');
        CREATE TRIGGER message_fts_insert AFTER INSERT ON messages
            WHEN new.id>coalesce((SELECT through_id FROM search_retention WHERE agent_id=new.agent_id),0)
            AND new.role IN ('user','assistant','assistant_calls','tool_result') BEGIN
            INSERT INTO message_fts(rowid,content) VALUES(new.id,new.content);
        END;
        CREATE TRIGGER IF NOT EXISTS messages_immutable_update BEFORE UPDATE ON messages BEGIN
            SELECT RAISE(ABORT,'source messages are immutable'); END;
        CREATE TRIGGER IF NOT EXISTS messages_immutable_delete BEFORE DELETE ON messages BEGIN
            SELECT RAISE(ABORT,'source messages are immutable'); END;
        CREATE TRIGGER IF NOT EXISTS summaries_immutable_update BEFORE UPDATE ON context_summaries BEGIN
            SELECT RAISE(ABORT,'context summaries are immutable'); END;
        CREATE TRIGGER IF NOT EXISTS summaries_immutable_delete BEFORE DELETE ON context_summaries BEGIN
            SELECT RAISE(ABORT,'context summaries are immutable'); END;
        INSERT INTO message_fts(message_fts) VALUES('rebuild');
        PRAGMA user_version=10;")?;
    Ok(())
}

fn editable(db: &rusqlite::Connection, agent: &str, generation: i64) -> Result<()> {
    let a = get_agent(db, agent)?;
    ensure!(a.generation == generation, "stale context generation");
    ensure!(
        matches!(
            a.state,
            AgentState::Idle | AgentState::Ready | AgentState::WaitingInput
        ),
        "context cannot change during active or interrupted work"
    );
    let busy: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM waits WHERE agent_id=?1
        UNION ALL SELECT 1 FROM native_calls WHERE agent_id=?1 AND result IS NULL
        UNION ALL SELECT 1 FROM approval_calls WHERE agent_id=?1 AND result IS NULL
        UNION ALL SELECT 1 FROM invocations WHERE agent_id=?1 AND state IN ('intent','started','unknown'))", [agent], |r| r.get(0))?;
    ensure!(
        !busy,
        "context cannot change with outstanding waits or effects"
    );
    Ok(())
}
fn load_source(
    db: &rusqlite::Connection,
    agent: &str,
    generation: i64,
    through: i64,
) -> Result<CompactionSource> {
    let mut stmt = db.prepare("SELECT id,agent_id,role,content FROM messages WHERE agent_id=?1 AND id<=?2 ORDER BY id LIMIT ?3")?;
    let messages = stmt
        .query_map(
            params![agent, through, context::MAX_SOURCE_MESSAGES as i64 + 1],
            |r| {
                Ok(Message {
                    id: r.get(0)?,
                    agent_id: r.get(1)?,
                    role: r.get(2)?,
                    content: r.get(3)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(
        messages.last().is_some_and(|m| m.id == through),
        "source endpoint not found"
    );
    context::source(agent, generation, messages)
}
fn summary(db: &rusqlite::Connection, id: &str) -> Result<ContextSummary> {
    let record: String = db.query_row(
        "SELECT record FROM context_summaries WHERE id=?1",
        [id],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&record)?)
}
fn verify(db: &rusqlite::Connection, s: &ContextSummary) -> Result<()> {
    context::summary_text(s)?;
    let current = load_source(
        db,
        &s.basis.agent_id,
        s.basis.generation,
        s.basis.source_end,
    )?;
    ensure!(current.basis == s.basis, "stale compaction source");
    Ok(())
}
fn repeated(tx: &Transaction<'_>, key: &str, request: &str) -> Result<Option<Receipt>> {
    let old: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT command,agent_id,event_id FROM commands WHERE id=?1",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    old.map(|(old, agent_id, event_id)| {
        ensure!(old == request, "command id reused with different content");
        Ok(Receipt { agent_id, event_id })
    })
    .transpose()
}
fn record(
    tx: &Transaction<'_>,
    key: &str,
    request: &str,
    agent: &str,
    kind: &str,
    payload: Value,
) -> Result<Receipt> {
    let event_id = event(tx, agent, kind, payload)?;
    tx.execute(
        "INSERT INTO commands(id,command,agent_id,event_id) VALUES(?1,?2,?3,?4)",
        params![key, request, agent, event_id],
    )?;
    Ok(Receipt {
        agent_id: agent.into(),
        event_id,
    })
}
impl Store {
    /// Literal Unicode FTS5 phrase, keyset-paged within a root and optional agent.
    /// Punctuation-only/empty queries return no hits. Not a prompt selection API.
    pub async fn search_page(&self, request: SearchRequest) -> Result<SearchPage> {
        self.search_page_as(request, None).await
    }

    pub(crate) async fn search_page_as(
        &self,
        request: SearchRequest,
        scope: Option<crate::client::Scope>,
    ) -> Result<SearchPage> {
        bounded(&request.root_id, 128, "root id")?;
        ensure!(
            request.query.len() <= 512 && !request.query.contains('\0'),
            "search query must be at most 512 bytes without NUL"
        );
        ensure!(
            request.after >= 0 && request.through.is_none_or(|n| n >= request.after),
            "invalid search cursor"
        );
        ensure!(
            (1..=100).contains(&request.limit),
            "search limit must be 1..100"
        );
        if let Some(agent) = &request.agent_id {
            bounded(agent, 128, "agent id")?;
        }
        self.db
            .call_raw(move |db| -> Result<_> {
                // Authorize on the worker before any result, including empty queries.
                if let Some(scope) = &scope {
                    super::client::authorize_root(db, scope, &request.root_id)?;
                }
                let root = get_agent(db, &request.root_id)?;
                ensure!(root.parent_id.is_none(), "search requires a root");
                if let Some(agent) = &request.agent_id {
                    ensure!(
                        get_agent(db, agent)?.root_id == root.id,
                        "search agent is outside root"
                    );
                }
                let through = request.through.unwrap_or(db.query_row(
                    "SELECT coalesce(max(id),0) FROM messages",
                    [],
                    |r| r.get(0),
                )?);
                ensure!(request.after <= through, "invalid search cursor");
                let mut hits = Vec::new();
                if !request.query.trim().is_empty() {
                    let query = format!("\"{}\"", request.query.replace('"', "\"\""));
                    let mut stmt = db.prepare(
                        "SELECT m.id,m.agent_id,m.content FROM message_fts f
                    JOIN messages m ON m.id=f.rowid JOIN agents a ON a.id=m.agent_id
                    WHERE message_fts MATCH ?1 AND a.root_id=?2 AND (?3 IS NULL OR m.agent_id=?3)
                    AND m.id>?4 AND m.id<=?5 ORDER BY m.id LIMIT ?6",
                    )?;
                    hits = stmt
                        .query_map(
                            params![
                                query,
                                root.id,
                                request.agent_id,
                                request.after,
                                through,
                                request.limit as i64 + 1
                            ],
                            |r| {
                                Ok(SearchHit {
                                    message_id: r.get(0)?,
                                    agent_id: r.get(1)?,
                                    content: r.get(2)?,
                                })
                            },
                        )?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                }
                let next_after = if hits.len() > request.limit {
                    hits.truncate(request.limit);
                    hits.last().map(|h| h.message_id)
                } else {
                    None
                };
                Ok(SearchPage {
                    hits,
                    through,
                    next_after,
                })
            })
            .await?
    }

    /// Deterministically rebuild only the eligible message projection. No prompt changes.
    pub async fn rebuild_search(&self) -> Result<()> {
        self.db
            .call_raw(|db| -> Result<_> {
                let tx = db.transaction()?;
                tx.execute("INSERT INTO message_fts(message_fts) VALUES('rebuild')", [])?;
                tx.commit()?;
                Ok(())
            })
            .await?
    }

    /// Search-only retention/exclusion through an exact message ID (0 restores all).
    /// Does not purge originals, mail, selected summaries, or provider context.
    pub async fn set_search_retention(
        &self,
        command_id: &str,
        agent: &str,
        generation: i64,
        through: i64,
    ) -> Result<Receipt> {
        bounded(command_id, 128, "command id")?;
        bounded(agent, 128, "agent id")?;
        ensure!(through >= 0, "invalid retention cutoff");
        let (key, agent) = (command_id.to_owned(), agent.to_owned());
        let request = serde_json::to_string(
            &json!({"type":"search_retention","agent_id":agent,"generation":generation,"through":through}),
        )?;
        self.db.call_raw(move |db| -> Result<_> {
            let tx=db.transaction()?;
            if let Some(receipt)=repeated(&tx,&key,&request)? {return Ok(receipt);}
            ensure!(get_agent(&tx,&agent)?.generation==generation,"stale context generation");
            if through>0 { ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE agent_id=?1 AND id=?2)",params![agent,through],|r|r.get::<_,bool>(0))?,"retention endpoint not found"); }
            tx.execute("INSERT INTO search_retention(agent_id,through_id) VALUES(?1,?2) ON CONFLICT(agent_id) DO UPDATE SET through_id=excluded.through_id",params![agent,through])?;
            tx.execute("INSERT INTO message_fts(message_fts) VALUES('rebuild')",[])?;
            let receipt=record(&tx,&key,&request,&agent,"search_retention_changed",json!({"through":through}))?;
            tx.commit()?; Ok(receipt)
        }).await?
    }

    /// Frozen source for local/manual summary generation outside transactions.
    pub async fn compaction_source(&self, agent: &str, through: i64) -> Result<CompactionSource> {
        bounded(agent, 128, "agent id")?;
        let agent = agent.to_owned();
        self.db
            .call_raw(move |db| -> Result<_> {
                let generation = get_agent(db, &agent)?.generation;
                editable(db, &agent, generation)?;
                load_source(db, &agent, generation, through)
            })
            .await?
    }

    /// Explicit caller action both persists a new immutable summary version and
    /// selects it. No model is invoked. Exact repeats are event-free across reopen.
    pub async fn compact_context(
        &self,
        command_id: &str,
        basis: CompactionBasis,
        text: String,
        metadata: SummaryMetadata,
    ) -> Result<ContextSummary> {
        bounded(command_id, 128, "command id")?;
        bounded(&basis.agent_id, 128, "agent id")?;
        ensure!(
            basis.source_ids.len() <= context::MAX_SOURCE_MESSAGES,
            "source count exceeds bounds"
        );
        // Bound caller data before serializing the idempotency record.
        bounded(&text, context::MAX_SUMMARY_BYTES, "summary")?;
        bounded(&metadata.provenance, 256, "summary provenance")?;
        ensure!(basis.source_sha256.len() == 64, "invalid source hash");
        if let Some(model) = &metadata.model {
            bounded(&model.provider, 128, "summary provider")?;
            bounded(&model.model, 128, "summary model")?;
        }
        let key = command_id.to_owned();
        let request = serde_json::to_string(
            &json!({"type":"compact_context","basis":basis,"text":text,"metadata":metadata}),
        )?;
        self.db.call_raw(move |db| -> Result<_> {
            let tx=db.transaction()?;
            if repeated(&tx,&key,&request)?.is_some() {return summary(&tx,&key);}
            editable(&tx,&basis.agent_id,basis.generation)?;
            let revision: i64=tx.query_row("SELECT coalesce(max(revision),0)+1 FROM context_summaries WHERE agent_id=?1",[&basis.agent_id],|r|r.get(0))?;
            let s=ContextSummary {id:key.clone(),version:context::SUMMARY_VERSION,revision,basis,text,metadata};
            verify(&tx,&s)?;
            tx.execute("INSERT INTO context_summaries(id,agent_id,revision,record) VALUES(?1,?2,?3,?4)",params![s.id,s.basis.agent_id,s.revision,serde_json::to_string(&s)?])?;
            tx.execute("INSERT INTO selected_context(agent_id,summary_id) VALUES(?1,?2) ON CONFLICT(agent_id) DO UPDATE SET summary_id=excluded.summary_id",params![s.basis.agent_id,s.id])?;
            record(&tx,&key,&request,&s.basis.agent_id,"context_compacted",json!({"summary_id":s.id,"revision":s.revision,"version":s.version,"source_start":s.basis.source_start,"source_end":s.basis.source_end}))?;
            tx.commit()?; Ok(s)
        }).await?
    }

    /// Explicitly reselect a preserved version or clear selection. Stale versions
    /// are rejected. Clearing also works in fenced NeedsAttention/Cancelled states;
    /// it never reconciles effects, retries, revives or schedules the agent.
    pub async fn select_context_summary(
        &self,
        command_id: &str,
        agent: &str,
        generation: i64,
        summary_id: Option<&str>,
    ) -> Result<Receipt> {
        bounded(command_id, 128, "command id")?;
        bounded(agent, 128, "agent id")?;
        if let Some(id) = summary_id {
            bounded(id, 128, "summary id")?;
        }
        let (key, agent, id) = (
            command_id.to_owned(),
            agent.to_owned(),
            summary_id.map(str::to_owned),
        );
        let request = serde_json::to_string(
            &json!({"type":"select_context_summary","agent_id":agent,"generation":generation,"summary_id":id}),
        )?;
        self.db.call_raw(move |db| -> Result<_> {
            let tx=db.transaction()?;
            if let Some(r)=repeated(&tx,&key,&request)? {return Ok(r);}
            if id.is_some() {
                editable(&tx,&agent,generation)?;
            } else {
                let a=get_agent(&tx,&agent)?;
                ensure!(a.generation==generation,"stale context generation");
                ensure!(matches!(a.state, AgentState::Idle | AgentState::Ready | AgentState::WaitingInput | AgentState::NeedsAttention | AgentState::Cancelled),"cannot clear context during active work");
            }
            if let Some(id)=&id {
                let s=summary(&tx,id)?;
                ensure!(s.basis.agent_id==agent && s.basis.generation==generation,"summary belongs to a different agent or generation");
                verify(&tx,&s)?;
            }
            tx.execute("INSERT INTO selected_context(agent_id,summary_id) VALUES(?1,?2) ON CONFLICT(agent_id) DO UPDATE SET summary_id=excluded.summary_id",params![agent,id])?;
            let r=record(&tx,&key,&request,&agent,"context_summary_selected",json!({"summary_id":id}))?;
            tx.commit()?; Ok(r)
        }).await?
    }

    pub async fn context_summary(&self, id: &str) -> Result<ContextSummary> {
        bounded(id, 128, "summary id")?;
        let id = id.to_owned();
        self.db.call_raw(move |db| summary(db, &id)).await?
    }

    pub async fn selected_context_summary(&self, agent: &str) -> Result<Option<ContextSummary>> {
        bounded(agent, 128, "agent id")?;
        let agent = agent.to_owned();
        self.db
            .call_raw(move |db| -> Result<_> {
                get_agent(db, &agent)?;
                selected(db, &agent)
            })
            .await?
    }

    /// Runtime's actual projection path. Selection cannot change during an active
    /// run; the work/generation and persisted source are rechecked on this worker.
    pub async fn project_context(
        &self,
        work: &Work,
        selection: crate::ProviderSelection,
    ) -> Result<crate::ProviderRequest, crate::ProviderFailure> {
        self.project_context_with_guidance(work, selection, None)
            .await
    }

    pub(crate) async fn project_context_with_guidance(
        &self,
        work: &Work,
        selection: crate::ProviderSelection,
        guidance: Option<&'static str>,
    ) -> Result<crate::ProviderRequest, crate::ProviderFailure> {
        let work = work.clone();
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                ensure!(
                    active(&tx, &work.agent.id, &work.run_id, work.generation)?,
                    "stale context work"
                );
                let entries = usize::from(guidance.is_some());
                let bytes = guidance.map_or(0, str::len);
                let projected = if let Some(s) = selected(&tx, &work.agent.id)? {
                    ensure!(
                        s.basis.generation == work.generation,
                        "stale selected summary generation"
                    );
                    verify(&tx, &s)?;
                    context::project_summary_reserved(&work, selection, &s, entries, bytes)
                } else {
                    crate::provider::project_reserved(&work, selection, entries, bytes)
                };
                Ok(projected.and_then(|mut request| {
                    if let Some(text) = guidance {
                        request.context.push(crate::ContextMessage {
                            role: crate::ContextRole::User,
                            text: text.into(),
                        });
                    }
                    if !crate::provider::valid_context(&request.context) {
                        return Err(crate::ProviderFailure::new(crate::ProviderErrorKind::Limit));
                    }
                    Ok(request)
                }))
            })
            .await
            .map_err(|_| crate::ProviderFailure::new(crate::ProviderErrorKind::Internal))?
            .map_err(|_| crate::ProviderFailure::new(crate::ProviderErrorKind::InvalidRequest))?
    }
}
fn selected(db: &rusqlite::Connection, agent: &str) -> Result<Option<ContextSummary>> {
    let id: Option<String> = db
        .query_row(
            "SELECT summary_id FROM selected_context WHERE agent_id=?1",
            [agent],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    id.map(|id| summary(db, &id)).transpose()
}
