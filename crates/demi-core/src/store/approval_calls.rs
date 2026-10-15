//! Inert, trusted-local parked write proposal. No dispatch or approval-start path exists.
use super::*;
use crate::{
    model::{EffectClass, InvocationIntent, InvocationState},
    provider::ProviderResponse,
};

/// Owner-only correlation. `approval.request` contains private review bytes: never
/// expose it through transcript, events, search or an untrusted client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkedApproval {
    pub approval: PendingApproval,
    pub provider_invocation_id: String,
    pub call_id: String,
    pub result: Option<String>,
    pub recovery_evidence: Option<String>,
}

pub(super) fn bound(tx: &Transaction<'_>, id: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM approval_calls WHERE approval_id=?1)",
        [id],
        |r| r.get(0),
    )?)
}

fn lookup(db: &rusqlite::Connection, id: &str) -> Result<ParkedApproval> {
    let (provider_invocation_id, call_id, result, recovery_evidence): (String,String,Option<String>,Option<String>) = db.query_row(
        "SELECT provider_invocation_id,call_id,result,recovery_evidence FROM approval_calls WHERE approval_id=?1",
        [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    ).optional()?.context("unknown parked approval")?;
    Ok(ParkedApproval {
        approval: approval::lookup(db, id)?,
        provider_invocation_id,
        call_id,
        result,
        recovery_evidence,
    })
}

fn original(tx: &Transaction<'_>, row: &ParkedApproval) -> Result<()> {
    let (agent, run, generation, state, response): (String,String,i64,String,Option<String>) = tx.query_row(
        "SELECT i.agent_id,i.run_id,i.generation,i.state,p.response FROM provider_turns p JOIN invocations i ON i.id=p.invocation_id WHERE i.id=?1",
        [&row.provider_invocation_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)),
    ).optional()?.context("missing provider proposal")?;
    let response: ProviderResponse = serde_json::from_str(
        response
            .as_deref()
            .context("missing original provider response")?,
    )?;
    ensure!(
        agent == row.approval.agent_id
            && run == row.approval.run_id
            && state == "succeeded"
            && response.tool_calls.len() == 1
            && response.tool_calls[0].id == row.call_id
            && response.tool_calls[0].name == row.approval.request.operation,
        "parked proposal identity changed"
    );
    let (effect_run, effect_agent, effect_generation): (String, String, i64) = tx.query_row(
        "SELECT run_id,agent_id,generation FROM invocations WHERE id=?1",
        [&row.approval.request.invocation_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(
        effect_run == run && effect_agent == agent && effect_generation == generation,
        "parked effect identity changed"
    );
    Ok(())
}

fn pair(
    tx: &Transaction<'_>,
    row: &ParkedApproval,
    code: &str,
    evidence: Option<&str>,
) -> Result<()> {
    let text = json!({"error":code}).to_string();
    ensure!(tx.execute(
        "UPDATE approval_calls SET result=?2,recovery_evidence=?3 WHERE approval_id=?1 AND result IS NULL AND recovery_evidence IS NULL",
        params![row.approval.request.invocation_id,text,evidence],
    )? == 1, "approval already paired");
    message(
        tx,
        &row.approval.agent_id,
        "tool_result",
        &json!({"call_id":row.call_id,"text":text}).to_string(),
    )?;
    delegation::flush_deferred(tx, &row.approval.agent_id)?;
    event(
        tx,
        &row.approval.agent_id,
        "approval_call_closed",
        json!({"id":row.approval.request.invocation_id,"call_id":row.call_id,"reason":code}),
    )?;
    Ok(())
}

impl Store {
    /// Commit a single bounded Write proposal and its *unstarted* unsafe intent,
    /// exactly after the started provider invocation. Does not execute or consent.
    pub async fn park_approval_proposal(
        &self,
        authority: &RunAuthority,
        provider_invocation_id: &str,
        response: ProviderResponse,
        request: ApprovalRequest,
    ) -> Result<ParkedApproval> {
        approval::validate(&request)?;
        bounded(provider_invocation_id, 128, "provider invocation id")?;
        ensure!(
            Arc::ptr_eq(&self.identity, &authority.identity),
            "wrong_store_authority"
        );
        ensure!(
            request.kind == EffectKind::Write
                && response.tool_calls.len() == 1
                && response.tool_calls[0].name == request.operation
                && !delegation::is_control(&request.operation)
                && !crate::native::is_read(&request.operation)
                && crate::native::valid_proposal(&response)
                && response.text.len() <= 65536
                && serde_json::to_vec(&response)?.len() <= 65536,
            "invalid parked write proposal"
        );
        let call = &response.tool_calls[0];
        ensure!(
            call.arguments_json.len() <= 2048
                && serde_json::from_str::<Value>(&call.arguments_json).is_ok_and(|v| v.is_object()),
            "invalid parked arguments"
        );
        let (run, agent, generation, provider_id) = (
            authority.run_id.clone(),
            authority.agent_id.clone(),
            authority.generation,
            provider_invocation_id.to_owned(),
        );
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let bytes = serde_json::to_vec(&request)?;
            let response_bytes = serde_json::to_string(&response)?;
            if bound(&tx, &request.invocation_id)? {
                let prior = lookup(&tx, &request.invocation_id)?;
                let original_response: Option<String> = tx.query_row("SELECT response FROM provider_turns WHERE invocation_id=?1", [&provider_id], |r| r.get(0)).optional()?.flatten();
                ensure!(prior.approval.request == request && prior.approval.agent_id == agent
                    && prior.approval.run_id == run && prior.provider_invocation_id == provider_id
                    && prior.call_id == response.tool_calls[0].id && original_response.as_deref() == Some(response_bytes.as_str()),
                    "parked proposal changed");
                return Ok(prior);
            }
            ensure!(active(&tx,&agent,&run,generation)?, "stale approval run");
            let provider = ledger::lookup(&tx, &provider_id)?.context("unknown provider invocation")?;
            ensure!(provider.state == InvocationState::Started && provider.intent.class == EffectClass::ProviderBillable
                && provider.intent.run_id == run && provider.intent.agent_id == agent && provider.intent.generation == generation
                && provider.provider_turn.as_ref().is_some_and(|t| t.response.is_none() && t.error.is_none()),
                "provider invocation is not an active started turn");
            ensure!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM invocations WHERE run_id=?1 AND id<>?2 AND state IN ('intent','started'))",
                params![run,provider_id], |r| r.get::<_,bool>(0))?, "another effect is outstanding");
            ensure!(ledger::lookup(&tx,&request.invocation_id)?.is_none(), "approval id already used");
            ensure!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM control_calls WHERE agent_id=?1 AND call_id=?2 UNION SELECT 1 FROM native_calls WHERE agent_id=?1 AND call_id=?2 UNION SELECT 1 FROM approval_calls WHERE agent_id=?1 AND call_id=?2)",
                params![agent,response.tool_calls[0].id], |r| r.get::<_,bool>(0))?, "call id reused");
            let actor = get_agent(&tx, &agent)?;
            let (epoch,limit): (i64,i64) = tx.query_row("SELECT a.task_epoch,p.max_tool_rounds FROM agents a JOIN root_policy p ON p.root_id=a.root_id WHERE a.id=?1", [&agent], |r| Ok((r.get(0)?,r.get(1)?)))?;
            let rounds: i64 = tx.query_row("SELECT count(*) FROM provider_turns p JOIN invocations i ON i.id=p.invocation_id JOIN runs r ON r.id=i.run_id WHERE r.agent_id=?1 AND r.task_epoch=?2 AND json_array_length(json_extract(p.response,'$.tool_calls'))>0",params![agent,epoch],|r|r.get(0))?;
            ensure!(rounds < limit, "tool round limit");
            let (scope,grant_epoch) = approval::grant(&tx,&agent,request.kind)?;
            ensure!(scope.as_deref() == Some(request.scope.as_str()), "write grant absent or changed");
            let intent=InvocationIntent { id:request.invocation_id.clone(),run_id:run.clone(),agent_id:agent.clone(),generation,
                class:EffectClass::Unsafe,version:request.version.clone(),target:request.target.clone(),scope:request.scope.clone(),
                policy:"approval-v1".into(),operation_fingerprint:request.invocation_id.clone(),recipient_key:None,retry_of:None };
            ensure!(tx.execute("UPDATE provider_turns SET response=?2 WHERE invocation_id=?1 AND response IS NULL",params![provider_id,response_bytes])? == 1,"provider response already recorded");
            ensure!(tx.execute("UPDATE invocations SET state='succeeded' WHERE id=?1 AND state='started'",[&provider_id])? == 1,"provider completion lost");
            tx.execute("INSERT INTO invocations(id,run_id,agent_id,generation,intent,state) VALUES (?1,?2,?3,?4,?5,'intent')",params![request.invocation_id,run,agent,generation,serde_json::to_string(&intent)?])?;
            tx.execute("INSERT INTO approvals(id,request,kind,scope,grant_epoch) VALUES (?1,?2,'write',?3,?4)",params![request.invocation_id,bytes,request.scope,grant_epoch])?;
            tx.execute("INSERT INTO approval_calls(approval_id,provider_invocation_id,agent_id,call_id) VALUES (?1,?2,?3,?4)",params![request.invocation_id,provider_id,agent,response.tool_calls[0].id])?;
            message(&tx,&actor.id,"assistant_calls",&serde_json::to_string(&response)?)?;
            ensure!(tx.execute("UPDATE agents SET state='waiting_approval' WHERE id=?1 AND state='running' AND active_run=?2",params![agent,run])? == 1,"run changed");
            ensure!(tx.execute("UPDATE runs SET state='waiting_approval' WHERE id=?1 AND state='running'",[&run])? == 1,"run changed");
            event(&tx,&agent,"approval_parked",json!({"id":request.invocation_id,"call_id":response.tool_calls[0].id}))?;
            let parked = lookup(&tx,&request.invocation_id)?;
            tx.commit()?;
            Ok(parked)
        }).await?
    }

    /// Owner inspection only; contains sensitive request bytes, not provider context.
    pub async fn parked_approval(&self, id: &str) -> Result<ParkedApproval> {
        bounded(id, 128, "approval id")?;
        let id = id.to_owned();
        self.db.call_raw(move |db| lookup(db, &id)).await?
    }

    /// Permanently deny an unstarted parked proposal; deliver the exact fixed pair
    /// before queued user/child mail. No approval or OS effect can follow.
    pub async fn deny_parked_approval(&self, id: &str) -> Result<ParkedApproval> {
        bounded(id, 128, "approval id")?;
        let id = id.to_owned();
        self.db.call_raw(move |db| -> Result<_> {
            let tx=db.transaction()?;
            let row=lookup(&tx,&id)?;
            original(&tx,&row)?;
            if row.result.is_some() {
                ensure!(row.result.as_deref()==Some(r#"{"error":"denied"}"#) && row.recovery_evidence.is_none(),"approval already closed differently");
                return Ok(row);
            }
            let (run_generation,run_epoch,run_attempt,run_state): (i64,i64,i64,String) = tx.query_row("SELECT generation,task_epoch,task_attempt,state FROM runs WHERE id=?1",[&row.approval.run_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
            let (current_generation,current_epoch,current_attempt,active_run,agent_state): (i64,i64,i64,Option<String>,String) = tx.query_row("SELECT generation,task_epoch,task_attempt,active_run,state FROM agents WHERE id=?1",[&row.approval.agent_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
            ensure!(row.approval.decision.is_none() && row.approval.invocation_state==InvocationState::Intent
                && run_state=="waiting_approval" && agent_state=="waiting_approval"
                && active_run.as_deref()==Some(row.approval.run_id.as_str())
                && run_generation==current_generation && run_epoch==current_epoch && run_attempt==current_attempt,
                "parked approval is no longer pending");
            tx.execute("UPDATE approvals SET decision='denied' WHERE id=?1",[&id])?;
            tx.execute("UPDATE invocations SET state='not_started' WHERE id=?1",[&id])?;
            pair(&tx,&row,"denied",None)?;
            tx.execute("UPDATE runs SET state='completed' WHERE id=?1",[&row.approval.run_id])?;
            tx.execute("UPDATE mail SET status='consumed' WHERE target_id=?1 AND status='claimed' AND run_id=?2",params![row.approval.agent_id,row.approval.run_id])?;
            tx.execute("UPDATE agents SET state='ready',active_run=NULL WHERE id=?1 AND active_run=?2",params![row.approval.agent_id,row.approval.run_id])?;
            tx.commit()?;
            lookup(db,&id)
        }).await?
    }

    /// Owner-only transcript closure after a durable fence. Evidence is a separate
    /// bounded inspection field; it never asserts an effect outcome or wakes a run.
    pub async fn close_interrupted_approval(
        &self,
        id: &str,
        evidence: &str,
    ) -> Result<ParkedApproval> {
        bounded(id, 128, "approval id")?;
        bounded(evidence, 2048, "owner closure evidence")?;
        let (id, evidence) = (id.to_owned(), evidence.to_owned());
        self.db.call_raw(move |db| -> Result<_> {
            let tx=db.transaction()?;
            let row=lookup(&tx,&id)?;
            original(&tx,&row)?;
            if row.result.is_some() {
                ensure!(row.result.as_deref()==Some(r#"{"error":"interrupted"}"#)
                    && row.recovery_evidence.as_deref()==Some(evidence.as_str()),"approval already paired differently");
                return Ok(row);
            }
            ensure!(row.recovery_evidence.is_none(),"closure evidence without pair");
            let (generation,run_state,epoch,attempt): (i64,String,i64,i64) = tx.query_row("SELECT generation,state,task_epoch,task_attempt FROM runs WHERE id=?1",[&row.approval.run_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
            let (agent_generation,agent_epoch,agent_attempt,active_run,agent_state): (i64,i64,i64,Option<String>,String) = tx.query_row("SELECT generation,task_epoch,task_attempt,active_run,state FROM agents WHERE id=?1",[&row.approval.agent_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
            ensure!(matches!(run_state.as_str(),"interrupted"|"cancelled") && active_run.is_none()
                && matches!(agent_state.as_str(),"needs_attention"|"cancelled")
                && generation < agent_generation && epoch==agent_epoch && attempt==agent_attempt
                && matches!(row.approval.invocation_state,InvocationState::NotStarted|InvocationState::Cancelled),
                "approval run is not durably fenced for this task");
            pair(&tx,&row,"interrupted",Some(&evidence))?;
            tx.commit()?;
            lookup(db,&id)
        }).await?
    }
}
