//! Owner-granted read dispatch. All checks and transcript/outcome writes stay on SQLite worker.
use super::*;
use crate::{
    model::{EffectClass, InvocationIntent},
    provider::{ProposedToolCall, ProviderResponse, ToolDefinition},
};

/// Read-only owner view of an agent's current workspace grant, not dispatch authority.
/// No stored grant is represented by `scope: None, epoch: 0`; revocation retains its epoch.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceGrant {
    pub agent_id: String,
    pub scope: Option<String>,
    pub epoch: i64,
}

#[derive(Debug, Clone)]
pub struct NativeDispatch {
    pub invocation_id: String,
    pub scope: String,
    pub call: ProposedToolCall,
    pub grant_epoch: i64,
}

pub(super) fn result(
    tx: &Transaction<'_>,
    id: &str,
    agent: &str,
    call: &str,
    text: &str,
) -> Result<()> {
    ensure!(
        tx.execute(
            "UPDATE native_calls SET result=?2 WHERE invocation_id=?1 AND result IS NULL",
            params![id, text]
        )? == 1,
        "native result already recorded"
    );
    message(
        tx,
        agent,
        "tool_result",
        &json!({"call_id":call,"text":text}).to_string(),
    )?;
    event(
        tx,
        agent,
        "native_result",
        json!({"invocation_id":id,"call_id":call}),
    )?;
    Ok(())
}

pub(super) fn ready(tx: &Transaction<'_>, agent: &str, run: &str) -> Result<()> {
    tx.execute("UPDATE runs SET state='completed' WHERE id=?1", [run])?;
    tx.execute(
        "UPDATE mail SET status='consumed' WHERE target_id=?1 AND status='claimed' AND run_id=?2",
        params![agent, run],
    )?;
    tx.execute("UPDATE agents SET active_run=NULL,state='ready' WHERE id=?1 AND active_run=?2 AND state='running'",params![agent,run])?;
    delegation::flush_deferred(tx, agent)?;
    Ok(())
}

