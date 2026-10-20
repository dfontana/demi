//! Schema-4 local-owner policy and transactional, host-dispatched control calls.
//! Model arguments are data. The actor is always resolved from the active ledger run.
use super::*;
use crate::{
    model::TaskKind,
    provider::{ProposedToolCall, ProviderResponse, ToolDefinition},
};
use anyhow::Context;

pub(super) fn defer_claim(tx: &Transaction<'_>, id: &str, reason: &str) -> Result<()> {
    let latest: Option<String> = tx
        .query_row(
            "SELECT kind FROM events WHERE agent_id=?1 ORDER BY id DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    if latest.as_deref() != Some("claim_deferred") {
        event(tx, id, "claim_deferred", json!({"reason":reason}))?;
    }
    Ok(())
}

pub(super) fn check_spawn_quota(tx: &Transaction<'_>, parent: &Agent, depth: i64) -> Result<()> {
    let (max_agents, max_depth, max_children): (i64, i64, i64) = tx.query_row(
        "SELECT max_agents,max_depth,max_children FROM root_policy WHERE root_id=?1",
        [&parent.root_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    ensure!(depth < max_depth, "depth_limit");
    let agents: i64 = tx.query_row(
        "SELECT count(*) FROM agents WHERE root_id=?1",
        [&parent.root_id],
        |r| r.get(0),
    )?;
    ensure!(agents < max_agents, "agent_limit");
    let children: i64 = tx.query_row(
        "SELECT count(*) FROM agents WHERE parent_id=?1 AND state NOT IN ('idle','cancelled')",
        [&parent.id],
        |r| r.get(0),
    )?;
    ensure!(children < max_children, "child_limit");
    check_mail_quota(tx, &parent.root_id)
}

pub(super) fn check_mail_quota(tx: &Transaction<'_>, root: &str) -> Result<()> {
    // Current native outcome/agent notifications are nontriggering, durable
    // observations. They must not prevent the owner from supplying input that
    // consumes them. Keep the legacy cap unchanged for roots without a native
    // session, and bound requested triggering work independently of outcomes.
    let (pending, limit): (i64,i64) = tx.query_row("SELECT (SELECT count(*) FROM mail m JOIN agents a ON a.id=m.target_id WHERE a.root_id=?1 AND m.status='pending' AND (m.triggering=1 OR NOT EXISTS(SELECT 1 FROM temp.session_worker_limits WHERE root_id=?1))), max_pending_mail FROM root_policy WHERE root_id=?1", [root], |r| Ok((r.get(0)?,r.get(1)?)))?;
    ensure!(pending < limit, "mail_limit");
    Ok(())
}

/// Finite policy for an owner-controlled local root. Never available to model/provider code.
#[derive(Debug, Clone, Copy)]
pub struct RootPolicy {
    pub max_agents: i64,
    pub max_depth: i64,
    pub max_pending_mail: i64,
    pub max_children: i64,
    pub max_child_turns: i64,
    pub max_parent_turns: i64,
    pub max_tool_rounds: i64,
}

impl Store {
    /// Advertise only operations granted to this actor; the dispatcher checks again.
    pub async fn control_tools(&self, agent: &str) -> Result<Vec<ToolDefinition>> {
        let id = agent.to_owned();
        self.db.call_raw(move |db| -> Result<_> {
            let allowed: bool = db.query_row("SELECT can_spawn=1 AND remaining_spawns>0 FROM agent_grants WHERE agent_id=?1",[&id],|r|r.get(0))?;
            let specs = [
                ("spawn_agent", "Create a bounded direct child", r#"{"type":"object","properties":{"name":{"type":"string"},"prompt":{"type":"string"}},"required":["name","prompt"]}"#),
                ("await_agent", "Wait for a direct child's exact task attempt (task_epoch/task_attempt select an older result)", r#"{"type":"object","properties":{"child_id":{"type":"string"},"task_epoch":{"type":"integer","minimum":1},"task_attempt":{"type":"integer","minimum":1}},"required":["child_id"]}"#),
                ("message_agent", "Message a permitted parent or child", r#"{"type":"object","properties":{"target_id":{"type":"string"},"text":{"type":"string"}},"required":["target_id","text"]}"#),
                ("request_input", "Wait for the local owner's answer", r#"{"type":"object","properties":{"question":{"type":"string"}},"required":["question"]}"#),
            ];
            Ok(specs.into_iter().filter(|(name,_,_)| allowed || *name != "spawn_agent")
                .map(|(name,description,parameters_json)| ToolDefinition{name:name.into(),description:description.into(),parameters_json:parameters_json.into()}).collect())
        }).await?
    }

    pub(crate) async fn task_control_tools(&self, agent: &str) -> Result<Vec<ToolDefinition>> {
        let mut tools = self.control_tools(agent).await?;
        tools.retain(|t| t.name != "spawn_agent");
        if let Some(await_tool) = tools.iter_mut().find(|t| t.name == "await_agent") {
            await_tool.description = "Inspect an exact direct-child task result. Foreground calls return pending immediately; only background workers may park, releasing their running slot. Use receipt task_epoch/task_attempt to select older results.".into();
        }
        tools.extend(super::tasks::tools());
        Ok(tools)
    }

    pub async fn set_root_policy(&self, root: &str, policy: RootPolicy) -> Result<()> {
        ensure!(
            policy.max_agents > 0
                && policy.max_agents <= 256
                && policy.max_depth > 0
                && policy.max_depth <= 16
                && policy.max_pending_mail > 0
                && policy.max_pending_mail <= 1024
                && policy.max_children > 0
                && policy.max_children <= 32
                && policy.max_child_turns > 0
                && policy.max_child_turns <= 32
                && policy.max_parent_turns > 0
                && policy.max_parent_turns <= 32
                && policy.max_tool_rounds > 0
                && policy.max_tool_rounds <= 32,
            "invalid finite policy"
        );
        let root = root.to_owned();
        self.db.call_raw(move |db| -> Result<()> {
            let tx = db.transaction()?;
            ensure!(get_agent(&tx, &root)?.parent_id.is_none(), "not a root");
            tx.execute("UPDATE root_policy SET max_agents=?2,max_depth=?3,max_pending_mail=?4,max_children=?5,max_child_turns=?6,max_parent_turns=?7,max_tool_rounds=?8 WHERE root_id=?1",
                params![root,policy.max_agents,policy.max_depth,policy.max_pending_mail,policy.max_children,policy.max_child_turns,policy.max_parent_turns,policy.max_tool_rounds])?;
            event(&tx, &root, "policy_changed", json!({"version":1}))?;
            tx.commit()?;
            Ok(())
        }).await?
    }

    /// Owner-only grant; cannot be called through a model-directed control operation.
    pub async fn set_agent_grant(
        &self,
        agent: &str,
        can_spawn: bool,
        can_message_sibling: bool,
    ) -> Result<()> {
        let id = agent.to_owned();
        self.db
            .call_raw(move |db| -> Result<()> {
                let tx = db.transaction()?;
                get_agent(&tx, &id)?;
                tx.execute(
                    "UPDATE agent_grants SET can_spawn=?2,can_message_sibling=?3,remaining_spawns=CASE WHEN ?2 THEN 1 ELSE 0 END WHERE agent_id=?1",
                    params![id, can_spawn, can_message_sibling],
                )?;
                event(
                    &tx,
                    &id,
                    "grant_changed",
                    json!({"version":1,"spawn":can_spawn,"sibling":can_message_sibling}),
                )?;
                tx.commit()?;
                Ok(())
            })
            .await?
    }
}

pub(super) fn submit_task(
    tx: &Transaction<'_>,
    root: &str,
    text: &str,
    kind: TaskKind,
    fanout: u8,
) -> Result<()> {
    let parent = get_agent(tx, root)?;
    ensure!(
        parent.parent_id.is_none() && parent.state != AgentState::Cancelled,
        "root_required"
    );
    if kind == TaskKind::Coding {
        ensure!(parent.state == AgentState::Idle, "root_busy");
    }
    if kind == TaskKind::General {
        ensure!(fanout == 0, "fanout_requires_coding");
        inbound(tx, root, None, text, "send")?;
        return Ok(());
    }
    let count = if fanout == 0 { 1 } else { fanout };
    let max_children: i64 = tx.query_row(
        "SELECT max_children FROM root_policy WHERE root_id=?1",
        [root],
        |r| r.get(0),
    )?;
    ensure!(i64::from(count) <= max_children, "fanout_limit");
    // Admission for the whole batch precedes any side effect. A single transaction rolls back all.
    for index in 0..count {
        check_spawn_quota(tx, &parent, 0)?;
        let child = Uuid::new_v4().to_string();
        tx.execute("INSERT INTO agents(id,parent_id,root_id,name,state,depth,task_epoch) VALUES (?1,?2,?2,?3,'ready',1,1)", params![child,root,format!("coding-{index}")])?;
        tx.execute("INSERT INTO agent_grants(agent_id) VALUES (?1)", [&child])?;
        tx.execute(
            "INSERT INTO waits(agent_id,child_id,child_epoch,child_attempt,call_id,kind) VALUES (?1,?2,1,1,?2,'batch')",
            params![root, child],
        )?;
        insert_mail(tx, &child, Some(root), "prompt", text, true)?;
        message(tx, &child, "user", text)?;
        event(
            tx,
            &child,
            "delegated",
            json!({"parent_id":root,"kind":"coding"}),
        )?;
    }
    // Parent cannot run first. Last child's terminal transition wakes it. Owner input is queued.
    inbound(tx, root, None, text, "send")?;
    tx.execute(
        "UPDATE agent_grants SET remaining_spawns=0 WHERE agent_id=?1",
        [root],
    )?;
    tx.execute(
        "UPDATE agents SET state='waiting_child' WHERE id=?1",
        [root],
    )?;
    event(tx, root, "delegation_wait", json!({"children":count}))?;
    Ok(())
}

/// Record the first terminal outcome for this exact task attempt, even when nobody is
/// waiting yet. The same transaction delivers a matching wait once. Runs carry their
/// task identity from claim; never infer it from the latest assistant message/run.
pub(super) fn terminal_task(
    tx: &Transaction<'_>,
    child: &str,
    run: Option<&str>,
    text: &str,
    status: &str,
) -> Result<bool> {
    let (epoch, attempt, generation): (i64, i64, i64) = if let Some(run) = run {
        tx.query_row(
            "SELECT task_epoch,task_attempt,generation FROM runs WHERE id=?1 AND agent_id=?2",
            params![run, child],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
    } else {
        tx.query_row(
            "SELECT task_epoch,task_attempt,generation FROM agents WHERE id=?1",
            [child],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?
    };
    // Pre-v4 work has no provable task identity. Do not manufacture one on upgrade.
    if epoch == 0 {
        return Ok(false);
    }
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO task_results(agent_id,task_epoch,task_attempt,run_id,generation,status,text) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![child,epoch,attempt,run,generation,status,text.chars().take(2048).collect::<String>()],
    )?;
    if inserted == 0 {
        return Ok(false);
    } // immutable first terminal outcome
    let parent: Option<String> =
        tx.query_row("SELECT parent_id FROM agents WHERE id=?1", [child], |r| {
            r.get(0)
        })?;
    let Some(parent) = parent else {
        return Ok(false);
    };
    let product = super::tasks::record_at(tx, child, epoch, attempt)?;
    if let Some(assignment) = &product {
        let notice = terminal_notice(
            json!({"child_id":child,"task_epoch":epoch,"task_attempt":attempt,"run_id":run,"generation":generation,"status":status,"assignment":assignment}),
            text,
        )?;
        // A terminal observation is not new requested work. Never lose its ordered
        // notification merely because request admission mail is currently full.
        insert_mail(tx, &parent, Some(child), "task_result", &notice, false)?;
        project_inbound(tx, &parent, &notice)?;
        event(
            tx,
            &parent,
            "task_result",
            json!({"child_id":child,"task_epoch":epoch,"task_attempt":attempt,"run_id":run,"status":status}),
        )?;
    }
    let wait: Option<(String, String)> = tx.query_row(
        "SELECT call_id,kind FROM waits WHERE agent_id=?1 AND child_id=?2 AND child_epoch=?3 AND child_attempt=?4",
        params![parent,child,epoch,attempt], |r| Ok((r.get(0)?,r.get(1)?)),
    ).optional()?;
    let Some((call_id, kind)) = wait else {
        return Ok(product.is_some());
    };
    tx.execute(
        "DELETE FROM waits WHERE agent_id=?1 AND child_id=?2",
        params![parent, child],
    )?;
    let result = task_result(tx, child, epoch, attempt)?.context("missing terminal result")?;
    if kind == "await" {
        result_call(tx, &parent, &call_id, &result)?;
        wake_parent(tx, &parent)?;
    } else {
        let value: Value = serde_json::from_str(&result)?;
        message(
            tx,
            &parent,
            "user",
            &format!(
                "Delegated child {child}: {status}. {}",
                value["text"].as_str().unwrap_or("")
            ),
        )?;
        let remaining: i64 = tx.query_row(
            "SELECT count(*) FROM waits WHERE agent_id=?1 AND kind='batch'",
            [&parent],
            |r| r.get(0),
        )?;
        if remaining == 0 {
            wake_parent(tx, &parent)?;
        }
    }
    event(
        tx,
        &parent,
        "child_wait_delivered",
        json!({"child_id":child,"call_id":call_id,"status":status,"task_epoch":epoch,"task_attempt":attempt}),
    )?;
    Ok(true)
}

/// Bound the complete JSON notice, including escaped output and exact provenance.
/// The worker transcript and immutable bounded task_result remain separate evidence.
fn terminal_notice(mut notice: Value, text: &str) -> Result<String> {
    const OMITTED: &str = "\n[worker output omitted; inspect worker transcript]";
    let excerpt: String = text.chars().take(2048).collect();
    notice["text"] = json!(excerpt);
    let complete = notice.to_string();
    let limit = crate::provider::MAX_ORDINARY_MESSAGE_BYTES;
    if excerpt.len() == text.len() && complete.len() <= limit {
        return Ok(complete);
    }
    notice["text"] = json!(OMITTED);
    let fixed = notice.to_string().len();
    ensure!(
        fixed <= limit,
        "terminal notice provenance exceeds message budget"
    );
    let mut available = limit - fixed;
    let mut prefix = String::new();
    for ch in excerpt.chars() {
        // JSON string escaping is additive per Unicode scalar; include escape
        // bytes, not just raw UTF-8 bytes or character count.
        let encoded = serde_json::to_string(&ch.to_string())?.len() - 2;
        if encoded > available {
            break;
        }
        available -= encoded;
        prefix.push(ch);
    }
    notice["text"] = json!(format!("{prefix}{OMITTED}"));
    let complete = notice.to_string();
    ensure!(
        complete.len() <= limit,
        "terminal notice exceeds message budget"
    );
    Ok(complete)
}

fn task_result(
    tx: &Transaction<'_>,
    child: &str,
    epoch: i64,
    attempt: i64,
) -> Result<Option<String>> {
    let row: Option<(Option<String>,i64,String,String)> = tx.query_row(
        "SELECT run_id,generation,status,text FROM task_results WHERE agent_id=?1 AND task_epoch=?2 AND task_attempt=?3",
        params![child,epoch,attempt], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    ).optional()?;
    Ok(row.map(|(run,generation,status,text)| json!({"child_id":child,"task_epoch":epoch,"task_attempt":attempt,"run_id":run,"generation":generation,"status":status,"text":text}).to_string()))
}

fn wake_parent(tx: &Transaction<'_>, parent: &str) -> Result<()> {
    if tx.execute("UPDATE agents SET state='ready' WHERE id=?1 AND state IN ('waiting_child','waiting_input')", [parent])? == 1 {
        flush_deferred(tx, parent)?;
    }
    Ok(())
}

/// Append queued input after the response/tool result it could not influence.
/// The pending mailbox is durable immediately; projection is ordered at the next boundary.
pub(super) fn flush_deferred(tx: &Transaction<'_>, agent: &str) -> Result<()> {
    let queued: Vec<(i64, String)> = {
        let mut stmt = tx.prepare("SELECT id,content FROM mail WHERE target_id=?1 AND status='pending' AND deferred_message=1 ORDER BY id")?;
        stmt.query_map([agent], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (id, text) in queued {
        message(tx, agent, "user", &text)?;
        tx.execute("UPDATE mail SET deferred_message=0 WHERE id=?1", [id])?;
    }
    Ok(())
}
fn result_call(tx: &Transaction<'_>, agent: &str, call: &str, result: &str) -> Result<()> {
    // All producers converge here: task/model replies, message receipts, immediate
    // and deferred awaits, and owner answers. Persist the same bounded value that
    // is projected/replayed; immutable task_results and source input stay separate.
    let result = super::control_result::encode(call, serde_json::from_str(result)?)?;
    let updated = tx.execute(
        "UPDATE control_calls SET result=?3 WHERE agent_id=?1 AND call_id=?2 AND result IS NULL",
        params![agent, call, result],
    )?;
    ensure!(updated == 1, "control result already delivered or missing");
    message(
        tx,
        agent,
        "tool_result",
        &json!({"call_id":call,"text":result}).to_string(),
    )?;
    Ok(())
}

/// Process a single committed provider proposal as a host DB operation. The caller is derived
/// exclusively from the started invocation's run; neither `Work` nor JSON fields confer authority.
pub(super) fn dispatch(
    tx: &Transaction<'_>,
    actor: &Agent,
    run: &str,
    call: &ProposedToolCall,
    task_dispatch: Option<&crate::tasks::TaskDispatch>,
) -> Result<()> {
    let prior: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT name,arguments,result FROM control_calls WHERE agent_id=?1 AND call_id=?2",
            params![actor.id, call.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    ensure!(prior.is_none(), "call_id_reused");
    let epoch: i64 = tx.query_row(
        "SELECT task_epoch FROM agents WHERE id=?1",
        [&actor.id],
        |r| r.get(0),
    )?;
    // Count provider rounds, not unique operation IDs: replaying an already-resolved
    // receipt must not give a model an unbounded sequence of billed continuations.
    let rounds = control_rounds(tx, &actor.id, epoch)? - 1; // includes this response
    let limit: i64 = tx.query_row(
        "SELECT max_tool_rounds FROM root_policy WHERE root_id=?1",
        [&actor.root_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO control_calls(agent_id,call_id,run_id,name,arguments,task_epoch) VALUES (?1,?2,?3,?4,?5,?6)",
        params![actor.id, call.id, run, call.name, call.arguments_json,epoch],
    )?;
    if rounds >= limit {
        result_call(
            tx,
            &actor.id,
            &call.id,
            &json!({"error":"tool_round_limit"}).to_string(),
        )?;
        tx.execute(
            "UPDATE agents SET state='needs_attention' WHERE id=?1",
            [&actor.id],
        )?;
        event(
            tx,
            &actor.id,
            "control_denied",
            json!({"operation":call.name,"reason":"tool_round_limit"}),
        )?;
        return Ok(());
    }
    // An invalid proposal is a tool result, but its attempted writes must not survive.
    // Infrastructure failures are NOT model denials: abort the enclosing transaction.
    tx.execute_batch("SAVEPOINT control_apply")?;
    let action = if crate::tasks::is_task_control(&call.name) {
        match task_dispatch {
            Some(dispatch) => super::tasks::apply(tx, actor, call, dispatch),
            None => Err(anyhow::anyhow!("route_denied")),
        }
    } else {
        apply(tx, actor, call, task_dispatch.is_some())
    };
    if action.is_err() {
        tx.execute_batch("ROLLBACK TO control_apply")?;
    }
    tx.execute_batch("RELEASE control_apply")?;
    match action {
        Ok(Some(value)) => result_call(tx, &actor.id, &call.id, &value)?,
        Ok(None) => {} // durable wait, filled by terminal child transition or owner input
        Err(error) => {
            if error.chain().any(|cause| cause.is::<rusqlite::Error>()) {
                return Err(error);
            }
            let reason = error.to_string();
            // Only allowlisted reason codes; never audit arguments or secret/prompt content.
            let code = if [
                "spawn_denied",
                "route_denied",
                "child_required",
                "child_limit",
                "agent_limit",
                "depth_limit",
                "mail_limit",
                "wait_conflict",
                "invalid_arguments",
                "target_cancelled",
            ]
            .contains(&reason.as_str())
            {
                reason.as_str()
            } else {
                "invalid_arguments"
            };
            result_call(tx, &actor.id, &call.id, &json!({"error":code}).to_string())?;
            event(
                tx,
                &actor.id,
                "control_denied",
                json!({"operation":call.name,"reason":code}),
            )?;
        }
    }
    Ok(())
}
fn argument(value: &str) -> Result<&str> {
    ensure!(
        !value.is_empty() && value.len() <= 65536 && !value.contains('\0'),
        "invalid_arguments"
    );
    Ok(value)
}

fn validate_request_input_question(question: &str) -> Result<()> {
    argument(question)?;
    ensure!(question.len() <= 4096, "invalid_arguments");
    Ok(())
}

fn validated_request_input_question(call: &ProposedToolCall) -> Option<String> {
    if call.name != "request_input" {
        return None;
    }
    let crate::client::ModelControl::RequestInput { question } =
        crate::client::ModelControl::from_proposal(call).ok()?
    else {
        return None;
    };
    validate_request_input_question(&question).ok()?;
    Some(question)
}

/// Missing model-supplied identities are data errors. Preserve real SQLite
/// failures rather than either crashing the supervisor on NoRows or swallowing I/O.
pub(super) fn model_agent(tx: &Transaction<'_>, id: &str, code: &str) -> Result<Agent> {
    tx.query_row(
        "SELECT id,parent_id,root_id,name,state,generation FROM agents WHERE id=?1",
        [id],
        agent_row,
    )
    .optional()?
    .with_context(|| code.to_owned())
}

fn apply(
    tx: &Transaction<'_>,
    actor: &Agent,
    call: &ProposedToolCall,
    native: bool,
) -> Result<Option<String>> {
    use crate::client::ModelControl;
    let control = ModelControl::from_proposal(call).context("invalid_arguments")?;
    match control {
        ModelControl::SpawnAgent { name, prompt } => {
            ensure!(!native, "spawn_denied");
            let allowed: bool = tx.query_row(
                "SELECT can_spawn=1 AND remaining_spawns>0 FROM agent_grants WHERE agent_id=?1",
                [&actor.id],
                |r| r.get(0),
            )?;
            ensure!(allowed, "spawn_denied");
            let name = argument(&name)?;
            let prompt = argument(&prompt)?;
            bounded(name, 256, "invalid_arguments")?;
            ensure!(prompt.len() <= 4096, "invalid_arguments");
            let depth: i64 =
                tx.query_row("SELECT depth FROM agents WHERE id=?1", [&actor.id], |r| {
                    r.get(0)
                })?;
            check_spawn_quota(tx, actor, depth)?;
            let id = Uuid::new_v4().to_string();
            tx.execute("INSERT INTO agents(id,parent_id,root_id,name,state,depth,task_epoch) VALUES (?1,?2,?3,?4,'ready',?5,1)",params![id,actor.id,actor.root_id,name,depth+1])?;
            tx.execute("INSERT INTO agent_grants(agent_id) VALUES (?1)", [&id])?;
            tx.execute(
                "UPDATE agent_grants SET remaining_spawns=remaining_spawns-1 WHERE agent_id=?1",
                [&actor.id],
            )?;
            insert_mail(tx, &id, Some(&actor.id), "prompt", prompt, true)?;
            message(tx, &id, "user", prompt)?;
            event(
                tx,
                &id,
                "delegated",
                json!({"parent_id":actor.id,"call_id":call.id}),
            )?;
            Ok(Some(
                json!({"child_id":id,"task_epoch":1,"task_attempt":1,"status":"accepted"})
                    .to_string(),
            ))
        }
        ModelControl::AwaitAgent {
            child_id,
            task_epoch,
            task_attempt,
        } => {
            let child = argument(&child_id)?;
            let target = model_agent(tx, child, "child_required")?;
            ensure!(
                target.parent_id.as_deref() == Some(&actor.id)
                    && super::conversation::same_branch(tx, &actor.id, &target.id)?,
                "child_required"
            );
            let pending: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM waits WHERE agent_id=?1)",
                [&actor.id],
                |r| r.get(0),
            )?;
            ensure!(!pending, "wait_conflict");
            let (current_epoch, current_attempt): (i64, i64) = tx.query_row(
                "SELECT task_epoch,task_attempt FROM agents WHERE id=?1",
                [child],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let named = task_epoch.is_some() || task_attempt.is_some();
            let (epoch, attempt) = if named {
                let epoch = task_epoch.context("invalid_arguments")?;
                let attempt = task_attempt.context("invalid_arguments")?;
                ensure!(epoch > 0 && attempt > 0, "invalid_arguments");
                (epoch, attempt)
            } else {
                (current_epoch, current_attempt)
            };
            if epoch == 0 {
                return Ok(Some(
                    json!({"child_id":child,"status":"unavailable_legacy_outcome","text":""})
                        .to_string(),
                ));
            }
            if let Some(result) = task_result(tx, child, epoch, attempt)? {
                return Ok(Some(result));
            }
            // Never park on a task that cannot still produce a result. In particular,
            // old schema-3 work has no provable task identity, and old attempts never
            // become the current attempt again.
            if (epoch, attempt) != (current_epoch, current_attempt)
                || matches!(
                    target.state,
                    AgentState::Idle | AgentState::Cancelled | AgentState::NeedsAttention
                )
            {
                return Ok(Some(json!({"child_id":child,"task_epoch":epoch,"task_attempt":attempt,"status":"unavailable_outcome","text":""}).to_string()));
            }
            if native && actor.parent_id.is_none() {
                return Ok(Some(json!({"child_id":child,"task_epoch":epoch,"task_attempt":attempt,"status":"pending","guidance":"Foreground remains available; inspect task_status or wait for ordered completion mail."}).to_string()));
            }
            tx.execute(
                "INSERT INTO waits(agent_id,child_id,child_epoch,child_attempt,call_id,kind) VALUES (?1,?2,?3,?4,?5,'await')",
                params![actor.id, child, epoch, attempt, call.id],
            )?;
            tx.execute(
                "UPDATE agents SET state='waiting_child' WHERE id=?1",
                [&actor.id],
            )?;
            Ok(None)
        }
        ModelControl::MessageAgent { target_id, text } => {
            let target = model_agent(tx, argument(&target_id)?, "route_denied")?;
            let sibling: bool = tx.query_row(
                "SELECT can_message_sibling FROM agent_grants WHERE agent_id=?1",
                [&actor.id],
                |r| r.get(0),
            )?;
            ensure!(
                target.root_id == actor.root_id
                    && super::conversation::same_branch(tx, &actor.id, &target.id)?
                    && ((native && target.id != actor.id)
                        || target.parent_id.as_deref() == Some(&actor.id)
                        || actor.parent_id.as_deref() == Some(&target.id)
                        || (sibling
                            && actor.parent_id.is_some()
                            && actor.parent_id == target.parent_id
                            && target.id != actor.id)),
                "route_denied"
            );
            ensure!(target.state != AgentState::Cancelled, "target_cancelled");
            let text = argument(&text)?;
            ensure!(text.len() <= 4096, "invalid_arguments");
            inbound(tx, &target.id, Some(&actor.id), text, "agent_message")?;
            Ok(Some(
                json!({"status":"accepted","target_id":target.id}).to_string(),
            ))
        }
        ModelControl::RequestInput { question } => {
            validate_request_input_question(&question)?;
            ensure!(
                !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM waits WHERE agent_id=?1)",
                    [&actor.id],
                    |r| r.get::<_, bool>(0)
                )?,
                "wait_conflict"
            );
            tx.execute(
                "INSERT INTO waits(agent_id,call_id,kind) VALUES (?1,?2,'input')",
                params![actor.id, call.id],
            )?;
            tx.execute(
                "UPDATE agents SET state='waiting_input' WHERE id=?1",
                [&actor.id],
            )?;
            event(tx, &actor.id, "waiting_input", json!({"call_id":call.id}))?;
            Ok(None)
        }
    }
}

pub(super) fn owner_input(tx: &Transaction<'_>, target: &str, text: &str) -> Result<bool> {
    let wait: Option<String> = tx
        .query_row(
            "SELECT call_id FROM waits WHERE agent_id=?1 AND kind='input'",
            [target],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(call) = wait {
        ensure!(text.len() <= 4096, "input_limit");
        tx.execute("DELETE FROM waits WHERE agent_id=?1", [target])?;
        let result = json!({"status":"answered","text":text});
        let excerpted = !super::control_result::fits(&call, &result)?;
        result_call(tx, target, &call, &result.to_string())?;
        wake_parent(tx, target)?;
        if excerpted {
            // Retain the complete answer with owner provenance when the wire
            // needs an excerpt. Older queued input must follow the pair first;
            // wake_parent flushes it before this newly arrived answer copy.
            insert_mail(tx, target, None, "input_answer", text, false)?;
            project_inbound(tx, target, text)?;
        }
        event(tx, target, "input_answered", json!({"call_id":call}))?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn is_control(name: &str) -> bool {
    crate::tasks::is_task_control(name)
        || matches!(
            name,
            "spawn_agent" | "await_agent" | "message_agent" | "request_input"
        )
}

fn control_rounds(tx: &Transaction<'_>, agent: &str, epoch: i64) -> Result<i64> {
    Ok(tx.query_row(
        "SELECT count(*) FROM provider_turns p JOIN invocations i ON i.id=p.invocation_id
         JOIN runs r ON r.id=i.run_id WHERE r.agent_id=?1 AND r.task_epoch=?2
         AND json_array_length(json_extract(p.response,'$.tool_calls'))>0",
        params![agent, epoch],
        |r| r.get(0),
    )?)
}

pub(super) fn commit_calls(
    tx: &Transaction<'_>,
    actor: &Agent,
    run: &str,
    response: &ProviderResponse,
    task_dispatch: Option<&crate::tasks::TaskDispatch>,
) -> Result<()> {
    ensure!(
        response.tool_calls.len() == 1,
        "only one control call per round"
    );
    let call = &response.tool_calls[0];
    ensure!(is_control(&call.name), "unknown tool proposal");
    // IDs are per-agent across *all* tool families. Reject before projecting
    // a question or dispatching any control side effect.
    let native_used: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM native_calls WHERE agent_id=?1 AND call_id=?2 UNION SELECT 1 FROM approval_calls WHERE agent_id=?1 AND call_id=?2)",
        params![actor.id, call.id],
        |r| r.get(0),
    )?;
    if native_used {
        tx.execute(
            "UPDATE agents SET state='needs_attention' WHERE id=?1",
            [&actor.id],
        )?;
        tx.execute("UPDATE runs SET state='completed' WHERE id=?1", [run])?;
        event(
            tx,
            &actor.id,
            "control_denied",
            json!({"operation":call.name,"reason":"call_id_reused"}),
        )?;
        terminal_task(tx, &actor.id, Some(run), "", "error")?;
        return Ok(());
    }
    if let Some(question) = validated_request_input_question(call) {
        message(tx, &actor.id, "assistant", &question)?;
    }
    let prior: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT name,arguments,result FROM control_calls WHERE agent_id=?1 AND call_id=?2",
            params![actor.id, call.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    match prior {
        Some((name, arguments, Some(result)))
            if name == call.name && arguments == call.arguments_json =>
        {
            // A repeated identity with the same operation is an idempotent receipt.
            // Pair each visible call with a result, but never dispatch its effect again.
            let result = super::control_result::encode(&call.id, serde_json::from_str(&result)?)?;
            message(
                tx,
                &actor.id,
                "assistant_calls",
                &serde_json::to_string(response)?,
            )?;
            message(
                tx,
                &actor.id,
                "tool_result",
                &json!({"call_id":call.id,"text":result}).to_string(),
            )?;
            let (epoch, limit): (i64, i64) = tx.query_row(
                "SELECT a.task_epoch,p.max_tool_rounds FROM agents a JOIN root_policy p ON p.root_id=a.root_id WHERE a.id=?1",
                [&actor.id], |r| Ok((r.get(0)?,r.get(1)?)),
            )?;
            if control_rounds(tx, &actor.id, epoch)? > limit {
                tx.execute(
                    "UPDATE agents SET state='needs_attention' WHERE id=?1",
                    [&actor.id],
                )?;
                event(
                    tx,
                    &actor.id,
                    "control_denied",
                    json!({"operation":call.name,"reason":"tool_round_limit"}),
                )?;
            }
        }
        Some(_) => {
            // A changed or unresolved identity must not leave an orphan tool call in
            // projected history. The operator must inspect before retrying.
            tx.execute(
                "UPDATE agents SET state='needs_attention' WHERE id=?1",
                [&actor.id],
            )?;
            event(
                tx,
                &actor.id,
                "control_denied",
                json!({"operation":call.name,"reason":"call_id_reused"}),
            )?;
        }
        None => {
            message(
                tx,
                &actor.id,
                "assistant_calls",
                &serde_json::to_string(response)?,
            )?;
            dispatch(tx, actor, run, call, task_dispatch)?;
        }
    }
    tx.execute("UPDATE runs SET state='completed' WHERE id=?1", [run])?;
    tx.execute(
        "UPDATE mail SET status='consumed' WHERE target_id=?1 AND status='claimed' AND run_id=?2",
        params![actor.id, run],
    )?;
    tx.execute("UPDATE agents SET active_run=NULL, state=CASE WHEN state='running' THEN 'ready' ELSE state END WHERE id=?1",[&actor.id])?;
    if tx.query_row(
        "SELECT state='needs_attention' FROM agents WHERE id=?1",
        [&actor.id],
        |r| r.get::<_, bool>(0),
    )? {
        terminal_task(tx, &actor.id, Some(run), "", "error")?;
    }
    event(
        tx,
        &actor.id,
        "control_dispatched",
        json!({"run_id":run,"call_id":call.id,"operation":call.name}),
    )?;
    Ok(())
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    #[test]
    fn serialized_terminal_notice_preserves_exact_metadata_and_unicode_boundaries() {
        let metadata = json!({"child_id":"quoted-\"-id","assignment":{"origin":{"run_id":"\\\\origin"}},"status":"completed"});
        for text in [
            "short".into(),
            "界".repeat(2048),
            "界".repeat(2049),
            "\u{1}".repeat(2048),
        ] {
            let encoded = terminal_notice(metadata.clone(), &text).unwrap();
            assert!(encoded.len() <= crate::provider::MAX_ORDINARY_MESSAGE_BYTES);
            let mut decoded: Value = serde_json::from_str(&encoded).unwrap();
            let excerpt = decoded.as_object_mut().unwrap().remove("text").unwrap();
            assert_eq!(decoded, metadata);
            let excerpt = excerpt.as_str().unwrap();
            if let Some(prefix) =
                excerpt.strip_suffix("\n[worker output omitted; inspect worker transcript]")
            {
                assert!(text.starts_with(prefix));
                assert!(prefix.chars().count() <= 2048);
                assert!(prefix.len() < text.len());
            } else {
                assert_eq!(excerpt, text);
            }
            assert_eq!(terminal_notice(metadata.clone(), &text).unwrap(), encoded);
        }
    }
}
