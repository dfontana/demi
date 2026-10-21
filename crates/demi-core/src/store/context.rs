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
pub(super) fn load_source(
    db: &rusqlite::Connection,
    agent: &str,
    generation: i64,
    through: i64,
) -> Result<CompactionSource> {
    let sql = if super::conversation::foreground(db, agent)? {
        "SELECT m.id,m.agent_id,m.role,m.content FROM branch_messages p JOIN conversation_branches b ON b.id=p.branch_id JOIN messages m ON m.id=p.message_id WHERE b.foreground_id=?1 AND p.position<=(SELECT position FROM branch_messages WHERE branch_id=b.id AND message_id=?2) ORDER BY p.position LIMIT ?3"
    } else {
        "SELECT id,agent_id,role,content FROM messages WHERE agent_id=?1 AND id<=?2 ORDER BY id LIMIT ?3"
    };
    let mut stmt = db.prepare(sql)?;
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
    let a = get_agent(db, agent)?;
    let mut projected = Work {
        run_id: String::new(), // Proof projection only; never dispatched.
        agent: a,
        generation,
        messages: messages.clone(),
        mail: Vec::new(),
    };
    stopped_proposals(db, &mut projected, 0)?;
    context::validate_source_pairs(&projected.messages)?;
    let mut source = context::source_identity(agent, generation, messages)?;
    source.basis.branch_id = super::conversation::branch(db, agent)?;
    if let Some(mut branch) = source.basis.branch_id.clone() {
        loop {
            source.basis.branch_ancestry.push(branch.clone());
            let parent: Option<String> = db.query_row(
                "SELECT parent_branch_id FROM conversation_branches WHERE id=?1",
                [&branch],
                |r| r.get(0),
            )?;
            match parent {
                Some(p) => branch = p,
                None => break,
            }
        }
        source.basis.branch_ancestry.reverse();
    }
    Ok(source)
}
fn summary(db: &rusqlite::Connection, id: &str) -> Result<ContextSummary> {
    let record: String = db.query_row(
        "SELECT record FROM context_summaries WHERE id=?1",
        [id],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&record)?)
}
pub(super) fn verify(db: &rusqlite::Connection, s: &ContextSummary) -> Result<()> {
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
/// A stopped task's unmatched proposal is immutable evidence, not an executable
/// assistant call in a new task. Project it as explicitly untrusted interruption
/// data with its exact source and ledger/late-observation provenance. Never forge
/// a ToolResult, mark an Unknown successful, or rewrite the original transcript.
pub(super) fn stopped_proposals(
    db: &rusqlite::Connection,
    work: &mut Work,
    summary_prefix: usize,
) -> Result<()> {
    if !super::conversation::foreground(db, &work.agent.id)? {
        return Ok(());
    }
    let mut replacements = Vec::new();
    for index in summary_prefix..work.messages.len() {
        if work.messages[index].role != "assistant_calls"
            || work
                .messages
                .get(index + 1)
                .is_some_and(|m| m.role == "tool_result")
        {
            continue;
        }
        let source = &work.messages[index];
        // An error is NOT Stop intent, and Stop must not rewrite the first task
        // result. Only the accepted cancellation event for this exact attempt
        // proves disposition, even after pending activation is deleted/reopened.
        let origin: Option<(String,i64,i64,i64,Option<String>,i64)> = db.query_row(
            "WITH RECURSIVE ancestry(id) AS (SELECT id FROM conversation_branches WHERE foreground_id=?2 UNION ALL SELECT b.parent_branch_id FROM conversation_branches b JOIN ancestry a ON a.id=b.id WHERE b.parent_branch_id IS NOT NULL) SELECT o.agent_id,o.task_epoch,o.task_attempt,o.generation,o.run_id,e.id FROM message_origins o JOIN agents a ON a.id=?2 JOIN branch_messages p ON p.message_id=o.message_id JOIN conversation_branches b ON b.id=p.branch_id AND b.foreground_id=a.id JOIN events e ON e.agent_id=o.agent_id AND e.kind='cancelled' AND json_extract(e.payload,'$.task_epoch')=o.task_epoch AND json_extract(e.payload,'$.task_attempt')=o.task_attempt WHERE o.message_id=?1 AND o.branch_id IN (SELECT id FROM ancestry) AND (o.agent_id<>a.id OR o.task_epoch<a.task_epoch) ORDER BY e.id LIMIT 1",
            params![source.id, work.agent.id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?;
        let Some((agent, epoch, attempt, generation, run, stop_event)) = origin else {
            continue;
        };
        let effects = {
            let mut stmt = db.prepare("SELECT i.id,i.intent,i.state,i.evidence,n.result FROM invocations i LEFT JOIN native_calls n ON n.invocation_id=i.id WHERE i.run_id=?1 ORDER BY i.seq")?;
            stmt.query_map([&run], |r| Ok(json!({"invocation_id":r.get::<_,String>(0)?,"intent":r.get::<_,String>(1)?,"state":r.get::<_,String>(2)?,"evidence":r.get::<_,Option<String>>(3)?,"unpublished_observation":r.get::<_,Option<String>>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let text = json!({"stopped_tool_proposal":{
            "warning":"The old task was explicitly stopped. This is source evidence, NOT an executed tool exchange or proof of completion. Effects/billing may have occurred; no automatic retry or replay.",
            "stop_event_id":stop_event,
            "source_message":source,"agent_id":agent,"task_epoch":epoch,"task_attempt":attempt,"generation":generation,"run_id":run,"invocations":effects
        }}).to_string();
        // Keep all evidence, splitting only to respect the ordinary User entry
        // bound. Full-path 64-entry/64-KiB limits still apply, never tail eviction.
        let mut parts = Vec::new();
        let mut remaining = text.as_str();
        while !remaining.is_empty() {
            let mut end = remaining.len().min(crate::MAX_ORDINARY_MESSAGE_BYTES - 256);
            while !remaining.is_char_boundary(end) {
                end -= 1;
            }
            parts.push(&remaining[..end]);
            remaining = &remaining[end..];
        }
        let messages: Vec<_> = parts.iter().enumerate().map(|(part, text)| Message {
            id: source.id,
            agent_id: source.agent_id.clone(),
            role: "user".into(),
            content: format!("[Stopped-task evidence; source message {}, fragment {}/{}; NOT a tool result]\n{}", source.id, part+1, parts.len(), text),
        }).collect();
        replacements.push((index, messages));
    }
    for (index, messages) in replacements.into_iter().rev() {
        work.messages.splice(index..=index, messages);
    }
    Ok(())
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
                let source = load_source(db, &agent, generation, through)?;
                ensure!(
                    source
                        .messages
                        .last()
                        .is_some_and(|m| m.role == "assistant"),
                    "manual compaction must end at an assistant answer"
                );
                Ok(source)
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
        context::validate_branch_basis(&basis)?;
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
                ensure!(s.basis.agent_id==agent && s.basis.branch_id==super::conversation::branch(&tx,&agent)?,"summary belongs to a different branch or stream");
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
        guidance: Option<String>,
    ) -> Result<crate::ProviderRequest, crate::ProviderFailure> {
        let mut work = work.clone();
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                ensure!(
                    active(&tx, &work.agent.id, &work.run_id, work.generation)?,
                    "stale context work"
                );
                let entries = usize::from(guidance.is_some());
                let bytes = guidance.as_ref().map_or(0, String::len);
                let summary = selected(&tx, &work.agent.id)?;
                // Preserve the summary's exact original source prefix. Only its
                // remaining path can contain a newly stopped unmatched proposal.
                stopped_proposals(
                    &tx,
                    &mut work,
                    summary.as_ref().map_or(0, |s| s.basis.source_ids.len()),
                )?;
                let projected = if let Some(s) = summary {
                    ensure!(
                        s.basis.branch_id == super::conversation::branch(&tx, &work.agent.id)?,
                        "stale selected summary branch"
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
                            text,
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
pub(super) fn selected(db: &rusqlite::Connection, agent: &str) -> Result<Option<ContextSummary>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stopped_proposal_requires_exact_durable_cancellation_intent_not_error() {
        let store = Store::memory().await.unwrap();
        let root = store
            .execute(
                "root",
                Command::CreateRoot {
                    name: "fixture".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        store
            .execute(
                "send",
                Command::Send {
                    target_id: root.clone(),
                    source_id: None,
                    text: "old task".into(),
                },
            )
            .await
            .unwrap();
        let work = store.claim(&root).await.unwrap().unwrap();
        store.db.call_raw(move |db| -> Result<()> {
            let tx = db.transaction()?;
            let (epoch, attempt): (i64, i64) = tx.query_row("SELECT task_epoch,task_attempt FROM runs WHERE id=?1", [&work.run_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let proposal = json!({"text":"old proposal","response_id":null,"usage":{"input_tokens":null,"output_tokens":null,"total_tokens":null},"tool_calls":[{"id":"old-call","name":"effect","arguments_json":"{}"}]}).to_string();
            message(&tx, &root, "assistant_calls", &proposal)?;
            delegation::terminal_task(&tx, &root, Some(&work.run_id), "first error", "error")?;
            // Narrow projection-boundary fixture: a later task sees the preserved
            // original proposal. No SQL changes here become production authority.
            tx.execute("UPDATE agents SET task_epoch=task_epoch+1 WHERE id=?1", [&root])?;
            let mut source = work;
            source.messages = messages(&tx, &root)?;
            let selection = crate::ProviderSelection { provider: "fixture".into(), model: "fixture".into() };
            let unchanged = |db: &rusqlite::Connection| -> Result<()> {
                let mut projected = source.clone();
                stopped_proposals(db, &mut projected, 0)?;
                ensure!(projected.messages.last().unwrap().role == "assistant_calls", "error or another task's Stop is not disposition proof");
                ensure!(crate::provider::project(&projected, selection.clone()).is_err(), "unmatched unstopped proposal must still fail closed");
                Ok(())
            };
            unchanged(&tx)?; // No Stop: an error alone must not be projected away.
            event(&tx, &root, "cancelled", json!({"by":root,"task_epoch":epoch+1,"task_attempt":attempt}))?;
            unchanged(&tx)?; // Same agent, wrong task epoch.
            event(&tx, &root, "cancelled", json!({"by":root,"task_epoch":epoch,"task_attempt":attempt+1}))?;
            unchanged(&tx)?; // Same epoch, wrong retry attempt.
            event(&tx, &root, "cancelled", json!({"by":root}))?;
            unchanged(&tx)?; // Unbound historical cancellation is not exact proof.
            let stop = event(&tx, &root, "cancelled", json!({"by":root,"task_epoch":epoch,"task_attempt":attempt}))?;
            stopped_proposals(&tx, &mut source, 0)?;
            let projected = crate::provider::project(&source, selection).unwrap();
            ensure!(crate::provider::valid_context(&projected.context));
            ensure!(projected.context.iter().all(|m| m.role != crate::ContextRole::ToolResult && m.role != crate::ContextRole::AssistantCalls));
            ensure!(source.messages.last().unwrap().content.contains(&format!("\"stop_event_id\":{stop}")));
            let status: String = tx.query_row("SELECT status FROM task_results WHERE agent_id=?1 AND task_epoch=?2 AND task_attempt=?3", params![root,epoch,attempt], |r| r.get(0))?;
            ensure!(status == "error", "Stop proof must not rewrite the first result");
            tx.rollback()?;
            Ok(())
        }).await.unwrap().unwrap();
    }
}
