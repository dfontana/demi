//! Trusted-local, host-neutral approval gate. No operation here performs an OS effect.
use super::*;
use crate::model::{EffectClass, InvocationIntent};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    Write,
    Process,
}
impl EffectKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Process => "process",
        }
    }
}

/// Exact, opaque bytes supplied by the trusted host. `parameters` are not JSON-normalized;
/// neither paths nor executables are validated here. Never include credentials or secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub invocation_id: String,
    pub kind: EffectKind,
    pub operation: String,
    pub target: String,
    pub parameters: Vec<u8>,
    pub version: String,
    pub scope: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approved,
    Denied,
}
impl ApprovalDecision {
    fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectGrant {
    pub agent_id: String,
    pub kind: EffectKind,
    pub scope: Option<String>,
    pub epoch: i64,
}
/// Owner-only inspection. Request bytes are sensitive and MUST NOT be projected into model context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingApproval {
    pub sequence: i64,
    pub request: ApprovalRequest,
    pub decision: Option<ApprovalDecision>,
    pub agent_id: String,
    pub run_id: String,
    pub grant_epoch: i64,
    pub invocation_state: crate::InvocationState,
}
/// Non-constructible dispatch receipt; runner may execute at most once after winning start.
/// A started external effect cannot be rolled back by cancellation/revocation.
pub struct ApprovedDispatch {
    identity: Arc<()>,
    request: ApprovalRequest,
    agent_id: String,
    run_id: String,
    generation: i64,
    grant_epoch: i64,
}
impl ApprovedDispatch {
    pub fn request(&self) -> &ApprovalRequest {
        &self.request
    }

