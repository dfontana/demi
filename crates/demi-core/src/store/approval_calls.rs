//! Trusted-local parked Write/Process lifecycle. No method here performs an OS effect.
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

/// A single winning, non-Clone parked dispatch. Distinct from `ApprovedDispatch`:
/// the schema-8 library writer cannot consume this receipt before a separately
/// validated trusted-host integration maps model arguments to typed preflight.
/// Holding it does not authorize a second start or imply the OS effect succeeded.
pub struct ParkedDispatch {
    identity: Arc<()>,
    request: ApprovalRequest,
    agent_id: String,
    run_id: String,
    generation: i64,
    grant_epoch: i64,
}
impl ParkedDispatch {
    pub fn request(&self) -> &ApprovalRequest {
        &self.request
    }

    // Duplicate fields only inside the DB closure; no caller can duplicate the receipt.
    fn snapshot(&self) -> Self {
        Self {
            identity: Arc::clone(&self.identity),
            request: self.request.clone(),
            agent_id: self.agent_id.clone(),
            run_id: self.run_id.clone(),
            generation: self.generation,
            grant_epoch: self.grant_epoch,
        }
    }
}

/// Opaque, Store-bound permission to *observe* one bounded provider proposal.
/// This is not approval or dispatch authority. It captures the selected kind's grant
/// epoch before observation; neither IDs nor a later same-scope regrant replace it.
/// Only the original proposal, host-minted ID and actual granted scope are exposed.
pub struct ApprovalProposal {
    kind: EffectKind,
    authority: RunAuthority,
    provider_id: String,
    response: ProviderResponse,
    approval_id: String,
    scope: String,
    grant_epoch: i64,
}
/// Compatibility name; legacy Store entrypoints explicitly require Write.
pub type WriteProposal = ApprovalProposal;
impl ApprovalProposal {
    pub fn kind(&self) -> EffectKind {
        self.kind
    }
    pub fn scope(&self) -> &str {
        &self.scope
    }
    pub fn approval_id(&self) -> &str {
        &self.approval_id
    }
    pub fn response(&self) -> &ProviderResponse {
        &self.response
    }

    pub(crate) fn validate_operation(operation: &str) -> Result<()> {
        bounded(operation, 128, "write operation")?;
        ensure!(
            !operation.chars().any(char::is_control)
                && !delegation::is_control(operation)
                && !crate::native::is_read(operation)
                && operation != crate::process::OPERATION,
            "invalid write operation"
        );
        Ok(())
    }
}

fn validate_proposal(response: &ProviderResponse, kind: EffectKind) -> Result<()> {
    ensure!(
        crate::native::valid_proposal(response),
        "invalid write proposal"
    );
    let call = &response.tool_calls[0];
    match kind {
        EffectKind::Write => ApprovalProposal::validate_operation(&call.name)?,
        EffectKind::Process => ensure!(
            crate::process::valid_proposal(response),
            "invalid process proposal"
        ),
    }
    ensure!(
        call.arguments_json.len() <= 2048
            && serde_json::from_str::<Value>(&call.arguments_json).is_ok_and(|v| v.is_object()),
        "invalid parked arguments"
    );
    Ok(())
}

