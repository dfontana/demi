//! Receipt-based ordinary-native delegation. Uses existing agents/runs/call pairs.
#[cfg(test)]
mod tests;

use super::*;
use crate::{
    native_policy::{NativePolicy, NativeRole},
    provider::{ProposedToolCall, ToolDefinition},
    tasks::{CapacityRequest, TaskDispatch, TaskModel, TaskRecord, WorkerLimits},
};

pub(super) fn init(db: &rusqlite::Connection) -> Result<()> {
    // Execution-assignment storage generation 2. Never reconstruct old cwd from
    // the reopening process or reinterpret old task/grant rows as authorization.
    let old_tasks: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='task_assignments') AND NOT EXISTS(SELECT 1 FROM sqlite_master WHERE name='task_executions')", [], |r| r.get(0))?;
    ensure!(
        !old_tasks,
        "unsupported task execution storage; use new disposable state (no files were deleted)"
    );
    db.execute_batch("CREATE TABLE IF NOT EXISTS task_assignments(
        agent_id TEXT NOT NULL REFERENCES agents(id), task_epoch INTEGER NOT NULL,
        role TEXT NOT NULL, model TEXT NOT NULL, assigned_by TEXT NOT NULL REFERENCES agents(id),
        call_id TEXT NOT NULL, origin TEXT NOT NULL, PRIMARY KEY(agent_id,task_epoch));
        CREATE TABLE IF NOT EXISTS task_executions(
            agent_id TEXT NOT NULL REFERENCES agents(id), task_epoch INTEGER NOT NULL,
            execution TEXT NOT NULL, PRIMARY KEY(agent_id,task_epoch));
        CREATE TABLE IF NOT EXISTS native_run_contexts(
            run_id TEXT PRIMARY KEY REFERENCES runs(id), context TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS task_input_targets(root_id TEXT PRIMARY KEY REFERENCES agents(id),
            agent_id TEXT NOT NULL REFERENCES agents(id));
        CREATE TEMP TABLE session_worker_limits(root_id TEXT PRIMARY KEY, concurrent INTEGER NOT NULL, fanout INTEGER NOT NULL);
        CREATE TEMP TABLE capacity_requests(id INTEGER PRIMARY KEY, root_id TEXT NOT NULL,
            concurrent INTEGER NOT NULL, fanout INTEGER NOT NULL, decision TEXT NOT NULL DEFAULT 'pending',
            UNIQUE(root_id,concurrent,fanout));
        CREATE TEMP TABLE capacity_requestors(request_id INTEGER NOT NULL, agent_id TEXT NOT NULL,
            origin TEXT NOT NULL, call_id TEXT NOT NULL, PRIMARY KEY(request_id,agent_id));
        CREATE TEMP TABLE explicit_worker_models(root_id TEXT NOT NULL, provider TEXT NOT NULL, model TEXT NOT NULL,
            PRIMARY KEY(root_id,provider,model));")?;
    db.prepare("SELECT origin FROM task_assignments LIMIT 0")
        .context("unsupported task storage; use new disposable state (no files were deleted)")?;
    Ok(())
}

pub(super) fn limits(db: &rusqlite::Connection, root: &str) -> Result<Option<WorkerLimits>> {
    Ok(db
        .query_row(
            "SELECT concurrent,fanout FROM session_worker_limits WHERE root_id=?1",
            [root],
            |r| {
                Ok(WorkerLimits {
                    concurrent: r.get(0)?,
                    fanout: r.get(1)?,
                })
            },
        )
        .optional()?)
}