    // Only internal DB closures duplicate receipt fields; callers cannot duplicate
    // the winning authority to run a second OS effect.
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

pub(super) fn validate(r: &ApprovalRequest) -> Result<()> {
    ensure!(
        r.operation != crate::process::OPERATION || r.kind == EffectKind::Process,
        "process operation reserved"
    );
    for (label, text, max) in [
        ("approval id", r.invocation_id.as_str(), 128),
        ("operation", r.operation.as_str(), 128),
        ("target", r.target.as_str(), 128),
        ("version", r.version.as_str(), 128),
        ("scope", r.scope.as_str(), 128),
    ] {
        bounded(text, max, label)?;
        ensure!(
            !text.chars().any(char::is_control),
            "invalid approval field"
        );
    }
    ensure!(
        !r.parameters.is_empty() && r.parameters.len() <= 16384,
        "invalid approval parameters size"
    );
    Ok(())
}
pub(super) fn grant(
    db: &rusqlite::Connection,
    agent: &str,
    kind: EffectKind,
) -> Result<(Option<String>, i64)> {
    Ok(db
        .query_row(
            "SELECT scope,epoch FROM effect_grants WHERE agent_id=?1 AND kind=?2",
            params![agent, kind.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((None, 0)))
}
fn check_authority(store: &Store, authority: &RunAuthority) -> Result<()> {
    ensure!(
        Arc::ptr_eq(&store.identity, &authority.identity),
        "wrong_store_authority"
    );
    Ok(())
}
pub(super) fn lookup(db: &rusqlite::Connection, id: &str) -> Result<PendingApproval> {
    let (request, decision, epoch, agent, run, state, sequence): (Vec<u8>,String,i64,String,String,String,i64) = db.query_row(
        "SELECT a.request,a.decision,a.grant_epoch,i.agent_id,i.run_id,i.state,i.seq FROM approvals a JOIN invocations i ON i.id=a.id WHERE a.id=?1",
        [id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?)))
        .optional()?.context("unknown approval")?;
    Ok(PendingApproval {
        sequence,
        request: serde_json::from_slice(&request)?,
        decision: match decision.as_str() {
            "pending" => None,
            "approved" => Some(ApprovalDecision::Approved),
            "denied" => Some(ApprovalDecision::Denied),
            _ => anyhow::bail!("invalid approval decision"),
        },
        agent_id: agent,
        run_id: run,
        grant_epoch: epoch,
        invocation_state: serde_json::from_value(Value::String(state))?,
    })
}
fn matches_authority(
    tx: &Transaction<'_>,
    p: &PendingApproval,
    authority: &RunAuthority,
) -> Result<bool> {
    Ok(p.agent_id == authority.agent_id
        && p.run_id == authority.run_id
        && active(
            tx,
            &authority.agent_id,
            &authority.run_id,
            authority.generation,
        )?)
}
impl Store {
    /// Trusted owner only. Grant kinds are independent of each other and of read grants.
    /// Every mutation advances the kind's epoch, including repeated grant/revoke.
    pub async fn set_effect_grant(
        &self,
        agent: &str,
        kind: EffectKind,
        scope: Option<&str>,
    ) -> Result<()> {
        bounded(agent, 128, "agent id")?;
        if let Some(scope) = scope {
            bounded(scope, 128, "effect scope")?;
            ensure!(!scope.chars().any(char::is_control), "invalid effect scope");
        }
        let (agent, scope) = (agent.to_owned(), scope.map(str::to_owned));
        self.db
            .call_raw(move |db| -> Result<()> {
                let tx = db.transaction()?;
                get_agent(&tx, &agent)?;
                tx.execute(
                    "INSERT INTO effect_grants(agent_id,kind,scope,epoch) VALUES (?1,?2,?3,1)
                ON CONFLICT(agent_id,kind) DO UPDATE SET scope=excluded.scope,epoch=epoch+1",
                    params![agent, kind.as_str(), scope],
                )?;
                event(
                    &tx,
                    &agent,
                    "effect_grant_changed",
                    json!({"kind":kind,"enabled":scope.is_some()}),
                )?;
                // A started effect may already have run. Re-granting the same scope
                // does not rehabilitate it; fence its run and preserve ambiguity.
                let run: Option<String> = tx.query_row(
                    "SELECT i.run_id FROM approvals a JOIN invocations i ON i.id=a.id
                     JOIN agents actor ON actor.id=i.agent_id AND actor.active_run=i.run_id
                     WHERE i.agent_id=?1 AND a.kind=?2 AND actor.state IN ('running','waiting_approval')
                     AND (i.state='started' OR (i.state='intent' AND EXISTS(
                         SELECT 1 FROM approval_calls ac WHERE ac.approval_id=a.id AND ac.result IS NULL))) LIMIT 1",
                    params![agent,kind.as_str()], |r| r.get(0)).optional()?;
                if let Some(run) = run {
                    let live: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE id=?1 AND active_run=?2 AND state IN ('running','waiting_approval'))",
                        params![agent,run], |r| r.get(0))?;
                    if live {
                        settle_run_invocations(&tx,&agent,false)?;
                        tx.execute("UPDATE agents SET state='needs_attention',active_run=NULL,generation=generation+1 WHERE id=?1",[&agent])?;
                        tx.execute("UPDATE runs SET state='interrupted' WHERE id=?1",[&run])?;
                        event(&tx,&agent,"interrupted",json!({"run_id":run,"reason":"effect_grant_changed"}))?;
                        delegation::terminal_task(&tx,&agent,Some(&run),"","error")?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await?
    }
    pub async fn effect_grant(&self, agent: &str, kind: EffectKind) -> Result<EffectGrant> {
        bounded(agent, 128, "agent id")?;
        let agent = agent.to_owned();
        self.db
            .call_raw(move |db| -> Result<_> {
                get_agent(db, &agent)?;
                let (scope, epoch) = grant(db, &agent, kind)?;
                Ok(EffectGrant {
                    agent_id: agent,
                    kind,
                    scope,
                    epoch,
                })
            })
            .await?
    }
    /// One transaction commits exact request + unsafe invocation intent. No I/O and no wait.
    pub async fn prepare_approval(
        &self,
        authority: &RunAuthority,
        request: ApprovalRequest,
    ) -> Result<PendingApproval> {
        check_authority(self, authority)?;
        validate(&request)?;
        let authority = (
            authority.run_id.clone(),
            authority.agent_id.clone(),
            authority.generation,
        );
        self.db.call_raw(move |db| -> Result<_> {
            let tx=db.transaction()?;
            ensure!(active(&tx,&authority.1,&authority.0,authority.2)?,"stale approval run");
            ensure!(!approval_calls::pending_for_run(&tx, &authority.0)?, "parked call must be paired before another approval");
            let bytes=serde_json::to_vec(&request)?;
            if ledger::lookup(&tx,&request.invocation_id)?.is_some() {
                let existing=lookup(&tx,&request.invocation_id)?;
                ensure!(serde_json::to_vec(&existing.request)? == bytes && existing.agent_id==authority.1 && existing.run_id==authority.0,
                    "approval id reused with different content");
                return Ok(existing);
            }
            let (scope,epoch)=grant(&tx,&authority.1,request.kind)?;
            // An ungranted request can be inspected and denied, but never approved or started.
            let intent=InvocationIntent { id:request.invocation_id.clone(),run_id:authority.0.clone(),agent_id:authority.1.clone(),generation:authority.2,
                class:EffectClass::Unsafe, version:request.version.clone(),target:request.target.clone(),scope:request.scope.clone(),
                policy:"approval-v1".into(),operation_fingerprint:request.invocation_id.clone(),recipient_key:None,retry_of:None };
            tx.execute("INSERT INTO invocations(id,run_id,agent_id,generation,intent,state) VALUES (?1,?2,?3,?4,?5,'intent')",
                params![request.invocation_id,authority.0,authority.1,authority.2,serde_json::to_string(&intent)?])?;
            tx.execute("INSERT INTO approvals(id,request,kind,scope,grant_epoch) VALUES (?1,?2,?3,?4,?5)",
                params![request.invocation_id,bytes,request.kind.as_str(),request.scope,epoch])?;
            event(&tx,&authority.1,"approval_pending",json!({"id":request.invocation_id,"kind":request.kind,"grant_present":scope.is_some()}))?;
            let result=lookup(&tx,&request.invocation_id)?;
            tx.commit()?;
            Ok(result)
        }).await?
    }
    /// Owner-only view; includes exact opaque parameter bytes. Never send to a provider.
    pub async fn approval(&self, id: &str) -> Result<PendingApproval> {
        bounded(id, 128, "approval id")?;
        let id = id.to_owned();
        self.db.call_raw(move |db| lookup(db, &id)).await?
    }
    /// Trusted owner inspection page. Includes exact sensitive request bytes; never
    /// forward this view to model/provider, logs, guests or untrusted frontends.
    pub async fn approvals(
        &self,
        agent: &str,
        after: i64,
        limit: usize,
    ) -> Result<Vec<PendingApproval>> {
        bounded(agent, 128, "agent id")?;
        ensure!(after >= 0, "invalid approval cursor");
        let agent = agent.to_owned();
        let limit = capped(limit, 100);
        self.db
            .call_raw(move |db| -> Result<_> {
                get_agent(db, &agent)?;
                let mut stmt = db.prepare(
                    "SELECT a.id FROM approvals a JOIN invocations i ON i.id=a.id
                WHERE i.agent_id=?1 AND i.seq>?2 ORDER BY i.seq LIMIT ?3",
                )?;
                let ids = stmt
                    .query_map(params![agent, after, limit], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                ids.iter().map(|id| lookup(db, id)).collect()
            })
            .await?
    }
    /// Trusted local owner action; no model/guest API may call this method.
    pub async fn decide_approval(
        &self,
        authority: &RunAuthority,
        id: &str,
        decision: ApprovalDecision,
    ) -> Result<PendingApproval> {
        check_authority(self, authority)?;
        bounded(id, 128, "approval id")?;
        let (id, run, agent, generation) = (
            id.to_owned(),
            authority.run_id.clone(),
            authority.agent_id.clone(),
            authority.generation,
        );
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let p = lookup(&tx, &id)?;
                ensure!(
                    !approval_calls::bound(&tx, &id)?,
                    "parked approval cannot be decided here"
                );
                ensure!(
                    p.agent_id == agent
                        && p.run_id == run
                        && active(&tx, &agent, &run, generation)?,
                    "stale approval run"
                );
                let (scope, epoch) = grant(&tx, &agent, p.request.kind)?;
                ensure!(
                    decision == ApprovalDecision::Denied
                        || (scope.as_deref() == Some(p.request.scope.as_str())
                            && epoch == p.grant_epoch),
                    "effect grant changed or absent"
                );
                if let Some(old) = p.decision {
                    ensure!(old == decision, "conflicting approval decision");
                    return Ok(p);
                }
                ensure!(
                    p.invocation_state == crate::InvocationState::Intent,
                    "approval no longer pending"
                );
                tx.execute(
                    "UPDATE approvals SET decision=?2 WHERE id=?1 AND decision='pending'",
                    params![id, decision.as_str()],
                )?;
                if decision == ApprovalDecision::Denied {
                    tx.execute(
                        "UPDATE invocations SET state='not_started' WHERE id=?1",
                        [&id],
                    )?;
                }
                event(
                    &tx,
                    &agent,
                    "approval_decided",
                    json!({"id":id,"decision":decision}),
                )?;
                let result = lookup(&tx, &id)?;
                tx.commit()?;
                Ok(result)
            })
            .await?
    }
    /// Atomic ledger single-winner start. Only `Some` authorizes the separately
    /// audited host to execute this exact operation. Changed bytes fail.
    pub async fn start_approved_effect(
        &self,
        authority: &RunAuthority,
        request: &ApprovalRequest,
    ) -> Result<Option<ApprovedDispatch>> {
        check_authority(self, authority)?;
        validate(request)?;
        let (request, identity, run, agent, generation) = (
            request.clone(),
            Arc::clone(&self.identity),
            authority.run_id.clone(),
            authority.agent_id.clone(),
            authority.generation,
        );
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let p = lookup(&tx, &request.invocation_id)?;
                ensure!(
                    !approval_calls::bound(&tx, &request.invocation_id)?,
                    "parked approval cannot be started"
                );
                ensure!(
                    matches_authority(
                        &tx,
                        &p,
                        &RunAuthority {
                            identity: Arc::clone(&identity),
                            run_id: run.clone(),
                            agent_id: agent.clone(),
                            generation,
                            native_role: std::sync::Mutex::new(None),
                        }
                    )?,
                    "stale approval run"
                );
                ensure!(p.request == request, "approval request changed");
                if p.invocation_state != crate::InvocationState::Intent
                    || p.decision != Some(ApprovalDecision::Approved)
                {
                    return Ok(None);
                }
                let (scope, epoch) = grant(&tx, &agent, request.kind)?;
                ensure!(
                    scope.as_deref() == Some(request.scope.as_str()) && epoch == p.grant_epoch,
                    "effect grant changed or absent"
                );
                ensure!(
                    tx.execute(
                        "UPDATE invocations SET state='started' WHERE id=?1 AND state='intent'",
                        [&request.invocation_id]
                    )? == 1,
                    "dispatch lost"
                );
                event(
                    &tx,
                    &agent,
                    "invocation_started",
                    json!({"id":request.invocation_id}),
                )?;
                tx.commit()?;
                Ok(Some(ApprovedDispatch {
                    identity,
                    request,
                    agent_id: agent,
                    run_id: run,
                    generation,
                    grant_epoch: epoch,
                }))
            })
            .await?
    }
    /// Check the receipt against the persisted exact request, live run and current
    /// write/process grant. This is a point-in-time check, not a filesystem lock.
    pub async fn approved_dispatch_live(&self, dispatch: &ApprovedDispatch) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &dispatch.identity),
            "wrong_store_dispatch"
        );
        let d = dispatch.snapshot();
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let p = lookup(&tx, &d.request.invocation_id)?;
                ensure!(
                    p.request == d.request
                        && p.agent_id == d.agent_id
                        && p.run_id == d.run_id
                        && p.grant_epoch == d.grant_epoch,
                    "invalid approved dispatch"
                );
                let (scope, epoch) = grant(&tx, &d.agent_id, d.request.kind)?;
                Ok(p.decision == Some(ApprovalDecision::Approved)
                    && p.invocation_state == crate::InvocationState::Started
                    && active(&tx, &d.agent_id, &d.run_id, d.generation)?
                    && scope.as_deref() == Some(d.request.scope.as_str())
                    && epoch == d.grant_epoch)
            })
            .await?
    }

    /// A started writer failure is conservatively unknown, including failures before
    /// rename: the durable start cannot be asserted not-started. The fixed reason
    /// contains no path or content. A later successful observation is still possible.
    pub async fn fail_approved_effect(&self, dispatch: &ApprovedDispatch) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &dispatch.identity),
            "wrong_store_dispatch"
        );
        let d = dispatch.snapshot();
        self.db
            .call_raw(move |db| -> Result<_> {
                let p = lookup(db, &d.request.invocation_id)?;
                ensure!(
                    p.request == d.request
                        && p.agent_id == d.agent_id
                        && p.run_id == d.run_id
                        && p.grant_epoch == d.grant_epoch,
                    "invalid approved dispatch"
                );
                Ok(())
            })
            .await??;
        self.fail_invocation(
            &dispatch.request.invocation_id,
            "approved effect failed; outcome unknown",
        )
        .await
    }

    /// Record an approved effect observation. False means stale or duplicate:
    /// do not publish success.
    /// External effects may have happened; leave `unknown` for operator reconciliation.
    pub async fn complete_approved_effect(&self, dispatch: &ApprovedDispatch) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &dispatch.identity),
            "wrong_store_dispatch"
        );
        let d = dispatch.snapshot();
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let p = lookup(&tx, &d.request.invocation_id)?;
                ensure!(
                    p.request == d.request
                        && p.agent_id == d.agent_id
                        && p.run_id == d.run_id
                        && p.grant_epoch == d.grant_epoch,
                    "invalid approved dispatch"
                );
                if !matches!(
                    p.invocation_state,
                    crate::InvocationState::Started | crate::InvocationState::Unknown
                ) {
                    return Ok(false);
                }
                let (scope, epoch) = grant(&tx, &d.agent_id, d.request.kind)?;
                if !active(&tx, &d.agent_id, &d.run_id, d.generation)?
                    || scope.as_deref() != Some(d.request.scope.as_str())
                    || epoch != d.grant_epoch
                {
                    let entry = ledger::lookup(&tx, &d.request.invocation_id)?
                        .context("unknown invocation")?;
                    ledger::late_observation(
                        &tx,
                        &entry,
                        "late successful approved effect observed after fence",
                    )?;
                    tx.commit()?;
                    return Ok(false);
                }
                if p.invocation_state != crate::InvocationState::Started {
                    return Ok(false);
                }
                tx.execute(
                    "UPDATE invocations SET state='succeeded' WHERE id=?1",
                    [&d.request.invocation_id],
                )?;
                event(
                    &tx,
                    &d.agent_id,
                    "invocation_succeeded",
                    json!({"id":d.request.invocation_id,"intermediate":true}),
                )?;
                tx.commit()?;
                Ok(true)
            })
            .await?
    }
}