// Shared by pre-observation admission, live rechecks and transactional parking.
// Check genuine provider/run/task identity, all call families and finite budget.
fn proposal_live(
    tx: &Transaction<'_>,
    agent: &str,
    run: &str,
    generation: i64,
    provider_id: &str,
    response: &ProviderResponse,
) -> Result<bool> {
    if !active(tx, agent, run, generation)? {
        return Ok(false);
    }
    let task: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs r JOIN agents a ON a.id=r.agent_id WHERE r.id=?1 AND r.agent_id=?2 AND r.task_epoch=a.task_epoch AND r.task_attempt=a.task_attempt)",
        params![run,agent], |r| r.get(0))?;
    let provider = ledger::lookup(tx, provider_id)?.context("unknown provider invocation")?;
    if !task
        || provider.state != InvocationState::Started
        || provider.intent.class != EffectClass::ProviderBillable
        || provider.intent.run_id != run
        || provider.intent.agent_id != agent
        || provider.intent.generation != generation
        || !provider
            .provider_turn
            .as_ref()
            .is_some_and(|t| t.response.is_none() && t.error.is_none())
    {
        return Ok(false);
    }
    let outstanding: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM invocations WHERE run_id=?1 AND id<>?2 AND state IN ('intent','started'))",
        params![run,provider_id], |r| r.get(0))?;
    let reused: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM control_calls WHERE agent_id=?1 AND call_id=?2 UNION SELECT 1 FROM native_calls WHERE agent_id=?1 AND call_id=?2 UNION SELECT 1 FROM approval_calls WHERE agent_id=?1 AND call_id=?2)",
        params![agent,response.tool_calls[0].id], |r| r.get(0))?;
    let (epoch,limit): (i64,i64) = tx.query_row("SELECT a.task_epoch,p.max_tool_rounds FROM agents a JOIN root_policy p ON p.root_id=a.root_id WHERE a.id=?1", [agent], |r| Ok((r.get(0)?,r.get(1)?)))?;
    let rounds: i64 = tx.query_row("SELECT count(*) FROM provider_turns p JOIN invocations i ON i.id=p.invocation_id JOIN runs r ON r.id=i.run_id WHERE r.agent_id=?1 AND r.task_epoch=?2 AND json_array_length(json_extract(p.response,'$.tool_calls'))>0",params![agent,epoch],|r|r.get(0))?;
    Ok(!outstanding && !reused && rounds < limit)
}

pub(super) fn bound(tx: &Transaction<'_>, id: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM approval_calls WHERE approval_id=?1)",
        [id],
        |r| r.get(0),
    )?)
}

