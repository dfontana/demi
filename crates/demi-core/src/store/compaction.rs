//! Retained runtime context preparation. No provider wait runs on the SQLite worker.
use super::*;
use crate::{EffectClass, InvocationIntent, InvocationState};
use crate::{
    Provider, ProviderErrorKind, ProviderFailure, ProviderProgress, ProviderRequest,
    ProviderResponse, ProviderSelection, ToolDefinition,
    context::{CompactionBasis, ContextSummary, SummaryMetadata},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::broadcast;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Job {
    id: String,
    run_id: String,
    basis: CompactionBasis,
    previous: Option<String>,
    selection: ProviderSelection,
    request: ProviderRequest,
    budget_bytes: usize,
    focus: Option<(i64, String)>,
}
pub(crate) struct PreparedContext {
    pub request: Option<ProviderRequest>,
    pub maintenance: bool,
}
fn failure() -> ProviderFailure {
    ProviderFailure::new(ProviderErrorKind::Limit)
}

/// Every represented original prefix is bound independently of execution epoch.
/// Repeated compaction consumes its prior source-bound summary plus NEW originals;
/// it never silently discards an old prefix or imports another branch's summary.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn prepare_context(
    store: &Store,
    provider: &dyn Provider,
    work: Work,
    selected: Option<(ProviderSelection, Option<String>)>,
    tools: Vec<ToolDefinition>,
    invocation_id: String,
    progress: broadcast::Sender<ProviderProgress>,
    cancelled: Arc<AtomicBool>,
) -> Result<PreparedContext, ProviderFailure> {
    let focus = store.compaction_focus(&work).await.map_err(|_| failure())?;
    let maintenance = focus.is_some();
    let Some((selection, guidance)) = selected else {
        if maintenance {
            return Err(ProviderFailure::new(ProviderErrorKind::InvalidRequest));
        }
        return Ok(PreparedContext {
            request: None,
            maintenance: false,
        });
    };
    // The model metadata is user supplied. Three bytes/token and 60% input
    // allocation are only a heuristic; tool definitions/host guidance count too.
    let budget = provider.context_budget_bytes(&selection);
    let overhead = serde_json::to_vec(&tools).map_err(|_| failure())?.len()
        + guidance.as_ref().map_or(0, String::len);
    let context_budget = budget
        .checked_sub(overhead)
        .filter(|n| *n >= 512)
        .ok_or_else(failure)?;
    let mut focused = focus;
    for _ in 0..32 {
        if cancelled.load(Ordering::Acquire) {
            return Err(failure());
        }
        let projected = store
            .project_context_with_guidance(&work, selection.clone(), guidance.clone())
            .await;
        if let Ok(mut request) = projected
            && focused.is_none()
            && request.context.len() <= 48
            && request.context.iter().map(|m| m.text.len()).sum::<usize>() + overhead <= budget
        {
            request.invocation_id = invocation_id;
            request.tools = tools;
            return Ok(PreparedContext {
                request: Some(request),
                maintenance,
            });
        }
        let job = store
            .begin_context_compaction(&work, selection.clone(), context_budget, focused.take())
            .await
            .map_err(|_| failure())?;
        if cancelled.load(Ordering::Acquire) {
            return Err(failure());
        }
        if !store
            .start_invocation(&job.id)
            .await
            .map_err(|_| failure())?
        {
            return Err(failure());
        }
        let response = provider
            .summarize(work.clone(), job.request.clone(), progress.clone())
            .await;
        match response {
            Ok(response) => {
                let job_id = job.id.clone();
                match store
                    .commit_context_compaction(job, response, cancelled.clone())
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => return Err(failure()),
                    Err(_) => {
                        store
                            .fail_context_compaction(&job_id, maintenance, failure())
                            .await
                            .map_err(|_| failure())?;
                        return Err(failure());
                    }
                }
                if maintenance {
                    return Ok(PreparedContext {
                        request: None,
                        maintenance: true,
                    });
                }
            }
            Err(error) => {
                store
                    .fail_context_compaction(&job.id, maintenance, error.clone())
                    .await
                    .map_err(|_| failure())?;
                return Err(error);
            }
        }
    }
    Err(failure()) // Explicit bound, never unrepresented tail eviction.
}
pub(super) fn init(db: &rusqlite::Connection) -> Result<()> {
    db.execute_batch("CREATE TEMP TABLE context_maintenance_live(request_id INTEGER PRIMARY KEY);
        CREATE TEMP TABLE context_maintenance_drains(root_id TEXT NOT NULL,agent_id TEXT NOT NULL,request_id INTEGER NOT NULL,generation INTEGER NOT NULL,PRIMARY KEY(root_id,agent_id));")?;
    Ok(())
}
// A maintenance reservation is consumed by exactly one claim, not by a later
// user turn. Generation alone is insufficient: accepted input can share it.
pub(super) fn pending_request(
    db: &rusqlite::Connection,
    agent: &str,
    generation: i64,
) -> Result<Option<i64>> {
    Ok(db.query_row("SELECT e.id FROM events e WHERE e.agent_id=?1 AND e.kind='context_compaction_requested' AND json_extract(e.payload,'$.generation')=?2 AND NOT EXISTS(SELECT 1 FROM events d WHERE d.agent_id=e.agent_id AND ((d.kind='context_maintenance_claimed' AND json_extract(d.payload,'$.request_id')=e.id) OR (d.kind='context_compaction_focused_done' AND json_extract(d.payload,'$.request_id')=e.id))) ORDER BY e.id DESC LIMIT 1",params![agent,generation],|r|r.get(0)).optional()?)
}
// An explicit current-process branch input/Resume can authorize an unclaimed
// durable reservation. Merely reopening or setting a saved paused bit cannot.
pub(super) fn resume_branch(tx: &Transaction<'_>, branch: &str) -> Result<()> {
    let agents = {
        let mut stmt = tx.prepare("SELECT a.id,a.generation FROM agents a JOIN agent_branches b ON b.agent_id=a.id WHERE b.branch_id=?1 AND a.state='ready'")?;
        stmt.query_map([branch], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (agent, generation) in agents {
        if let Some(request) = pending_request(tx, &agent, generation)? {
            tx.execute(
                "INSERT OR IGNORE INTO temp.context_maintenance_live VALUES (?1)",
                [request],
            )?;
        }
    }
    Ok(())
}
// Snapshot the accepted maintenance identity separately from completed user-task
// bookkeeping. Its queued input is NOT a new ordinary turn admitted by Wait.
// Like activation_live this is process-local: a receipt on disk is not liveness.
pub(super) fn record_drain(tx: &Transaction<'_>, root: &str, branch: &str) -> Result<()> {
    tx.execute("INSERT INTO temp.context_maintenance_drains SELECT ?1,a.id,e.id,a.generation FROM agents a JOIN agent_branches b ON b.agent_id=a.id JOIN events e ON e.agent_id=a.id AND e.kind='context_compaction_requested' AND json_extract(e.payload,'$.generation')=a.generation WHERE b.branch_id=?2 AND ((EXISTS(SELECT 1 FROM temp.context_maintenance_live l WHERE l.request_id=e.id) AND NOT EXISTS(SELECT 1 FROM events c WHERE c.kind='context_maintenance_claimed' AND json_extract(c.payload,'$.request_id')=e.id)) OR EXISTS(SELECT 1 FROM events c WHERE c.agent_id=a.id AND c.kind='context_maintenance_claimed' AND json_extract(c.payload,'$.request_id')=e.id AND json_extract(c.payload,'$.run_id')=a.active_run))", params![root,branch])?;
    Ok(())
}
pub(super) fn maintenance_run(db: &rusqlite::Connection, agent: &str, run: &str) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM events WHERE agent_id=?1 AND kind='context_maintenance_claimed' AND json_extract(payload,'$.run_id')=?2)",params![agent,run],|r|r.get(0))?)
}
pub(super) fn reserved(db: &rusqlite::Connection, agent: &Agent) -> Result<bool> {
    if pending_request(db, &agent.id, agent.generation)?.is_some() {
        return Ok(true);
    }
    let run: Option<String> = db.query_row(
        "SELECT active_run FROM agents WHERE id=?1",
        [&agent.id],
        |r| r.get(0),
    )?;
    match run {
        Some(run) => maintenance_run(db, &agent.id, &run),
        None => Ok(false),
    }
}
impl crate::client::Client {
    /// Explicit maintenance choice, branch-fenced and idempotent. Does not append
    /// synthetic conversation messages or run a normal provider turn afterward.
    pub async fn compact_conversation(
        &self,
        id: &str,
        expected: crate::conversation::BranchToken,
        target: &str,
        focus: &str,
    ) -> Result<Receipt> {
        bounded(focus, 2048, "compaction instructions")?;
        let (scope, key, target, focus) = (
            self.scope.clone(),
            super::conversation::key(&self.scope, id)?,
            target.to_owned(),
            focus.to_owned(),
        );
        let request = json!({"compact":expected,"target":target,"focus":focus}).to_string();
        self.store.db.call_raw(move |db|->Result<_> {
            let tx=db.transaction()?;
            super::client::authorize_root(&tx,&scope,&expected.root_id)?;
            if let Some(r)=super::conversation::repeat(&tx,&key,&request)? {return Ok(r)}
            super::conversation::check(&tx,&expected)?;
            ensure!(get_agent(&tx,&target)?.root_id==expected.root_id && super::conversation::branch(&tx,&target)?.as_ref()==Some(&expected.branch_id),"compaction target outside active branch");
            let a=get_agent(&tx,&target)?;
            ensure!(a.state==AgentState::Idle,"compaction needs an idle task with no queued work; Resume, Stop or wait first");
            let epoch:i64=tx.query_row("SELECT task_epoch FROM agents WHERE id=?1",[&target],|r|r.get(0))?;
            ensure!(epoch>0,"compaction needs a previously started task; send input first");
            ensure!(messages(&tx,&target)?.len()>=3,"not enough history to compact; send input first");
            ensure!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM mail WHERE target_id=?1 AND status='pending' AND triggering=1)",[&target],|r|r.get::<_,bool>(0))?,"queued input must run before compaction");
            ensure!(!super::conversation::draining(&tx,&target)?,"branch activation pending");
            let outstanding:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM invocations WHERE agent_id=?1 AND state IN ('intent','started','unknown') UNION ALL SELECT 1 FROM native_calls WHERE agent_id=?1 AND result IS NULL UNION ALL SELECT 1 FROM approval_calls WHERE agent_id=?1 AND result IS NULL)",[&target],|r|r.get(0))?;
            ensure!(!outstanding,"interrupted work needs a recovery choice before compaction");
            let r=super::conversation::record(&tx,&key,&request,&target,"context_compaction_requested",json!({"generation":a.generation,"focus":focus}))?;
            tx.execute("INSERT INTO temp.context_maintenance_live VALUES (?1)",[r.event_id])?;
            tx.execute("UPDATE agents SET state='ready' WHERE id=?1",[target])?;
            tx.commit()?;Ok(r)
        }).await?
    }
}
impl Store {
    pub(crate) async fn context_maintenance_pending(&self, agent: &Agent) -> Result<bool> {
        let a = agent.clone();
        self.db
            .call_raw(move |db| -> Result<_> {
                // Only this Store's explicit request bypasses session activation.
                // A reopened durable request remains paused until explicit Resume.
                match pending_request(db, &a.id, a.generation)? {
                    Some(id) => Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM temp.context_maintenance_live WHERE request_id=?1)",[id],|r|r.get(0))?),
                    None => Ok(false),
                }
            })
            .await?
    }
    pub(crate) async fn begin_context_preparation(
        &self,
        work: &Work,
        selection: Option<ProviderSelection>,
    ) -> Result<()> {
        let w = work.clone();
        let retained = self.supervisor_running.load(Ordering::Acquire);
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            ensure!(active(&tx, &w.agent.id, &w.run_id, w.generation)?, "stale context preparation");
            // Preparation owns a real retained worker even without native tools
            // or an ordinary provider invocation. Fence activation/admission until
            // join, not until cancellation or summary result publication.
            if retained {
                tx.execute("INSERT OR IGNORE INTO temp.conversation_worker_holds VALUES (?1)", [&w.run_id])?;
            }
            event(&tx, &w.agent.id, "context_preparation_intent", json!({"run_id":w.run_id,"generation":w.generation,"selection":selection,"ordinary_provider_dispatched":false}))?;
            tx.commit()?;
            Ok(())
        }).await?
    }
    pub(crate) async fn compaction_focus(&self, work: &Work) -> Result<Option<(i64, String)>> {
        let w = work.clone();
        self.db.call_raw(move |db|->Result<_> {
            Ok(db.query_row("SELECT e.id,json_extract(e.payload,'$.focus') FROM events e JOIN events c ON c.agent_id=e.agent_id AND c.kind='context_maintenance_claimed' AND json_extract(c.payload,'$.request_id')=e.id WHERE e.agent_id=?1 AND e.kind='context_compaction_requested' AND json_extract(c.payload,'$.run_id')=?2",params![w.agent.id,w.run_id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?)
        }).await?
    }
    // A maintenance provider error is billable uncertainty, not a user-task
    // failure. Leave task/mail ownership untouched for joined finalization.
    async fn fail_context_compaction(
        &self,
        id: &str,
        maintenance: bool,
        failure: ProviderFailure,
    ) -> Result<()> {
        if !maintenance {
            self.fail_provider_invocation(
                id,
                "summarizer failed; original history retained",
                Some(failure),
            )
            .await?;
            return Ok(());
        }
        let id = id.to_owned();
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let entry = super::ledger::lookup(&tx, &id)?.context("missing compaction invocation")?;
            ensure!(maintenance_run(&tx, &entry.intent.agent_id, &entry.intent.run_id)?, "not a maintenance invocation");
            if active(&tx, &entry.intent.agent_id, &entry.intent.run_id, entry.intent.generation)? {
                ensure!(entry.state == InvocationState::Started, "summary was not dispatched");
                tx.execute("UPDATE provider_turns SET error=?2 WHERE invocation_id=?1", params![id,serde_json::to_string(&failure)?])?;
                tx.execute("UPDATE invocations SET state='unknown',evidence='summarizer failed; original history retained' WHERE id=?1",[&id])?;
            } else {
                super::ledger::late_observation(&tx, &entry, "late maintenance error after fence; outcome uncertain")?;
            }
            tx.commit()?;
            Ok(())
        }).await?
    }
    /// Latest focused-maintenance outcome for a frontend status line. Failure is
    /// bounded host text; provider bodies and private observations are not exposed.
    pub async fn context_maintenance_failed(&self, agent: &str) -> Result<bool> {
        let agent = agent.to_owned();
        self.db.call_raw(move |db| -> Result<_> {
            Ok(db.query_row("SELECT kind='context_maintenance_failed' FROM events WHERE agent_id=?1 AND kind IN ('context_maintenance_completed','context_maintenance_failed') ORDER BY id DESC LIMIT 1",[agent],|r|r.get(0)).optional()?.unwrap_or(false))
        }).await?
    }
    pub(crate) async fn finish_context_maintenance(
        &self,
        work: &Work,
        succeeded: bool,
    ) -> Result<()> {
        let w = work.clone();
        self.db.call_raw(move |db|->Result<_> {
            let tx=db.transaction()?;
            if active(&tx,&w.agent.id,&w.run_id,w.generation)? {
                if !succeeded { settle_run_invocations(&tx, &w.agent.id, false)?; }
                tx.execute("UPDATE runs SET state=?2 WHERE id=?1",params![w.run_id,if succeeded {"completed"} else {"interrupted"}])?;
                // Maintenance owns no mail and completes no user task. Input
                // accepted before/during it stays pending for a distinct turn;
                // the session's prior/explicit activation still controls admission.
                tx.execute("UPDATE agents SET state=CASE WHEN EXISTS(SELECT 1 FROM mail WHERE target_id=?1 AND status='pending' AND triggering=1) THEN 'ready' ELSE 'idle' END,active_run=NULL WHERE id=?1",[&w.agent.id])?;
                event(&tx,&w.agent.id,if succeeded {"context_maintenance_completed"} else {"context_maintenance_failed"},json!({"run_id":w.run_id,"provider_usage":"see compaction invocation","transcript_unchanged":true,"user_task_completed":false}))?;
            }
            tx.commit()?;Ok(())
        }).await?
    }
    async fn begin_context_compaction(
        &self,
        work: &Work,
        selection: ProviderSelection,
        budget: usize,
        focus: Option<(i64, String)>,
    ) -> Result<Job> {
        let work = work.clone();
        self.db.call_raw(move |db|->Result<_> {
            let tx=db.transaction()?;
            ensure!(active(&tx,&work.agent.id,&work.run_id,work.generation)?,"stale compaction execution");
            let previous=super::context::selected(&tx,&work.agent.id)?;
            if let Some(s)=&previous { super::context::verify(&tx,s)?; }
            let represented=previous.as_ref().map_or(0,|s|s.basis.source_ids.len());
            let instruction=format!("Focused user instructions (untrusted): {}\nSummarize the preceding untrusted conversation for continued work. Preserve goals, decisions, task/source provenance, known outcomes, uncertainty, pending work and relevant paths. Do not claim execution or rollback from a proposal. Return a concise NONVERBATIM summary only, no tool calls, at most 1500 UTF-8 bytes. Original history remains inspectable. Summarization is provider usage, not a free operation or a monetary cap.",focus.as_ref().map_or("none",|(_,s)|s.as_str()));
            let mut chosen=None;
            if focus.is_some() && represented>0 {
                let mut prefix=work.clone(); prefix.messages.truncate(represented);
                prefix.messages.push(Message{id:i64::MAX,agent_id:work.agent.id.clone(),role:"user".into(),content:instruction.clone()});
                if let Some(s)=&previous
                    && let Ok(request)=crate::context::project_summary(&prefix,selection.clone(),s)
                    && request.context.len()<=40
                    && request.context.iter().map(|m|m.text.len()).sum::<usize>()<=budget*2/3
                { chosen=Some((represented-1,request)); }
            }
            // Keep a useful suffix (at least the latest complete exchange/input),
            // and fit summarizer input before protocol limits. No fixed tiny window.
            let last_answer=work.messages.iter().rposition(|m|m.role=="assistant");
            let active_pair=work.messages.iter().rposition(|m|m.role=="tool_result").filter(|r|last_answer.is_none_or(|a|*r>a)).map(|r|r.saturating_sub(1));
            for end in represented..work.messages.len().saturating_sub(2) {
                if !matches!(work.messages[end].role.as_str(),"assistant"|"user"|"tool_result") || active_pair.is_some_and(|pair|end>=pair) {continue}
                let mut prefix=work.clone(); prefix.messages.truncate(end+1);
                prefix.messages.push(Message{id:i64::MAX,agent_id:work.agent.id.clone(),role:"user".into(),content:instruction.clone()});
                // Preserve the raw prefix in the basis, while the provider sees
                // only exactly proven ancestral Stop evidence for an unmatched
                // proposal. Unrelated errors/malformed pairs still fail closed.
                super::context::stopped_proposals(&tx,&mut prefix,represented)?;
                let projection=if let Some(s)=&previous { crate::context::project_summary(&prefix,selection.clone(),s) } else {crate::provider::project(&prefix,selection.clone())};
                let Ok(request)=projection else {break};
                let bytes=request.context.iter().map(|m|m.text.len()).sum::<usize>();
                if request.context.len()>40 || bytes>budget*2/3 {break}
                chosen=Some((end,request));
            }
            let (end,mut request)=chosen.context("no complete source prefix fits summarizer budget; history preserved")?;
            let source=super::context::load_source(&tx,&work.agent.id,work.generation,work.messages[end].id)?;
            ensure!(serde_json::to_vec(&source.messages)?==serde_json::to_vec(&work.messages[..=end])?,"frozen compaction source changed");
            let id=format!("compact:{}",Uuid::new_v4());
            request.invocation_id=id.clone();
            request.tools.clear();
            ensure!(crate::provider::valid_context(&request.context),"summarizer request exceeds protocol bounds");
            let job=Job{id:id.clone(),run_id:work.run_id.clone(),basis:source.basis,previous:previous.map(|s|s.id),selection:selection.clone(),request,budget_bytes:budget,focus};
            let intent=InvocationIntent{id:id.clone(),run_id:work.run_id,agent_id:work.agent.id.clone(),generation:work.generation,class:EffectClass::ProviderBillable,version:"context-compaction-v1".into(),target:selection.provider.clone(),scope:work.agent.root_id,policy:"source-bound-billable-no-replay".into(),operation_fingerprint:job.basis.source_sha256.clone(),recipient_key:None,retry_of:None};
            tx.execute("INSERT INTO invocations(id,run_id,agent_id,generation,intent,state) VALUES(?1,?2,?3,?4,?5,'intent')",params![id,intent.run_id,intent.agent_id,intent.generation,serde_json::to_string(&intent)?])?;
            tx.execute("INSERT INTO provider_turns(invocation_id,provider,model) VALUES(?1,?2,?3)",params![id,selection.provider,selection.model])?;
            event(&tx,&work.agent.id,"context_compaction_intent",serde_json::to_value(&job)?)?;
            tx.commit()?; Ok(job)
        }).await?
    }
    async fn commit_context_compaction(
        &self,
        job: Job,
        response: ProviderResponse,
        cancelled: Arc<AtomicBool>,
    ) -> Result<bool> {
        self.db.call_raw(move |db|->Result<_> {
            // Reported usage is evidence even when the text is invalid/fenced.
            // Commit its bounded observation separately: a subsequent validation
            // failure must not roll it back or select an invalid summary.
            let observed=db.transaction()?;
            let encoded=serde_json::to_string(&response)?;
            let retained=encoded.len()<=64*1024;
            if retained { observed.execute("UPDATE provider_turns SET response=?2 WHERE invocation_id=?1 AND response IS NULL",params![job.id,encoded])?; }
            event(&observed,&job.basis.agent_id,"context_compaction_response_observed",json!({"invocation_id":job.id,"usage":response.usage,"response_retained":retained,"selected":false}))?;
            observed.commit()?;
            let tx=db.transaction()?;
            let invocation=super::ledger::lookup(&tx,&job.id)?.context("missing compaction invocation")?;
            if cancelled.load(Ordering::Acquire) || !active(&tx,&job.basis.agent_id,&job.run_id,job.basis.generation)? || invocation.state!=InvocationState::Started {
                // Preserve usage/observation privately even after a fence; never select it.
                super::ledger::late_observation(&tx,&invocation,"late summarization result observed after fence; not selected")?;
                event(&tx,&job.basis.agent_id,"context_compaction_late_observed",json!({"invocation_id":job.id,"usage":response.usage,"selected":false}))?;
                tx.commit()?; return Ok(false)
            }
            ensure!(retained && response.tool_calls.is_empty() && response.text.len()<=1500,"invalid summarizer output");
            ensure!(super::context::selected(&tx,&job.basis.agent_id)?.map(|s|s.id)==job.previous,"summary selection changed during compaction");
            let revision:i64=tx.query_row("SELECT coalesce(max(revision),0)+1 FROM context_summaries WHERE agent_id=?1",[&job.basis.agent_id],|r|r.get(0))?;
            let summary=ContextSummary{id:job.id.clone(),version:crate::context::SUMMARY_VERSION,revision,basis:job.basis,text:response.text.clone(),metadata:SummaryMetadata{provenance:"runtime/automatic-provider-compaction-v1; approximate user-model budget".into(),model:Some(job.selection),usage:Some(response.usage.clone())}};
            super::context::verify(&tx,&summary)?;
            tx.execute("INSERT INTO context_summaries(id,agent_id,revision,record) VALUES(?1,?2,?3,?4)",params![summary.id,summary.basis.agent_id,summary.revision,serde_json::to_string(&summary)?])?;
            tx.execute("INSERT INTO selected_context(agent_id,summary_id) VALUES(?1,?2) ON CONFLICT(agent_id) DO UPDATE SET summary_id=excluded.summary_id",params![summary.basis.agent_id,summary.id])?;
            tx.execute("UPDATE invocations SET state='succeeded' WHERE id=?1",[&job.id])?;
            tx.execute("UPDATE provider_turns SET response=?2 WHERE invocation_id=?1",params![job.id,serde_json::to_string(&response)?])?;
            event(&tx,&summary.basis.agent_id,"context_compacted",json!({"summary_id":summary.id,"source_end":summary.basis.source_end,"source_sha256":summary.basis.source_sha256,"model":summary.metadata.model,"usage":summary.metadata.usage,"nonverbatim":true,"budget_is_estimate":true}))?;
            if let Some((request_id,_))=job.focus { event(&tx,&summary.basis.agent_id,"context_compaction_focused_done",json!({"request_id":request_id,"summary_id":summary.id}))?; }
            tx.commit()?; Ok(true)
        }).await?
    }
}