pub(super) fn commit(
    tx: &Transaction<'_>,
    entry: &InvocationIntent,
    response: &ProviderResponse,
) -> Result<()> {
    let call = &response.tool_calls[0];
    let actor = get_agent(tx, &entry.agent_id)?;
    let id = format!("native:{}", entry.run_id);
    let used: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM native_calls WHERE agent_id=?1 AND call_id=?2 UNION SELECT 1 FROM control_calls WHERE agent_id=?1 AND call_id=?2 UNION SELECT 1 FROM approval_calls WHERE agent_id=?1 AND call_id=?2)", params![actor.id,call.id], |r|r.get(0))?;
    if used {
        // No orphaned projected proposal when an identity has already been used.
        tx.execute(
            "UPDATE agents SET state='needs_attention',active_run=NULL WHERE id=?1",
            [&actor.id],
        )?;
        tx.execute(
            "UPDATE runs SET state='completed' WHERE id=?1",
            [&entry.run_id],
        )?;
        event(
            tx,
            &actor.id,
            "native_denied",
            json!({"reason":"call_id_reused"}),
        )?;
        delegation::terminal_task(tx, &actor.id, Some(&entry.run_id), "", "error")?;
        return Ok(());
    }
    let grant: Option<(String, i64)> = tx
        .query_row(
            "SELECT scope,epoch FROM workspace_grants WHERE agent_id=?1 AND scope IS NOT NULL",
            [&actor.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let epoch: i64 = tx.query_row(
        "SELECT task_epoch FROM agents WHERE id=?1",
        [&actor.id],
        |r| r.get(0),
    )?;
    let rounds: i64 = tx.query_row("SELECT count(*) FROM provider_turns p JOIN invocations i ON i.id=p.invocation_id JOIN runs r ON r.id=i.run_id WHERE r.agent_id=?1 AND r.task_epoch=?2 AND json_array_length(json_extract(p.response,'$.tool_calls'))>0",params![actor.id,epoch],|r|r.get(0))?;
    let limit: i64 = tx.query_row(
        "SELECT max_tool_rounds FROM root_policy WHERE root_id=?1",
        [&actor.root_id],
        |r| r.get(0),
    )?;
    let intent = InvocationIntent {
        id: id.clone(),
        run_id: entry.run_id.clone(),
        agent_id: actor.id.clone(),
        generation: entry.generation,
        class: EffectClass::ReadOnly,
        version: "native-read-v1".into(),
        target: call.name.clone(),
        scope: grant
            .as_ref()
            .map_or("ungranted", |(s, _)| s.as_str())
            .to_owned(),
        policy: "workspace-grant-v1".into(),
        operation_fingerprint: entry.run_id.clone(),
        recipient_key: None,
        retry_of: None,
    };
    tx.execute("INSERT INTO invocations(id,run_id,agent_id,generation,intent,state) VALUES (?1,?2,?3,?4,?5,'intent')",params![id,entry.run_id,actor.id,entry.generation,serde_json::to_string(&intent)?])?;
    tx.execute("INSERT INTO native_calls(invocation_id,agent_id,call_id,name,arguments,grant_epoch) VALUES (?1,?2,?3,?4,?5,?6)",params![id,actor.id,call.id,call.name,call.arguments_json,grant.as_ref().map(|(_,epoch)|epoch)])?;
    event(
        tx,
        &actor.id,
        "invocation_intent",
        json!({"id":id,"class":"read_only","run_id":entry.run_id}),
    )?;
    message(
        tx,
        &actor.id,
        "assistant_calls",
        &serde_json::to_string(response)?,
    )?;
    let denial = if rounds > limit {
        Some("tool_round_limit")
    } else if !crate::native::valid(call) {
        Some("invalid_arguments")
    } else if grant.is_none() {
        Some("denied")
    } else {
        None
    };
    if let Some(code) = denial {
        tx.execute(
            "UPDATE invocations SET state='not_started' WHERE id=?1",
            [&id],
        )?;
        result(
            tx,
            &id,
            &actor.id,
            &call.id,
            &json!({"error":code}).to_string(),
        )?;
        ready(tx, &actor.id, &entry.run_id)?;
        if code == "tool_round_limit" {
            tx.execute(
                "UPDATE agents SET state='needs_attention' WHERE id=?1",
                [&actor.id],
            )?;
            delegation::terminal_task(tx, &actor.id, Some(&entry.run_id), "", "error")?;
        }
    }
    Ok(())
}

struct RecoveryRow {
    run: String,
    agent: String,
    generation: i64,
    state: String,
    intent: String,
    call_id: String,
    name: String,
    arguments: String,
    result: Option<String>,
    recovery_evidence: Option<String>,
    run_generation: i64,
    run_state: String,
    run_epoch: i64,
    run_attempt: i64,
    agent_epoch: i64,
    agent_attempt: i64,
    active_run: Option<String>,
    agent_state: String,
    response: Option<String>,
}

fn recovery_row(tx: &Transaction<'_>, id: &str) -> Result<RecoveryRow> {
    tx.query_row(
        "SELECT i.run_id,i.agent_id,i.generation,i.state,i.intent,
                n.call_id,n.name,n.arguments,n.result,n.recovery_evidence,
                r.generation,r.state,r.task_epoch,r.task_attempt,
                a.task_epoch,a.task_attempt,a.active_run,a.state,
                (SELECT MAX(pt.response) FROM provider_turns pt
                 JOIN invocations p ON p.id=pt.invocation_id
                 WHERE p.run_id=i.run_id AND p.agent_id=i.agent_id
                   AND p.generation=i.generation AND p.state='succeeded'
                   AND pt.response IS NOT NULL
                 HAVING COUNT(*)=1)
         FROM native_calls n
         JOIN invocations i ON i.id=n.invocation_id
         JOIN runs r ON r.id=i.run_id AND r.agent_id=i.agent_id
         JOIN agents a ON a.id=i.agent_id
         WHERE n.invocation_id=?1 AND n.agent_id=i.agent_id",
        [id],
        |r| {
            Ok(RecoveryRow {
                run: r.get(0)?,
                agent: r.get(1)?,
                generation: r.get(2)?,
                state: r.get(3)?,
                intent: r.get(4)?,
                call_id: r.get(5)?,
                name: r.get(6)?,
                arguments: r.get(7)?,
                result: r.get(8)?,
                recovery_evidence: r.get(9)?,
                run_generation: r.get(10)?,
                run_state: r.get(11)?,
                run_epoch: r.get(12)?,
                run_attempt: r.get(13)?,
                agent_epoch: r.get(14)?,
                agent_attempt: r.get(15)?,
                active_run: r.get(16)?,
                agent_state: r.get(17)?,
                response: r.get(18)?,
            })
        },
    )
    .optional()?
    .context("unknown native invocation")
}

fn validate_recovery(row: &RecoveryRow, id: &str) -> Result<()> {
    let intent: InvocationIntent = serde_json::from_str(&row.intent)?;
    ensure!(
        id == format!("native:{}", row.run)
            && intent.id == id
            && intent.run_id == row.run
            && intent.agent_id == row.agent
            && intent.generation == row.generation
            && row.generation == row.run_generation
            && intent.class == EffectClass::ReadOnly
            && intent.version == "native-read-v1"
            && intent.target == row.name
            && intent.operation_fingerprint == row.run
            && intent.policy == "workspace-grant-v1"
            && intent.recipient_key.is_none()
            && intent.retry_of.is_none(),
        "invalid native invocation identity"
    );
    let response: ProviderResponse = serde_json::from_str(
        row.response
            .as_deref()
            .context("missing original provider proposal")?,
    )?;
    ensure!(
        response.tool_calls.len() == 1
            && response.tool_calls[0].id == row.call_id
            && response.tool_calls[0].name == row.name
            && response.tool_calls[0].arguments_json == row.arguments
            && crate::native::is_read(&row.name),
        "native invocation does not match original provider proposal"
    );
    Ok(())
}

pub(super) fn set_grant(tx: &Transaction<'_>, agent: &str, scope: Option<&str>) -> Result<()> {
    get_agent(tx, agent)?;
    tx.execute("INSERT INTO workspace_grants(agent_id,scope,epoch) VALUES (?1,?2,1) ON CONFLICT(agent_id) DO UPDATE SET scope=excluded.scope,epoch=epoch+1", params![agent, scope])?;
    event(
        tx,
        agent,
        "workspace_grant_changed",
        json!({"enabled":scope.is_some()}),
    )?;
    Ok(())
}

impl Store {
    /// Inspect the current grant without changing state or touching the workspace.
    /// Unknown agents fail; agents without a grant row have a zero epoch. This is
    /// trusted owner metadata, not proof of a valid registration or a live host.
    pub async fn workspace_grant(&self, agent: &str) -> Result<WorkspaceGrant> {
        bounded(agent, 128, "agent id")?;
        let agent = agent.to_owned();
        self.db
            .call_raw(move |db| -> Result<_> {
                db.query_row(
                    "SELECT a.id,g.scope,COALESCE(g.epoch,0) FROM agents a
                     LEFT JOIN workspace_grants g ON g.agent_id=a.id WHERE a.id=?1",
                    [agent],
                    |r| {
                        Ok(WorkspaceGrant {
                            agent_id: r.get(0)?,
                            scope: r.get(1)?,
                            epoch: r.get(2)?,
                        })
                    },
                )
                .optional()?
                .context("unknown agent")
            })
            .await?
    }

    /// Trusted local-owner API. Scope is an opaque host registration key, not a path or model argument.
    /// Re-granting and revocation both increment the epoch, invalidating in-flight results.
    pub async fn set_workspace_grant(&self, agent: &str, scope: Option<&str>) -> Result<()> {
        bounded(agent, 128, "agent id")?;
        if let Some(scope) = scope {
            bounded(scope, 128, "workspace scope")?;
            ensure!(
                !scope.chars().any(char::is_control),
                "invalid workspace scope"
            );
        }
        let (agent, scope) = (agent.to_owned(), scope.map(str::to_owned));
        self.db
            .call_raw(move |db| -> Result<()> {
                let tx = db.transaction()?;
                set_grant(&tx, &agent, scope.as_deref())?;
                tx.commit()?;
                Ok(())
            })
            .await?
    }

    /// Advertise reads only when a host is registered; grant possession alone is insufficient.
    pub async fn native_tools(&self, agent: &str) -> Result<Vec<ToolDefinition>> {
        let agent = agent.to_owned();
        let enabled = self.db.call_raw(move |db| -> Result<bool> {
            Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM workspace_grants WHERE agent_id=?1 AND scope IS NOT NULL)",[agent],|r|r.get(0))?)
        }).await??;
        Ok(if enabled {
            crate::native::definitions()
        } else {
            Vec::new()
        })
    }

    /// Atomically win dispatch and recheck the exact run and epoch immediately before I/O.
    /// A revoked/invalid proposal receives a paired error without host execution.
    pub async fn start_native(&self, id: &str) -> Result<Option<NativeDispatch>> {
        bounded(id, 128, "native invocation")?;
        let id = id.to_owned();
        self.db.call_raw(move |db| -> Result<Option<NativeDispatch>> {
            let tx=db.transaction()?;
            type PendingRow = (String,String,String,i64,String,String,Option<i64>,String);
            let row: Option<PendingRow> = tx.query_row(
                "SELECT i.run_id,i.agent_id,i.intent,i.generation,n.call_id,n.name,n.grant_epoch,n.arguments FROM invocations i JOIN native_calls n ON n.invocation_id=i.id WHERE i.id=?1 AND i.state='intent'",[&id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))).optional()?;
            let Some((run,agent,serialized,generation,call_id,name,epoch,args))=row else {return Ok(None)};
            let intent: InvocationIntent=serde_json::from_str(&serialized)?;
            let grant: Option<(String,i64)> = tx.query_row("SELECT scope,epoch FROM workspace_grants WHERE agent_id=?1 AND scope IS NOT NULL",[&agent],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            if !active(&tx,&agent,&run,generation)? || grant.as_ref().is_none_or(|(scope,grant_epoch)| epoch!=Some(*grant_epoch)||scope!=&intent.scope) {
                if active(&tx,&agent,&run,generation)? {
                    tx.execute("UPDATE invocations SET state='not_started' WHERE id=?1",[&id])?;
                    result(&tx,&id,&agent,&call_id,&json!({"error":"denied"}).to_string())?;
                    ready(&tx,&agent,&run)?;
                }
                tx.commit()?;
                return Ok(None);
            }
            let won=tx.execute("UPDATE invocations SET state='started' WHERE id=?1 AND state='intent'",[&id])? == 1;
            if !won {return Ok(None)}
            event(&tx,&agent,"invocation_started",json!({"id":id}))?;
            tx.commit()?;
            Ok(Some(NativeDispatch { invocation_id:id, scope:grant.expect("checked").0, call:ProposedToolCall{id:call_id,name,arguments_json:args},grant_epoch:epoch.expect("checked") }))
        }).await?
    }

    /// Fence run and grant in one transaction; never publish data observed under a revoked grant.
    pub async fn finish_native(
        &self,
        dispatch: &NativeDispatch,
        output: crate::native::NativeToolResult,
    ) -> Result<bool> {
        let dispatch = dispatch.clone();
        self.db.call_raw(move |db| -> Result<bool> {
            let tx=db.transaction()?;
            let row: Option<(String,String,i64,String,String)> = tx.query_row("SELECT i.run_id,i.agent_id,i.generation,i.state,i.intent FROM invocations i JOIN native_calls n ON n.invocation_id=i.id WHERE i.id=?1 AND n.call_id=?2",params![dispatch.invocation_id,dispatch.call.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
            let Some((run,agent,generation,state,serialized))=row else {return Ok(false)};
            if state!="started" {return Ok(false)}
            if !active(&tx,&agent,&run,generation)? {
                tx.execute("UPDATE invocations SET state='unknown',evidence=coalesce(evidence,'late native result after run fence') WHERE id=?1",[&dispatch.invocation_id])?;
                tx.commit()?;
                return Ok(false);
            }
            let intent:InvocationIntent=serde_json::from_str(&serialized)?;
            let grant: Option<(String,i64)>=tx.query_row("SELECT scope,epoch FROM workspace_grants WHERE agent_id=?1 AND scope IS NOT NULL",[&agent],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            let valid=grant.is_some_and(|(scope,epoch)|scope==intent.scope && scope==dispatch.scope && epoch==dispatch.grant_epoch);
            let text=if valid {crate::native::result_text(output, &dispatch.call.id)} else {json!({"error":"denied"}).to_string()};
            tx.execute("UPDATE invocations SET state='succeeded' WHERE id=?1",[&dispatch.invocation_id])?;
            result(&tx,&dispatch.invocation_id,&agent,&dispatch.call.id,&text)?;
            ready(&tx,&agent,&run)?;
            event(&tx,&agent,"invocation_succeeded",json!({"id":dispatch.invocation_id,"intermediate":true}))?;
            tx.commit()?;
            Ok(true)
        }).await?
    }

    /// Trusted owner only: close a missing native pair after its run is durably fenced.
    /// This records *only* transcript closure, not an effect outcome or proof of no I/O.
    /// Evidence is for owner inspection, never sent to the provider. It must be non-secret.
    /// A separate reconciliation can resolve an unknown invocation later.
    pub async fn close_interrupted_native(
        &self,
        id: &str,
        evidence: &str,
    ) -> Result<crate::Invocation> {
        bounded(id, 128, "native invocation")?;
        bounded(evidence, 2048, "owner closure evidence")?;
        let (id, evidence) = (id.to_owned(), evidence.to_owned());
        self.db
            .call_raw(move |db| -> Result<crate::Invocation> {
                let tx = db.transaction()?;
                let row = recovery_row(&tx, &id)?;
                validate_recovery(&row, &id)?;
                let interrupted = json!({"error":"interrupted"}).to_string();
                if row.result.is_some() {
                    ensure!(
                        row.result.as_deref() == Some(interrupted.as_str())
                            && row.recovery_evidence.as_deref() == Some(evidence.as_str()),
                        "native call is already paired with different closure or evidence"
                    );
                    return ledger::lookup(&tx, &id)?.context("missing native invocation");
                }
                ensure!(
                    row.recovery_evidence.is_none(),
                    "native closure evidence without result"
                );
                ensure!(
                    matches!(
                        row.run_state.as_str(),
                        "interrupted" | "cancelled" | "completed"
                    ) && row.active_run.is_none()
                        && matches!(row.agent_state.as_str(), "needs_attention" | "cancelled")
                        && row.run_epoch == row.agent_epoch
                        && row.run_attempt == row.agent_attempt,
                    "native run is not durably fenced for this task"
                );
                let eligible =
                    matches!(row.state.as_str(), "not_started" | "unknown" | "cancelled")
                        || (matches!(row.state.as_str(), "succeeded" | "failed")
                            && ledger::lookup(&tx, &id)?
                                .is_some_and(|entry| entry.evidence.is_some()));
                ensure!(
                    eligible,
                    "native invocation is not interrupted or reconciled"
                );
                ensure!(
                    tx.execute(
                        "UPDATE native_calls SET result=?2,recovery_evidence=?3
                     WHERE invocation_id=?1 AND result IS NULL AND recovery_evidence IS NULL",
                        params![id, interrupted, evidence]
                    )? == 1,
                    "native result already recorded"
                );
                message(
                    &tx,
                    &row.agent,
                    "tool_result",
                    &json!({"call_id":row.call_id,"text":interrupted}).to_string(),
                )?;
                delegation::flush_deferred(&tx, &row.agent)?;
                event(
                    &tx,
                    &row.agent,
                    "native_interrupted_closed",
                    json!({"invocation_id":id,"call_id":row.call_id}),
                )?;
                let closed = ledger::lookup(&tx, &id)?.context("missing native invocation")?;
                tx.commit()?;
                Ok(closed)
            })
            .await?
    }

    /// The only pending proposal belonging to a run; no replay across restart.
    pub async fn pending_native(&self, run: &str) -> Result<Option<String>> {
        let run = run.to_owned();
        self.db.call_raw(move |db| -> Result<Option<String>> {
            Ok(db.query_row("SELECT i.id FROM invocations i JOIN native_calls n ON n.invocation_id=i.id WHERE i.run_id=?1 AND i.state='intent'",[run],|r|r.get(0)).optional()?)
        }).await?
    }
}