pub(super) fn pending_for_run(tx: &Transaction<'_>, run: &str) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM approval_calls ac JOIN invocations i ON i.id=ac.approval_id WHERE i.run_id=?1 AND ac.result IS NULL)",
        [run], |r| r.get(0),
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
    let (agent, run, generation, state, response, call_agent): (String,String,i64,String,Option<String>,String) = tx.query_row(
        "SELECT i.agent_id,i.run_id,i.generation,i.state,p.response,c.agent_id FROM approval_calls c JOIN provider_turns p ON p.invocation_id=c.provider_invocation_id JOIN invocations i ON i.id=p.invocation_id WHERE c.approval_id=?1",
        [&row.approval.request.invocation_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
    ).optional()?.context("missing provider proposal")?;
    let response: ProviderResponse = serde_json::from_str(
        response
            .as_deref()
            .context("missing original provider response")?,
    )?;
    ensure!(
        agent == row.approval.agent_id
            && call_agent == agent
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

// Check task identity across the parked wait AND the resumed run. A run ID
// alone must not make an earlier task/attempt current after a state transition.
fn task_current(tx: &Transaction<'_>, row: &ParkedApproval) -> Result<bool> {
    let (run_agent, run_generation, epoch, attempt): (String, i64, i64, i64) = tx.query_row(
        "SELECT agent_id,generation,task_epoch,task_attempt FROM runs WHERE id=?1",
        [&row.approval.run_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let (generation, current_epoch, current_attempt): (i64, i64, i64) = tx.query_row(
        "SELECT generation,task_epoch,task_attempt FROM agents WHERE id=?1",
        [&row.approval.agent_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(run_agent == row.approval.agent_id
        && run_generation == generation
        && epoch == current_epoch
        && attempt == current_attempt)
}

// A parked wait does not own a worker, even across reopen/recovery.
fn waiting(tx: &Transaction<'_>, row: &ParkedApproval) -> Result<bool> {
    let (run_state, agent_state, active_run): (String, String, Option<String>) = tx.query_row(
        "SELECT r.state,a.state,a.active_run FROM runs r JOIN agents a ON a.id=r.agent_id WHERE r.id=?1",
        [&row.approval.run_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(run_state == "waiting_approval"
        && agent_state == "waiting_approval"
        && active_run.as_deref() == Some(row.approval.run_id.as_str())
        && task_current(tx, row)?)
}

fn matching_grant(tx: &Transaction<'_>, row: &ParkedApproval) -> Result<bool> {
    let (scope, epoch) = approval::grant(tx, &row.approval.agent_id, row.approval.request.kind)?;
    Ok(
        scope.as_deref() == Some(row.approval.request.scope.as_str())
            && epoch == row.approval.grant_epoch,
    )
}

fn receipt(tx: &Transaction<'_>, dispatch: &ParkedDispatch) -> Result<ParkedApproval> {
    let row = lookup(tx, &dispatch.request.invocation_id)?;
    original(tx, &row)?;
    ensure!(
        row.approval.request == dispatch.request
            && row.approval.agent_id == dispatch.agent_id
            && row.approval.run_id == dispatch.run_id
            && row.approval.grant_epoch == dispatch.grant_epoch,
        "invalid parked dispatch"
    );
    let generation: i64 = tx.query_row(
        "SELECT generation FROM invocations WHERE id=?1",
        [&dispatch.request.invocation_id],
        |r| r.get(0),
    )?;
    ensure!(
        generation == dispatch.generation,
        "invalid parked generation"
    );
    Ok(row)
}

fn pair(
    tx: &Transaction<'_>,
    row: &ParkedApproval,
    code: &str,
    evidence: Option<&str>,
) -> Result<()> {
    let text = if code == "succeeded" {
        json!({"ok":true})
    } else {
        json!({"error":code})
    }
    .to_string();
    pair_text(tx, row, code, &text, evidence)
}

fn pair_text(
    tx: &Transaction<'_>,
    row: &ParkedApproval,
    code: &str,
    text: &str,
    evidence: Option<&str>,
) -> Result<()> {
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
    /// Owner-only approval of the exact parked request. No worker or OS effect
    /// starts here. An approved wait remains parked across restart/recovery.
    pub async fn approve_parked_approval(
        &self,
        request: &ApprovalRequest,
    ) -> Result<ParkedApproval> {
        approval::validate(request)?;
        let request = request.clone();
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let row = lookup(&tx, &request.invocation_id)?;
            original(&tx, &row)?;
            ensure!(row.approval.request == request, "approval request changed");
            ensure!(row.result.is_none() && waiting(&tx, &row)? && matching_grant(&tx, &row)?,
                "parked approval is no longer live or grant changed");
            if let Some(decision) = row.approval.decision {
                ensure!(decision == ApprovalDecision::Approved, "conflicting approval decision");
                return Ok(row);
            }
            ensure!(row.approval.invocation_state == InvocationState::Intent, "approval no longer pending");
            ensure!(tx.execute("UPDATE approvals SET decision='approved' WHERE id=?1 AND decision='pending'",
                [&request.invocation_id])? == 1, "approval decision lost");
            event(&tx, &row.approval.agent_id, "approval_decided",
                json!({"id":request.invocation_id,"decision":"approved"}))?;
            tx.commit()?;
            lookup(db, &request.invocation_id)
        }).await?
    }

    /// Only the winning receipt permits a trusted host to start external work.
    /// A saturated root/child turn slot returns None without changing the parked wait.
    /// No automatic dispatch occurs after reopening, approving, or recovering.
    pub async fn start_parked_effect(
        &self,
        request: &ApprovalRequest,
    ) -> Result<Option<ParkedDispatch>> {
        self.start_parked_effect_inner(request, false).await
    }

    // Runtime-owned external work retains shared SQL admission until actual join.
    // The durable start and ephemeral hold must win in the same transaction.
    pub(crate) async fn start_retained_parked_effect(
        &self,
        request: &ApprovalRequest,
    ) -> Result<Option<ParkedDispatch>> {
        self.start_parked_effect_inner(request, true).await
    }

    async fn start_parked_effect_inner(
        &self,
        request: &ApprovalRequest,
        retain: bool,
    ) -> Result<Option<ParkedDispatch>> {
        approval::validate(request)?;
        let request = request.clone();
        let identity = Arc::clone(&self.identity);
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let row = lookup(&tx, &request.invocation_id)?;
            original(&tx, &row)?;
            ensure!(row.approval.request == request, "approval request changed");
            if row.approval.decision == Some(ApprovalDecision::Approved)
                && matches!(
                    row.approval.invocation_state,
                    InvocationState::Started
                        | InvocationState::Unknown
                        | InvocationState::Succeeded
                        | InvocationState::Failed
                )
            {
                return Ok(None); // a durable start or its resolved outcome is never replayed
            }
            ensure!(row.result.is_none() && row.approval.decision == Some(ApprovalDecision::Approved)
                && row.approval.invocation_state == InvocationState::Intent && waiting(&tx, &row)?
                && matching_grant(&tx, &row)?, "parked effect cannot start");
            let agent = get_agent(&tx, &row.approval.agent_id)?;
            if !turn_slot_available(&tx, &agent)? { return Ok(None); }
            let generation: i64 = tx.query_row("SELECT generation FROM invocations WHERE id=?1",
                [&request.invocation_id], |r| r.get(0))?;
            ensure!(tx.execute("UPDATE invocations SET state='started' WHERE id=?1 AND state='intent'",
                [&request.invocation_id])? == 1, "dispatch lost");
            ensure!(tx.execute("UPDATE agents SET state='running' WHERE id=?1 AND state='waiting_approval' AND active_run=?2",
                params![row.approval.agent_id,row.approval.run_id])? == 1, "parked agent changed");
            ensure!(tx.execute("UPDATE runs SET state='running' WHERE id=?1 AND state='waiting_approval'",
                [&row.approval.run_id])? == 1, "parked run changed");
            event(&tx, &row.approval.agent_id, "invocation_started",
                json!({"id":request.invocation_id}))?;
            if retain {
                tx.execute("INSERT INTO temp.effect_worker_holds(run_id,agent_id,root_id,parent_id) VALUES (?1,?2,?3,?4)",
                    params![row.approval.run_id,agent.id,agent.root_id,agent.parent_id])?;
            }
            tx.commit()?;
            Ok(Some(ParkedDispatch { identity, request, agent_id:row.approval.agent_id,
                run_id:row.approval.run_id, generation, grant_epoch:row.approval.grant_epoch }))
        }).await?
    }

    // Only the supervisor calls this, AFTER the external-work future has joined,
    // including panic, shutdown and result-recording errors. Never release on a
    // run/grant fence or by receipt Drop: those do not prove cleanup has stopped.
    pub(crate) async fn release_parked_worker(&self, dispatch: &ParkedDispatch) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.identity, &dispatch.identity),
            "wrong_store_dispatch"
        );
        let d = dispatch.snapshot();
        self.db
            .call_raw(move |db| -> Result<()> {
                db.execute(
                    "DELETE FROM temp.effect_worker_holds WHERE run_id=?1 AND agent_id=?2",
                    params![d.run_id, d.agent_id],
                )?;
                Ok(())
            })
            .await?
    }

    /// Point-in-time recheck at each host boundary, not a filesystem lock.
    pub async fn parked_dispatch_live(&self, dispatch: &ParkedDispatch) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &dispatch.identity),
            "wrong_store_dispatch"
        );
        let d = dispatch.snapshot();
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let row = receipt(&tx, &d)?;
                Ok(row.result.is_none()
                    && row.approval.decision == Some(ApprovalDecision::Approved)
                    && row.approval.invocation_state == InvocationState::Started
                    && active(&tx, &d.agent_id, &d.run_id, d.generation)?
                    && task_current(&tx, &row)?
                    && matching_grant(&tx, &row)?)
            })
            .await?
    }

    /// Commit a fixed bounded result and the exact call-ID pair in the same
    /// transaction as ledger success and run completion. A late success is evidence
    /// only: it cannot ready a fenced run or be reconciled as not-started/failed.
    pub async fn complete_parked_effect(&self, dispatch: &ParkedDispatch) -> Result<bool> {
        ensure!(
            dispatch.request.kind == EffectKind::Write,
            "write receipt required"
        );
        self.complete_parked_result(dispatch, None).await
    }

    /// Commit a completely observed Process outcome, including nonzero/timeout.
    /// Ledger success means observed execution, never command success or rollback.
    pub async fn complete_parked_process(
        &self,
        dispatch: &ParkedDispatch,
        observation: crate::process::ProcessObservation,
    ) -> Result<bool> {
        ensure!(
            dispatch.request.kind == EffectKind::Process,
            "process receipt required"
        );
        observation.validate()?;
        self.complete_parked_result(dispatch, Some(observation))
            .await
    }

    async fn complete_parked_result(
        &self,
        dispatch: &ParkedDispatch,
        observation: Option<crate::process::ProcessObservation>,
    ) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &dispatch.identity),
            "wrong_store_dispatch"
        );
        let d = dispatch.snapshot();
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let row = receipt(&tx, &d)?;
            if !matches!(row.approval.invocation_state, InvocationState::Started|InvocationState::Unknown) {
                return Ok(false);
            }
            if !active(&tx, &d.agent_id, &d.run_id, d.generation)? || !task_current(&tx, &row)? || !matching_grant(&tx, &row)? {
                let entry = ledger::lookup(&tx, &d.request.invocation_id)?.context("missing parked effect")?;
                // The ledger's historic `late successful` marker means completed
                // execution evidence. For Process this includes nonzero/timeout;
                // it must prevent contradictory no-execution reconciliation.
                let evidence = if observation.is_some() {
                    "late successful process observation after fence; execution observed, not command success"
                } else {
                    "late successful parked effect observed after fence"
                };
                ledger::late_observation(&tx, &entry, evidence)?;
                tx.commit()?;
                return Ok(false);
            }
            if row.result.is_some() || row.approval.invocation_state != InvocationState::Started { return Ok(false); }
            ensure!(tx.execute("UPDATE invocations SET state='succeeded' WHERE id=?1 AND state='started'",
                [&d.request.invocation_id])? == 1, "effect outcome changed");
            let text = match &observation {
                Some(observation) => crate::process::result_text(observation, &row.call_id)?,
                None => r#"{"ok":true}"#.to_owned(),
            };
            pair_text(&tx, &row, "succeeded", &text, None)?;
            ensure!(tx.execute("UPDATE runs SET state='completed' WHERE id=?1 AND state='running'", [&d.run_id])? == 1, "effect run changed");
            tx.execute("UPDATE mail SET status='consumed' WHERE target_id=?1 AND status='claimed' AND run_id=?2",
                params![d.agent_id,d.run_id])?;
            ensure!(tx.execute("UPDATE agents SET state='ready',active_run=NULL WHERE id=?1 AND active_run=?2 AND state='running'",
                params![d.agent_id,d.run_id])? == 1, "effect run changed");
            event(&tx, &d.agent_id, "invocation_succeeded",json!({"id":d.request.invocation_id}))?;
            tx.commit()?;
            Ok(true)
        }).await?
    }

    /// A started failure is unknown even if the fixture reports error before I/O.
    /// No paired success, retry, or wakeup is invented. Repeated/late reports are inert.
    pub async fn fail_parked_effect(&self, dispatch: &ParkedDispatch) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &dispatch.identity),
            "wrong_store_dispatch"
        );
        let d = dispatch.snapshot();
        self.db.call_raw(move |db| -> Result<_> {
            let tx = db.transaction()?;
            let row = receipt(&tx, &d)?;
            if !matches!(row.approval.invocation_state, InvocationState::Started|InvocationState::Unknown) {
                return Ok(false);
            }
            let entry = ledger::lookup(&tx, &d.request.invocation_id)?.context("missing parked effect")?;
            if !active(&tx, &d.agent_id, &d.run_id, d.generation)? || !task_current(&tx, &row)? || !matching_grant(&tx, &row)? {
                ledger::late_observation(&tx, &entry, "late parked effect error after fence; outcome unknown")?;
                tx.commit()?;
                return Ok(false);
            }
            if row.result.is_some() || row.approval.invocation_state != InvocationState::Started { return Ok(false); }
            settle_run_invocations(&tx, &d.agent_id, false)?;
            tx.execute("UPDATE agents SET state='needs_attention',active_run=NULL,generation=generation+1 WHERE id=?1", [&d.agent_id])?;
            tx.execute("UPDATE runs SET state='interrupted' WHERE id=?1", [&d.run_id])?;
            event(&tx, &d.agent_id, "invocation_error",json!({"id":d.request.invocation_id,"reason":"parked effect failed; outcome unknown"}))?;
            delegation::terminal_task(&tx, &d.agent_id, Some(&d.run_id), "", "error")?;
            tx.commit()?;
            Ok(true)
        }).await?
    }

    /// Admit observation before any filesystem access. IDs/prefixes and public
    /// Work snapshots are not authority. No approval/effect intent is persisted.
    pub async fn begin_write_proposal(
        &self,
        authority: &RunAuthority,
        provider_invocation_id: &str,
        response: ProviderResponse,
    ) -> Result<WriteProposal> {
        self.begin_approval_proposal(
            authority,
            provider_invocation_id,
            response,
            EffectKind::Write,
        )
        .await
    }

    pub async fn begin_approval_proposal(
        &self,
        authority: &RunAuthority,
        provider_invocation_id: &str,
        response: ProviderResponse,
        kind: EffectKind,
    ) -> Result<ApprovalProposal> {
        ensure!(
            Arc::ptr_eq(&self.identity, &authority.identity),
            "wrong_store_authority"
        );
        bounded(provider_invocation_id, 128, "provider invocation id")?;
        validate_proposal(&response, kind)?;
        let authority = RunAuthority {
            identity: Arc::clone(&authority.identity),
            run_id: authority.run_id.clone(),
            agent_id: authority.agent_id.clone(),
            generation: authority.generation,
            native_role: std::sync::Mutex::new(None),
        };
        let provider_id = provider_invocation_id.to_owned();
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                ensure!(
                    proposal_live(
                        &tx,
                        &authority.agent_id,
                        &authority.run_id,
                        authority.generation,
                        &provider_id,
                        &response
                    )?,
                    "write proposal is not live"
                );
                let (scope, grant_epoch) = approval::grant(&tx, &authority.agent_id, kind)?;
                let scope = scope.context("write grant absent")?;
                let approval_id = loop {
                    let id = Uuid::new_v4().to_string();
                    if id != provider_id
                        && id != response.tool_calls[0].id
                        && ledger::lookup(&tx, &id)?.is_none()
                    {
                        break id;
                    }
                };
                Ok(ApprovalProposal {
                    kind,
                    authority,
                    provider_id,
                    response,
                    approval_id,
                    scope,
                    grant_epoch,
                })
            })
            .await?
    }

    /// Fresh point-in-time check for a proposal host, not a filesystem lock.
    pub async fn write_proposal_live(&self, proposal: &WriteProposal) -> Result<bool> {
        ensure!(
            proposal.kind == EffectKind::Write,
            "write proposal required"
        );
        self.approval_proposal_live(proposal).await
    }

    pub async fn approval_proposal_live(&self, proposal: &ApprovalProposal) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &proposal.authority.identity),
            "wrong_store_proposal"
        );
        let kind = proposal.kind;
        let (agent, run, generation, provider_id, response, scope, epoch) = (
            proposal.authority.agent_id.clone(),
            proposal.authority.run_id.clone(),
            proposal.authority.generation,
            proposal.provider_id.clone(),
            proposal.response.clone(),
            proposal.scope.clone(),
            proposal.grant_epoch,
        );
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let grant = approval::grant(&tx, &agent, kind)?;
                Ok(grant == (Some(scope), epoch)
                    && proposal_live(&tx, &agent, &run, generation, &provider_id, &response)?)
            })
            .await?
    }

    /// Park the exact host mapping under the pre-observation grant epoch. The
    /// epoch comparison and all durable writes share one transaction. Repeats may
    /// inspect an already persisted row, but never rehabilitate a fenced run.
    pub async fn park_write_proposal(
        &self,
        proposal: &WriteProposal,
        request: ApprovalRequest,
    ) -> Result<ParkedApproval> {
        ensure!(
            proposal.kind == EffectKind::Write && request.kind == EffectKind::Write,
            "write proposal required"
        );
        self.park_bound_approval_proposal(proposal, request).await
    }

    pub async fn park_bound_approval_proposal(
        &self,
        proposal: &ApprovalProposal,
        request: ApprovalRequest,
    ) -> Result<ParkedApproval> {
        ensure!(
            request.kind == proposal.kind
                && request.invocation_id == proposal.approval_id
                && request.scope == proposal.scope,
            "write proposal request changed"
        );
        self.park_proposal_inner(
            &proposal.authority,
            &proposal.provider_id,
            proposal.response.clone(),
            request,
            Some(proposal.grant_epoch),
        )
        .await
    }

    /// Commit a single bounded host-selected proposal and its *unstarted* unsafe intent,
    /// exactly after the started provider invocation. Does not execute or consent.
    pub async fn park_approval_proposal(
        &self,
        authority: &RunAuthority,
        provider_invocation_id: &str,
        response: ProviderResponse,
        request: ApprovalRequest,
    ) -> Result<ParkedApproval> {
        self.park_proposal_inner(authority, provider_invocation_id, response, request, None)
            .await
    }

    async fn park_proposal_inner(
        &self,
        authority: &RunAuthority,
        provider_invocation_id: &str,
        response: ProviderResponse,
        request: ApprovalRequest,
        expected_epoch: Option<i64>,
    ) -> Result<ParkedApproval> {
        approval::validate(&request)?;
        bounded(provider_invocation_id, 128, "provider invocation id")?;
        ensure!(
            Arc::ptr_eq(&self.identity, &authority.identity),
            "wrong_store_authority"
        );
        validate_proposal(&response, request.kind)?;
        ensure!(
            response.tool_calls[0].name == request.operation,
            "invalid parked write proposal"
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
                    && prior.call_id == response.tool_calls[0].id && original_response.as_deref() == Some(response_bytes.as_str())
                    && expected_epoch.is_none_or(|epoch| epoch == prior.approval.grant_epoch),
                    "parked proposal changed");
                return Ok(prior);
            }
            ensure!(proposal_live(&tx, &agent, &run, generation, &provider_id, &response)?,
                "write proposal is not live");
            ensure!(ledger::lookup(&tx,&request.invocation_id)?.is_none(), "approval id already used");
            let actor = get_agent(&tx, &agent)?;
            let (scope,grant_epoch) = approval::grant(&tx,&agent,request.kind)?;
            ensure!(scope.as_deref() == Some(request.scope.as_str())
                && expected_epoch.is_none_or(|epoch| epoch == grant_epoch), "write grant absent or changed");
            let intent=InvocationIntent { id:request.invocation_id.clone(),run_id:run.clone(),agent_id:agent.clone(),generation,
                class:EffectClass::Unsafe,version:request.version.clone(),target:request.target.clone(),scope:request.scope.clone(),
                policy:"approval-v1".into(),operation_fingerprint:request.invocation_id.clone(),recipient_key:None,retry_of:None };
            ensure!(tx.execute("UPDATE provider_turns SET response=?2 WHERE invocation_id=?1 AND response IS NULL",params![provider_id,response_bytes])? == 1,"provider response already recorded");
            ensure!(tx.execute("UPDATE invocations SET state='succeeded' WHERE id=?1 AND state='started'",[&provider_id])? == 1,"provider completion lost");
            tx.execute("INSERT INTO invocations(id,run_id,agent_id,generation,intent,state) VALUES (?1,?2,?3,?4,?5,'intent')",params![request.invocation_id,run,agent,generation,serde_json::to_string(&intent)?])?;
            tx.execute("INSERT INTO approvals(id,request,kind,scope,grant_epoch) VALUES (?1,?2,?3,?4,?5)",params![request.invocation_id,bytes,request.kind.as_str(),request.scope,grant_epoch])?;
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
            ensure!(row.approval.decision.is_none() && row.approval.invocation_state==InvocationState::Intent
                && waiting(&tx, &row)?, "parked approval is no longer pending");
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
                && (matches!(row.approval.invocation_state,InvocationState::NotStarted|InvocationState::Cancelled|InvocationState::Unknown)
                    || (matches!(row.approval.invocation_state,InvocationState::Succeeded|InvocationState::Failed)
                        && ledger::lookup(&tx, &id)?.is_some_and(|v| v.evidence.is_some()))),
                "approval run is not durably fenced for this task");
            pair(&tx,&row,"interrupted",Some(&evidence))?;
            tx.commit()?;
            lookup(db,&id)
        }).await?
    }
}