pub(super) fn tools() -> Vec<ToolDefinition> {
    let assignment = r#"{"type":"object","properties":{"name":{"type":"string"},"prompt":{"type":"string"},"worker_id":{"type":"string"},"working_directory":{"type":"string"},"model":{"type":"object","properties":{"cheap":{"type":"boolean"},"model":{"type":"string"},"thinking":{"type":"string"},"minimum_context_window":{"type":"integer"}},"additionalProperties":false}},"required":["name","prompt"],"additionalProperties":false}"#;
    vec![
        ToolDefinition {
            name: "delegate_task".into(),
            description: "Assign a batch to new workers or reuse idle direct children. Returns durable receipts immediately, NOT completion. Reuse retains model, role, and directory. working_directory is resolved against the assigning task; omission inherits its directory for new workers and retains the prior directory on reuse. Directories are ordinary user authority, not sandboxes. Ordinary new workers use default/cheap unless the user authorized another eligible model. Fanout counts assignments in this call; waiting/queued records use no active slots. Capacity denial is recoverable: reduce or serialize work; do not repeatedly ask for the same expansion.".into(),
            parameters_json: format!(r#"{{"type":"object","properties":{{"tasks":{{"type":"array","minItems":1,"maxItems":32,"items":{assignment}}}}},"required":["tasks"],"additionalProperties":false}}"#),
        },
        ToolDefinition {
            name: "consult_advisor".into(),
            description: "Ask an advisor; returns a receipt immediately. Available to any agent; any eligible pool model may be selected without an escalation prompt. Advisors have ALL ordinary tools, with a read-only INSTRUCTION, not enforced isolation. Counts toward worker/fanout limits.".into(),
            parameters_json: assignment.into(),
        },
        ToolDefinition {
            name: "task_models".into(),
            description: "List actual eligible models, context metadata, supported thinking, and session default/cheap presets. Paginated; follow next_offset. Advisors may select any eligible model; ordinary new assignments use default/cheap unless the user explicitly authorized another. This is not measured quality, price, or a dollar budget.".into(),
            parameters_json: r#"{"type":"object","properties":{"offset":{"type":"integer","minimum":0,"maximum":256}},"additionalProperties":false}"#.into(),
        },
        ToolDefinition {
            name: "task_status".into(),
            description: "Inspect task state, pinned model/directory, assignment provenance, and terminal results without waiting. Query a worker and exact task_epoch/task_attempt for older results. Lists are bounded; follow next_offset. Completion mail is ordered and nontriggering. Foreground awaits return pending rather than parking.".into(),
            parameters_json: r#"{"type":"object","properties":{"worker_id":{"type":"string"},"task_epoch":{"type":"integer","minimum":1},"task_attempt":{"type":"integer","minimum":1},"offset":{"type":"integer","minimum":0,"maximum":256}},"additionalProperties":false}"#.into(),
        },
    ]
}

fn check_policy(store: &Store, policy: &NativePolicy) -> Result<()> {
    ensure!(
        Arc::ptr_eq(&store.identity, &policy.identity),
        "wrong_store_policy"
    );
    Ok(())
}

impl Store {
    /// Host-only startup configuration; finite increases use resolve_capacity.
    pub async fn configure_worker_limits(
        &self,
        policy: &NativePolicy,
        value: WorkerLimits,
    ) -> Result<()> {
        check_policy(self, policy)?;
        value.validate()?;
        let root = policy.root.clone();
        self.db.call_raw(move |db| -> Result<()> {
            db.execute("INSERT INTO session_worker_limits(root_id,concurrent,fanout) VALUES (?1,?2,?3) ON CONFLICT(root_id) DO UPDATE SET concurrent=?2,fanout=?3", params![root,value.concurrent,value.fanout])?;
            Ok(())
        }).await?
    }

    pub async fn worker_limits(&self, policy: &NativePolicy) -> Result<WorkerLimits> {
        check_policy(self, policy)?;
        let root = policy.root.clone();
        self.db
            .call_raw(move |db| limits(db, &root)?.context("worker limits unavailable"))
            .await?
    }

    pub async fn capacity_requests(&self, policy: &NativePolicy) -> Result<Vec<CapacityRequest>> {
        check_policy(self, policy)?;
        let root = policy.root.clone();
        self.db.call_raw(move |db| -> Result<_> {
            let current = limits(db, &root)?.context("worker limits unavailable")?;
            let mut stmt = db.prepare("SELECT id,concurrent,fanout,decision FROM capacity_requests WHERE root_id=?1 ORDER BY id")?;
            Ok(stmt.query_map([root], |r| Ok(CapacityRequest {
                id: r.get(0)?,
                requested: WorkerLimits { concurrent: r.get(1)?, fanout: r.get(2)? },
                current,
                decision: r.get(3)?,
            }))?.collect::<rusqlite::Result<Vec<_>>>()?)
        }).await?
    }

    /// Only the trusted host/user receives this API, never the model dispatcher.
    /// Permission changes capacity, not intent: no rejected tasks are replayed.
    pub async fn resolve_capacity(
        &self,
        policy: &NativePolicy,
        id: i64,
        permit: bool,
    ) -> Result<()> {
        check_policy(self, policy)?;
        let root = policy.root.clone();
        self.db.call_raw(move |db| -> Result<()> {
            let tx = db.transaction()?;
            let requested = tx.query_row("SELECT concurrent,fanout FROM capacity_requests WHERE id=?1 AND root_id=?2 AND decision='pending'", params![id,root], |r| Ok(WorkerLimits { concurrent: r.get(0)?, fanout: r.get(1)? }))
                .optional()?.context("Capacity request is unavailable or already decided; use /limits to inspect current capacity")?;
            requested.validate()?;
            if permit {
                tx.execute("UPDATE session_worker_limits SET concurrent=max(concurrent,?2),fanout=max(fanout,?3) WHERE root_id=?1", params![root,requested.concurrent,requested.fanout])?;
            }
            let decision = if permit { "permitted" } else { "denied" };
            tx.execute("UPDATE capacity_requests SET decision=?2 WHERE id=?1", params![id,decision])?;
            let actors = {
                let mut stmt = tx.prepare("SELECT agent_id,origin,call_id FROM capacity_requestors WHERE request_id=?1 ORDER BY rowid")?;
                stmt.query_map([id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let current = limits(&tx, &root)?.context("worker limits unavailable")?;
            for (actor, origin, call) in actors {
                let origin: crate::native_policy::NativeTaskContext = serde_json::from_str(&origin)?;
                let text = json!({"capacity_request":id,"decision":decision,"limits":current,"origin":origin,"call_id":call,"guidance":"No tasks were automatically replayed. Reduce fanout or submit a new assignment when capacity permits."}).to_string();
                let agent = get_agent(&tx,&actor)?;
                if agent.state != AgentState::Cancelled {
                    let (epoch,attempt):(i64,i64)=tx.query_row("SELECT task_epoch,task_attempt FROM agents WHERE id=?1",[&actor],|r|Ok((r.get(0)?,r.get(1)?)))?;
                    if (epoch,attempt,agent.generation)==(origin.task_epoch,origin.task_attempt,origin.generation) {
                        // Explicit user decision wakes a follow-up, not the rejected
                        // effect. Only the model may issue a fresh assignment.
                        inbound(&tx,&actor,None,&text,"capacity_decision")?;
                    } else {
                        // A late decision cannot activate/retarget a reused task.
                        insert_mail(&tx,&actor,None,"capacity_decision",&text,false)?;
                        project_inbound(&tx,&actor,&text)?;
                    }
                }
            }
            event(&tx, &root, "capacity_decided", json!({"request_id":id,"decision":decision,"limits":current}))?;
            tx.commit()?;
            Ok(())
        }).await?
    }

    /// Explicit user permission for ordinary assignments; advisors do not need it.
    pub async fn authorize_worker_model(
        &self,
        policy: &NativePolicy,
        model: crate::ProviderSelection,
    ) -> Result<()> {
        check_policy(self, policy)?;
        bounded(&model.provider, 128, "provider")?;
        bounded(&model.model, 128, "model")?;
        let root = policy.root.clone();
        self.db
            .call_raw(move |db| -> Result<()> {
                db.execute(
                    "INSERT OR IGNORE INTO explicit_worker_models VALUES (?1,?2,?3)",
                    params![root, model.provider, model.model],
                )?;
                Ok(())
            })
            .await?
    }

    /// Navigation persists the viewed input target, never activates execution.
    pub async fn set_task_input_target(&self, policy: &NativePolicy, agent: &str) -> Result<()> {
        check_policy(self, policy)?;
        let root = policy.root.clone();
        let agent = agent.to_owned();
        self.db.call_raw(move |db| -> Result<()> {
            ensure!(get_agent(db, &agent)?.root_id == root, "input target is outside this conversation");
            ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM agent_branches b JOIN conversation_sessions s ON s.branch_id=b.branch_id WHERE b.agent_id=?1 AND s.root_id=?2)",params![agent,root],|r|r.get::<_,bool>(0))?,"history is not an input target");
            db.execute("INSERT INTO task_input_targets VALUES (?1,?2) ON CONFLICT(root_id) DO UPDATE SET agent_id=?2", params![root,agent])?;
            Ok(())
        }).await?
    }

    pub async fn task_input_target(&self, policy: &NativePolicy) -> Result<String> {
        check_policy(self, policy)?;
        let root = policy.root.clone();
        self.db.call_raw(move |db| -> Result<_> {
            Ok(db.query_row("SELECT t.agent_id FROM task_input_targets t JOIN agents a ON a.id=t.agent_id JOIN agent_branches b ON b.agent_id=a.id JOIN conversation_sessions s ON s.root_id=t.root_id AND s.branch_id=b.branch_id WHERE t.root_id=?1 AND a.root_id=?1", [&root], |r| r.get(0)).optional()?.unwrap_or(db.query_row("SELECT b.foreground_id FROM conversation_branches b JOIN conversation_sessions s ON s.branch_id=b.id WHERE s.root_id=?1",[&root],|r|r.get(0))?))
        }).await?
    }

    pub async fn task_record(&self, agent: &str) -> Result<Option<TaskRecord>> {
        let agent = agent.to_owned();
        self.db.call_raw(move |db| record(db, &agent)).await?
    }

    /// Frozen identity of an active provider/tool turn, for honest frontend
    /// status when the session default has changed during an in-flight request.
    pub async fn active_provider_model(
        &self,
        agent: &str,
    ) -> Result<Option<crate::ProviderSelection>> {
        let agent = agent.to_owned();
        self.db.call_raw(move |db| -> Result<_> {
            Ok(db.query_row("SELECT p.provider,p.model FROM agents a JOIN invocations i ON i.run_id=a.active_run JOIN provider_turns p ON p.invocation_id=i.id WHERE a.id=?1 ORDER BY i.seq DESC LIMIT 1", [agent], |r| Ok(crate::ProviderSelection { provider: r.get(0)?, model: r.get(1)? })).optional()?)
        }).await?
    }

    pub async fn task_model_for_work(&self, work: &Work) -> Result<Option<TaskModel>> {
        let run = work.run_id.clone();
        self.db.call_raw(move |db| -> Result<_> {
            let text: Option<String> = db.query_row("SELECT a.model FROM task_assignments a JOIN runs r ON r.agent_id=a.agent_id AND r.task_epoch=a.task_epoch WHERE r.id=?1", [run], |r| r.get(0)).optional()?;
            text.map(|s| serde_json::from_str(&s).map_err(Into::into)).transpose()
        }).await?
    }
}

pub(super) fn execution_at(
    db: &rusqlite::Connection,
    agent: &str,
    epoch: i64,
) -> Result<Option<crate::tasks::TaskExecution>> {
    let text: Option<String> = db
        .query_row(
            "SELECT execution FROM task_executions WHERE agent_id=?1 AND task_epoch=?2",
            params![agent, epoch],
            |r| r.get(0),
        )
        .optional()?;
    text.map(|s| {
        let execution: crate::tasks::TaskExecution = serde_json::from_str(&s)?;
        execution.validate()?;
        Ok(execution)
    })
    .transpose()
}

pub(super) fn record(db: &rusqlite::Connection, agent: &str) -> Result<Option<TaskRecord>> {
    let identity: Option<(i64, i64)> = db
        .query_row(
            "SELECT task_epoch,task_attempt FROM agents WHERE id=?1",
            [agent],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match identity {
        Some((epoch, attempt)) => record_at(db, agent, epoch, attempt),
        None => Ok(None),
    }
}

pub(super) fn record_at(
    db: &rusqlite::Connection,
    agent: &str,
    epoch: i64,
    attempt: i64,
) -> Result<Option<TaskRecord>> {
    let row: Option<(String, String, String, String, String)> = db.query_row("SELECT role,model,assigned_by,call_id,origin FROM task_assignments WHERE agent_id=?1 AND task_epoch=?2", params![agent,epoch], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
    row.map(|(role, model, assigned_by, call_id, origin)| {
        Ok(TaskRecord {
            agent_id: agent.into(),
            branch_id: super::conversation::branch(db, agent)?.context("missing task branch")?,
            task_epoch: epoch,
            task_attempt: attempt,
            role: serde_json::from_str(&role)?,
            model: serde_json::from_str(&model)?,
            execution: execution_at(db, agent, epoch)?
                .context("missing task execution assignment")?,
            managed_workspace_id: db.query_row("SELECT workspace_id FROM task_managed_workspaces WHERE agent_id=?1 AND task_epoch=?2", params![agent,epoch], |r| r.get(0)).optional()?,
            assigned_by,
            call_id,
            origin: serde_json::from_str(&origin)?,
        })
    })
    .transpose()
}

// Use the same complete wire budget as result delivery (including delayed waits).
// Product metadata is bounded independently; lists page before adding another item.
fn result_fits(call: &ProposedToolCall, result: &Value) -> Result<bool> {
    super::control_result::fits(&call.id, result)
}

fn status(tx: &Transaction<'_>, actor: &Agent, call: &ProposedToolCall) -> Result<String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Query {
        worker_id: Option<String>,
        task_epoch: Option<i64>,
        task_attempt: Option<i64>,
        #[serde(default)]
        offset: u32,
    }
    let query: Query = serde_json::from_str(&call.arguments_json)?;
    ensure!(query.offset <= 256, "invalid_arguments");
    ensure!(
        (query.task_epoch.is_none() && query.task_attempt.is_none())
            || (query.worker_id.is_some()
                && query.task_epoch.is_some_and(|v| v > 0)
                && query.task_attempt.is_some_and(|v| v > 0)),
        "invalid_arguments"
    );
    let mut stmt = tx.prepare("SELECT id,state,task_epoch,task_attempt FROM agents WHERE root_id=?1 AND parent_id IS NOT NULL AND id IN (SELECT agent_id FROM agent_branches WHERE branch_id=(SELECT branch_id FROM agent_branches WHERE agent_id=?4)) AND (?2 IS NULL OR id=?2) ORDER BY rowid LIMIT 33 OFFSET ?3")?;
    let rows = stmt
        .query_map(
            params![actor.root_id, query.worker_id, query.offset, actor.id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let current = limits(tx, &actor.root_id)?;
    let mut out = json!({"tasks":[],"limits":current,"next_offset":null});
    for (index, (id, state, current_epoch, current_attempt)) in rows.iter().enumerate() {
        if index == 32 {
            out["next_offset"] = json!(query.offset + index as u32);
            break;
        }
        let epoch = query.task_epoch.unwrap_or(*current_epoch);
        let attempt = query.task_attempt.unwrap_or(*current_attempt);
        let result: Option<(String, String, Option<String>, i64)> = tx.query_row("SELECT status,text,run_id,generation FROM task_results WHERE agent_id=?1 AND task_epoch=?2 AND task_attempt=?3", params![id,epoch,attempt], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
        let known = (epoch,attempt) == (*current_epoch,*current_attempt) || result.is_some() || tx.query_row("SELECT EXISTS(SELECT 1 FROM runs WHERE agent_id=?1 AND task_epoch=?2 AND task_attempt=?3)", params![id,epoch,attempt], |r| r.get::<_,bool>(0))?;
        let assignment = if known {
            record_at(tx, id, epoch, attempt)?
        } else {
            None
        };
        let mut value = json!({"worker_id":id,"agent_state":state,"known_attempt":known,"task_epoch":epoch,"task_attempt":attempt,"assignment":assignment,"result":result.map(|(status,text,run,generation)|json!({"status":status,"text":text,"run_id":run,"generation":generation}))});
        out["tasks"]
            .as_array_mut()
            .expect("array")
            .push(value.clone());
        if !result_fits(call, &out)? {
            out["tasks"].as_array_mut().expect("array").pop();
            if index != 0 {
                out["next_offset"] = json!(query.offset + index as u32);
                break;
            }
            // Even one control-character-heavy outcome can exceed a wire pair.
            value["result"]["text"] = Value::Null;
            value["result"]["text_omitted"] =
                json!("Inspect this worker's transcript for the recorded result");
            out["tasks"].as_array_mut().expect("array").push(value);
            ensure!(result_fits(call, &out)?, "invalid_arguments");
            if rows.len() > 1 {
                out["next_offset"] = json!(query.offset + 1);
            }
            break;
        }
    }
    Ok(out.to_string())
}

pub(super) fn apply(
    tx: &Transaction<'_>,
    actor: &Agent,
    call: &ProposedToolCall,
    dispatch: &TaskDispatch,
) -> Result<Option<String>> {
    ensure!(
        dispatch.run.context.agent_id == actor.id && dispatch.run.context.root_id == actor.root_id,
        "invalid_arguments"
    );
    if call.name == "task_models" {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Query {
            #[serde(default)]
            offset: usize,
        }
        let query: Query = serde_json::from_str(&call.arguments_json)?;
        ensure!(query.offset <= 256, "invalid_arguments");
        let catalog = dispatch.catalog.as_ref().context("invalid_arguments")?;
        let mut out =
            json!({"default":catalog.default,"cheap":catalog.cheap,"models":[],"next_offset":null});
        for (index, model) in catalog.models.iter().enumerate().skip(query.offset) {
            if index - query.offset >= 16 {
                out["next_offset"] = json!(index);
                break;
            }
            out["models"]
                .as_array_mut()
                .expect("array")
                .push(serde_json::to_value(model)?);
            if !result_fits(call, &out)? {
                out["models"].as_array_mut().expect("array").pop();
                ensure!(index > query.offset, "invalid_arguments");
                out["next_offset"] = json!(index);
                break;
            }
        }
        return Ok(Some(out.to_string()));
    }
    if call.name == "task_status" {
        return Ok(Some(status(tx, actor, call)?));
    }
    if super::conversation::draining(tx, &actor.id)? {
        return Ok(Some(json!({"error":"branch_draining","guidance":"No new tasks or delegation while activation waits for admitted attempts."}).to_string()));
    }
    let assignments = crate::tasks::assignments(call)?;
    ensure!(
        assignments.len() == dispatch.models.len()
            && assignments.len() == dispatch.executions.len(),
        "invalid_arguments"
    );
    for model in &dispatch.models {
        if let Err(reason) = model {
            return Ok(Some(
                json!({"error":"model_unavailable","detail":reason}).to_string(),
            ));
        }
    }
    if dispatch.executions.iter().any(Result::is_err) {
        return Ok(Some(json!({"error":"execution_unavailable","guidance":"No tasks accepted. Working directories must be available directories; no launch-directory fallback occurs."}).to_string()));
    }
    for execution in &dispatch.executions {
        let execution = execution.as_ref().expect("validated");
        execution.validate()?;
        if managed_workspace::check_assignment(tx, &actor.root_id, execution).is_err() {
            return Ok(Some(json!({"error":"managed_workspace_unavailable","guidance":"No tasks accepted. Managed workspace must be owned, ready, and free of lifecycle mutations. Inspect jj_workspace_status; do not bypass an uncertain operation."}).to_string()));
        }
    }
    let advisor = call.name == "consult_advisor";
    // Validate the whole batch before any creation. Reuse never retargets busy work.
    let mut reused = std::collections::HashSet::new();
    for ((task, model), execution) in assignments
        .iter()
        .zip(&dispatch.models)
        .zip(&dispatch.executions)
    {
        let model = model.as_ref().expect("validated");
        let execution = execution.as_ref().expect("validated");
        bounded(&model.selection.provider, 128, "provider")?;
        bounded(&model.selection.model, 128, "model")?;
        if let Some(id) = &task.worker_id {
            let target = delegation::model_agent(tx, id, "child_required")?;
            ensure!(
                target.parent_id.as_deref() == Some(&actor.id)
                    && super::conversation::same_branch(tx, &actor.id, &target.id)?
                    && target.state == AgentState::Idle
                    && reused.insert(id),
                "invalid_arguments"
            );
            let prior = record(tx, id)?.context("invalid_arguments")?;
            if prior.model != *model
                || prior.execution != *execution
                || (prior.role == NativeRole::Advisor) != advisor
            {
                return Ok(Some(json!({"error":"worker_pin_conflict","guidance":"Reuse keeps the worker model, role, and directory. Request a new worker for another assignment."}).to_string()));
            }
        } else if !advisor && task.model.model.is_some() {
            let allowed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM explicit_worker_models WHERE root_id=?1 AND provider=?2 AND model=?3)", params![actor.root_id,model.selection.provider,model.selection.model], |r| r.get(0))?;
            if !allowed {
                return Ok(Some(json!({"error":"explicit_model_requires_user_choice","guidance":"Ask the user to authorize an eligible model with /worker-model, or use default/cheap."}).to_string()));
            }
        }
    }
    let current = limits(tx, &actor.root_id)?.context("invalid_arguments")?;
    let active: u32 = tx.query_row("WITH occupied AS (SELECT active_run AS run_id,id AS agent_id,root_id,parent_id FROM agents WHERE state='running' UNION SELECT run_id,agent_id,root_id,parent_id FROM temp.effect_worker_holds) SELECT count(*) FROM occupied WHERE root_id=?1 AND parent_id IS NOT NULL AND agent_id<>?2", params![actor.root_id,actor.id], |r| r.get(0))?;
    let requested = WorkerLimits {
        concurrent: current.concurrent.max(active + assignments.len() as u32),
        fanout: current.fanout.max(assignments.len() as u32),
    };
    if requested.concurrent > current.concurrent || requested.fanout > current.fanout {
        if requested.concurrent > WorkerLimits::CEILING {
            return Ok(Some(json!({"error":"capacity_denied","limits":current,"ceiling":WorkerLimits::CEILING,"guidance":"Reduce the batch or wait for running workers; no unlimited option exists."}).to_string()));
        }
        // Event-cursor identities never name another request after session reset.
        let candidate: i64 =
            tx.query_row("SELECT coalesce(max(id),0)+1 FROM events", [], |r| r.get(0))?;
        tx.execute(
            "INSERT OR IGNORE INTO capacity_requests(id,root_id,concurrent,fanout) VALUES (?1,?2,?3,?4)",
            params![candidate,actor.root_id,requested.concurrent,requested.fanout],
        )?;
        let (id, decision): (i64, String) = tx.query_row("SELECT id,decision FROM capacity_requests WHERE root_id=?1 AND concurrent=?2 AND fanout=?3", params![actor.root_id,requested.concurrent,requested.fanout], |r| Ok((r.get(0)?,r.get(1)?)))?;
        tx.execute(
            "INSERT INTO capacity_requestors VALUES (?1,?2,?3,?4) ON CONFLICT(request_id,agent_id) DO UPDATE SET origin=excluded.origin,call_id=excluded.call_id",
            params![id,actor.id,serde_json::to_string(&dispatch.run.context)?,call.id],
        )?;
        event(
            tx,
            &actor.id,
            "capacity_requested",
            json!({"request_id":id,"requested":requested,"decision":decision,"origin":dispatch.run.context,"call_id":call.id}),
        )?;
        let guidance = if decision == "pending" {
            "No tasks accepted. The user may /permit or /deny this session-only increase. Otherwise reduce or serialize work; do not repeat equivalent expansion requests."
        } else {
            "No tasks accepted. This equivalent expansion was already denied; do not ask again. Reduce the batch or wait for workers and proceed sequentially."
        };
        return Ok(Some(json!({"error":"capacity_exceeded","request_id":id,"decision":decision,"requested":requested,"limits":current,"ceiling":32,"guidance":guidance}).to_string()));
    }
    let count: i64 = tx.query_row(
        "SELECT count(*) FROM agents WHERE root_id=?1",
        [&actor.root_id],
        |r| r.get(0),
    )?;
    ensure!(
        count + assignments.iter().filter(|a| a.worker_id.is_none()).count() as i64 <= 256,
        "agent_limit"
    );
    let depth: i64 = tx.query_row("SELECT depth FROM agents WHERE id=?1", [&actor.id], |r| {
        r.get(0)
    })?;
    ensure!(depth < 16, "depth_limit");
    let mut receipts = Vec::new();
    for ((task, model), execution) in assignments
        .iter()
        .zip(&dispatch.models)
        .zip(&dispatch.executions)
    {
        let model = model.as_ref().expect("validated");
        let execution = execution.as_ref().expect("validated");
        let id = task
            .worker_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        if task.worker_id.is_some() {
            tx.execute("UPDATE agents SET state='ready',task_epoch=task_epoch+1,task_attempt=1,generation=generation+1 WHERE id=?1", [&id])?;
        } else {
            tx.execute("INSERT INTO agents(id,parent_id,root_id,name,state,depth,task_epoch) VALUES (?1,?2,?3,?4,'ready',?5,1)", params![id,actor.id,actor.root_id,task.name,depth+1])?;
            tx.execute("INSERT INTO agent_grants(agent_id) VALUES (?1)", [&id])?;
        }
        let epoch: i64 = tx.query_row("SELECT task_epoch FROM agents WHERE id=?1", [&id], |r| {
            r.get(0)
        })?;
        let role = if advisor {
            NativeRole::Advisor
        } else {
            NativeRole::Worker
        };
        tx.execute(
            "INSERT INTO task_assignments VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                id,
                epoch,
                serde_json::to_string(&role)?,
                serde_json::to_string(model)?,
                actor.id,
                call.id,
                serde_json::to_string(&dispatch.run.context)?
            ],
        )?;
        tx.execute(
            "INSERT INTO task_executions VALUES (?1,?2,?3)",
            params![id, epoch, serde_json::to_string(execution)?],
        )?;
        managed_workspace::assign(tx, &id, epoch, &actor.root_id, execution)?;
        insert_mail(
            tx,
            &id,
            Some(&actor.id),
            "task_assignment",
            &task.prompt,
            true,
        )?;
        message(tx, &id, "user", &task.prompt)?;
        // Keep receipts bounded even at fanout 32 and maximum-length model IDs.
        // task_status supplies the full immutable assignment/model/provenance.
        let receipt = json!({"child_id":id,"task_epoch":epoch,"task_attempt":1,"status":"accepted","role":role});
        event(
            tx,
            &id,
            "task_assigned",
            json!({"receipt":receipt,"assignment":record(tx,&id)?}),
        )?;
        receipts.push(receipt);
    }
    let result = json!({"receipts":receipts,"acceptance_not_completion":true});
    ensure!(result_fits(call, &result)?, "invalid_arguments");
    Ok(Some(result.to_string()))
}
