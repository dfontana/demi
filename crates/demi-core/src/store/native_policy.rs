//! Ordinary native admission over the existing invocation/call ledger. No legacy
//! conversion: only proposals committed through this exact route can start here.
use super::*;
use crate::{
    model::{EffectClass, InvocationIntent, InvocationState},
    native::NativeToolResult,
    native_policy::{
        self as policy, NativePolicy, NativeRole, NativeRun, NativeTaskContext, NativeTool,
        NativeToolDispatch,
    },
    provider::{ProposedToolCall, ProviderResponse},
};
use std::{
    collections::HashSet,
    sync::{Mutex, atomic::Ordering},
};

pub(crate) fn is_control_operation(name: &str) -> bool {
    delegation::is_control(name)
}

fn check_store(store: &Store, policy: &NativePolicy) -> Result<()> {
    ensure!(
        Arc::ptr_eq(&store.identity, &policy.identity),
        "wrong_store_authority"
    );
    Ok(())
}

pub(super) fn live(tx: &Transaction<'_>, context: &NativeTaskContext) -> Result<bool> {
    Ok(
        active(tx, &context.agent_id, &context.run_id, context.generation)?
            && tx.query_row("SELECT EXISTS(SELECT 1 FROM agent_branches b JOIN conversation_sessions s ON s.root_id=?1 WHERE b.agent_id=?2 AND b.branch_id=?3 AND s.branch_id=b.branch_id AND s.epoch=?4)", params![context.root_id,context.agent_id,context.branch_id,context.activation_epoch], |r|r.get::<_,bool>(0))?
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM runs r JOIN agents a ON a.id=r.agent_id
            WHERE r.id=?1 AND a.root_id=?2 AND r.task_epoch=?3 AND r.task_attempt=?4
            AND a.task_epoch=r.task_epoch AND a.task_attempt=r.task_attempt)",
                params![
                    context.run_id,
                    context.root_id,
                    context.task_epoch,
                    context.task_attempt
                ],
                |r| r.get::<_, bool>(0),
            )?,
    )
}

pub(super) fn commit(
    tx: &Transaction<'_>,
    entry: &InvocationIntent,
    response: &ProviderResponse,
    run: &NativeRun,
) -> Result<()> {
    let c = &run.context;
    ensure!(
        entry.run_id == c.run_id
            && entry.agent_id == c.agent_id
            && entry.generation == c.generation
            && live(tx, c)?,
        "native_run_authority_required"
    );
    ensure!(policy::valid_proposal(response), "invalid native proposal");
    let call = &response.tool_calls[0];
    let reused: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM native_calls WHERE agent_id=?1 AND call_id=?2 UNION SELECT 1 FROM control_calls WHERE agent_id=?1 AND call_id=?2 UNION SELECT 1 FROM approval_calls WHERE agent_id=?1 AND call_id=?2)", params![c.agent_id,call.id], |r|r.get(0))?;
    if reused {
        // A hostile duplicate ID must not project an orphan call or bring down
        // unrelated workers. Preserve the provider observation, stop this task.
        tx.execute(
            "UPDATE agents SET state='needs_attention',active_run=NULL WHERE id=?1",
            [&c.agent_id],
        )?;
        tx.execute("UPDATE runs SET state='completed' WHERE id=?1", [&c.run_id])?;
        event(
            tx,
            &c.agent_id,
            "native_denied",
            json!({"reason":"call_id_reused"}),
        )?;
        delegation::terminal_task(tx, &c.agent_id, Some(&c.run_id), "", "error")?;
        return Ok(());
    }
    let tool = run.policy.find(&call.name);
    let id = format!("native-task:{}", c.run_id);
    let intent = InvocationIntent {
        id: id.clone(),
        run_id: c.run_id.clone(),
        agent_id: c.agent_id.clone(),
        generation: c.generation,
        class: if tool.is_some_and(|t| t.access == policy::NativeAccess::Inspect) {
            EffectClass::ReadOnly
        } else {
            EffectClass::Unsafe
        },
        version: policy::VERSION.into(),
        target: call.name.clone(),
        scope: c.root_id.clone(),
        policy: c.role.policy().into(),
        operation_fingerprint: c.run_id.clone(),
        recipient_key: None,
        retry_of: None,
    };
    tx.execute("INSERT INTO invocations(id,run_id,agent_id,generation,intent,state) VALUES (?1,?2,?3,?4,?5,'intent')", params![id,c.run_id,c.agent_id,c.generation,serde_json::to_string(&intent)?])?;
    tx.execute("INSERT INTO native_calls(invocation_id,agent_id,call_id,name,arguments) VALUES (?1,?2,?3,?4,?5)", params![id,c.agent_id,call.id,call.name,call.arguments_json])?;
    event(
        tx,
        &c.agent_id,
        "invocation_intent",
        json!({"id":id,"class":intent.class,"native_task":c}),
    )?;
    message(
        tx,
        &c.agent_id,
        "assistant_calls",
        &serde_json::to_string(response)?,
    )?;
    let (rounds, limit):(i64,i64) = tx.query_row("SELECT (SELECT count(*) FROM provider_turns p JOIN invocations i ON i.id=p.invocation_id JOIN runs r ON r.id=i.run_id WHERE i.agent_id=?1 AND r.task_epoch=?2 AND json_array_length(json_extract(p.response,'$.tool_calls'))>0),max_tool_rounds FROM root_policy WHERE root_id=?3",params![c.agent_id,c.task_epoch,c.root_id],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let denial = if rounds > limit {
        Some("tool_round_limit")
    } else if !policy::valid_arguments(call) {
        Some("invalid_arguments")
    } else if tool.is_none_or(|t| !c.role.allows(t.access)) {
        Some("denied")
    } else if !matches!(call.name.as_str(), "jj_workspace" | "jj_workspace_status")
        && !super::managed_workspace::execution_available(tx, &c.execution)?
    {
        Some("managed_repository_busy")
    } else {
        None
    };
    if let Some(code) = denial {
        tx.execute(
            "UPDATE invocations SET state='not_started' WHERE id=?1",
            [&id],
        )?;
        native::result(
            tx,
            &id,
            &c.agent_id,
            &call.id,
            &json!({"error":code}).to_string(),
        )?;
        native::ready(tx, &c.agent_id, &c.run_id)?;
        if code == "tool_round_limit" {
            tx.execute(
                "UPDATE agents SET state='needs_attention' WHERE id=?1",
                [&c.agent_id],
            )?;
            delegation::terminal_task(tx, &c.agent_id, Some(&c.run_id), "", "error")?;
        }
    }
    Ok(())
}

pub(super) fn validate_receipt(
    tx: &Transaction<'_>,
    run: &NativeRun,
    id: &str,
) -> Result<Option<ProposedToolCall>> {
    let Some(entry) = ledger::lookup(tx, id)? else {
        return Ok(None);
    };
    let c = &run.context;
    ensure!(
        id == format!("native-task:{}", c.run_id)
            && entry.intent.run_id == c.run_id
            && entry.intent.agent_id == c.agent_id
            && entry.intent.generation == c.generation
            && entry.intent.scope == c.root_id
            && entry.intent.version == policy::VERSION
            && entry.intent.policy == c.role.policy(),
        "invalid native task receipt"
    );
    let call = tx.query_row("SELECT call_id,name,arguments FROM native_calls WHERE invocation_id=?1 AND agent_id=?2 AND grant_epoch IS NULL",params![id,c.agent_id],|r|Ok(ProposedToolCall{id:r.get(0)?,name:r.get(1)?,arguments_json:r.get(2)?})).optional()?;
    if let Some(call) = &call {
        ensure!(
            call.name == entry.intent.target
                && run
                    .policy
                    .find(&call.name)
                    .is_some_and(|t| c.role.allows(t.access))
                && policy::valid_arguments(call),
            "native task role denied"
        );
    }
    Ok(call)
}

impl Store {
    /// Trusted host config, unrelated to saved workspace/effect grants. This does
    /// not recover, schedule, adopt or dispatch any saved invocation.
    pub async fn native_policy(
        &self,
        root: &str,
        tools: Vec<NativeTool>,
        execution: crate::tasks::TaskExecution,
    ) -> Result<NativePolicy> {
        NativePolicy::validate_tools(&tools)?;
        execution.validate()?;
        let root = root.to_owned();
        let checked = root.clone();
        self.db
            .call_raw(move |db| -> Result<()> {
                ensure!(
                    get_agent(db, &checked)?.parent_id.is_none(),
                    "native task root required"
                );
                let tx = db.transaction()?;
                // An existing root keeps its durable directory even if reopened
                // from another launch location. Fresh state requires explicit host config.
                tx.execute("INSERT OR IGNORE INTO task_executions SELECT id,task_epoch,?2 FROM agents WHERE id=?1", params![checked,serde_json::to_string(&execution)?])?;
                // Paths may have been created by a provider-free frontend before
                // native startup. Initialize missing foreground pins ONLY from
                // this root's explicit durable startup pin; never overwrite a pin.
                tx.execute("INSERT OR IGNORE INTO task_executions SELECT b.foreground_id,a.task_epoch,e.execution FROM conversation_branches b JOIN agents a ON a.id=b.foreground_id JOIN agents origin ON origin.id=b.root_id JOIN task_executions e ON e.agent_id=origin.id AND e.task_epoch=origin.task_epoch WHERE b.root_id=?1",[&checked])?;
                tx.execute("INSERT OR IGNORE INTO session_worker_limits(root_id,concurrent,fanout) VALUES (?1,4,4)",[&checked])?;
                tx.commit()?;
                Ok(())
            })
            .await??;
        let policy = NativePolicy {
            identity: Arc::clone(&self.identity),
            root,
            tools: Arc::new(tools),
            direct: Arc::new(AtomicBool::new(false)),
            advisors: Arc::new(Mutex::new(HashSet::new())),
            activated: Arc::new(AtomicBool::new(false)),
        };
        Ok(policy)
    }

    /// DMI-032 may designate an advisor before binding its next turn. Full tools
    /// remain available; no model JSON can designate a role. Existing turns retain
    /// their frozen role, and no worker/fan-out limit is changed here.
    pub async fn set_native_advisor(&self, policy: &NativePolicy, agent: &str) -> Result<()> {
        check_store(self, policy)?;
        let (agent, root) = (agent.to_owned(), policy.root.clone());
        let id = agent.clone();
        self.db
            .call_raw(move |db| -> Result<()> {
                let a = get_agent(db, &id)?;
                ensure!(
                    a.root_id == root && a.parent_id.is_some(),
                    "advisor must be a task worker"
                );
                Ok(())
            })
            .await??;
        policy
            .advisors
            .lock()
            .expect("native advisor roles poisoned")
            .insert(agent);
        Ok(())
    }

    /// Bind an actual claim, never public mutable Work. Role changes only apply
    /// to subsequent bindings; this token must be retained by the host, not sent
    /// to a provider. Descendants inherit ordinary task authority even when the
    /// foreground has only inspection tools and no workspace grant exists.
    pub async fn bind_native_run(
        &self,
        policy: &NativePolicy,
        authority: &RunAuthority,
    ) -> Result<NativeRun> {
        check_store(self, policy)?;
        ensure!(
            Arc::ptr_eq(&self.identity, &authority.identity),
            "wrong_store_authority"
        );
        let (run, agent, generation, root) = (
            authority.run_id.clone(),
            authority.agent_id.clone(),
            authority.generation,
            policy.root.clone(),
        );
        let role = if agent == root {
            if policy.direct.load(Ordering::Acquire) {
                NativeRole::Worker
            } else {
                NativeRole::Emissary
            }
        } else if policy
            .advisors
            .lock()
            .expect("native advisor roles poisoned")
            .contains(&agent)
        {
            NativeRole::Advisor
        } else {
            NativeRole::Worker
        };
        let policy_direct = policy.direct.load(Ordering::Acquire);
        let retained = self.supervisor_running.load(Ordering::Acquire);
        let context=self.db.call_raw(move |db| -> Result<_> {
            let tx=db.transaction()?;
            ensure!(active(&tx,&agent,&run,generation)?,"stale native run");
            let (actual_root,epoch,attempt):(String,i64,i64)=tx.query_row("SELECT a.root_id,r.task_epoch,r.task_attempt FROM agents a JOIN runs r ON r.agent_id=a.id WHERE a.id=?1 AND r.id=?2",params![agent,run],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            ensure!(actual_root == root && epoch > 0,"wrong native task");
            ensure!(tx.query_row("SELECT task_epoch=?2 AND task_attempt=?3 FROM agents WHERE id=?1",params![agent,epoch,attempt],|r|r.get::<_,bool>(0))?,"obsolete native task");
            if let Some(text) = tx.query_row("SELECT context FROM native_run_contexts WHERE run_id=?1",[&run],|r|r.get::<_,String>(0)).optional()? {
                let context: NativeTaskContext = serde_json::from_str(&text)?;
                ensure!(live(&tx,&context)?,"stale native run");
                return Ok(context);
            }
            // Resolve role and execution from this run's exact epoch, NEVER the
            // worker's latest assignment. Reuse cannot retarget an older claim.
            let assignment = tasks::record_at(&tx,&agent,epoch,attempt)?;
            let role = assignment.as_ref().map_or(role,|a|a.role);
            let execution = match tasks::execution_at(&tx,&agent,epoch)? {
                Some(execution) => execution,
                None => {
                    // Legacy host-created children have no model assignment. They
                    // may inherit only an explicit durable parent execution record.
                    let (parent,parent_epoch):(String,i64) = tx.query_row("SELECT p.id,p.task_epoch FROM agents a JOIN agents p ON p.id=a.parent_id WHERE a.id=?1",[&agent],|r|Ok((r.get(0)?,r.get(1)?)))?;
                    let execution = tasks::execution_at(&tx,&parent,parent_epoch)?.context("missing parent execution assignment")?;
                    tx.execute("INSERT INTO task_executions VALUES (?1,?2,?3)",params![agent,epoch,serde_json::to_string(&execution)?])?;
                    execution
                }
            };
            let branch_id = super::conversation::branch(&tx,&agent)?.context("missing conversation branch")?;
            let activation_epoch:i64 = tx.query_row("SELECT epoch FROM conversation_sessions WHERE root_id=?1 AND branch_id=?2",params![root,branch_id],|r|r.get(0))?;
            let role = if super::conversation::foreground(&tx,&agent)? { if policy_direct { NativeRole::Worker } else { NativeRole::Emissary } } else { role };
            let context = NativeTaskContext{root_id:root,branch_id,activation_epoch,agent_id:agent,run_id:run.clone(),generation,task_epoch:epoch,task_attempt:attempt,role,execution};
            if retained { tx.execute("INSERT OR IGNORE INTO temp.conversation_worker_holds VALUES (?1)",[&run])?; }
            tx.execute("INSERT INTO native_run_contexts VALUES (?1,?2)",params![run,serde_json::to_string(&context)?])?;
            tx.commit()?;
            Ok(context)
        }).await??;
        Ok(NativeRun {
            policy: policy.clone(),
            context,
        })
    }

    /// Atomically record provider success, the original proposal, role/task
    /// provenance, and effect intent (or a paired denial). External work is later.
    pub async fn finish_native_task_provider(
        &self,
        run: &NativeRun,
        provider_id: &str,
        response: ProviderResponse,
    ) -> Result<bool> {
        check_store(self, &run.policy)?;
        self.finish_native_task_provider_inner(run.clone(), provider_id, response)
            .await
    }

    /// Retain the exact control proposal privately before any directory I/O.
    /// No call/result is projected and no assignment is runnable until joined
    /// preparation is accepted. The existing ephemeral hold survives a durable
    /// cancellation/recovery fence, preventing old/new attempts from overlapping.
    pub(crate) async fn begin_task_preparation(
        &self,
        run: &NativeRun,
        provider_id: &str,
        response: ProviderResponse,
    ) -> Result<bool> {
        check_store(self, &run.policy)?;
        let (run, id) = (run.clone(), provider_id.to_owned());
        self.db.call_raw(move |db| -> Result<bool> {
            let tx = db.transaction()?;
            let c = &run.context;
            let entry = ledger::lookup(&tx, &id)?.context("missing provider invocation")?;
            if !live(&tx, c)? || entry.state != InvocationState::Started {
                return Ok(false);
            }
            ensure!(entry.intent.run_id == c.run_id
                && entry.intent.agent_id == c.agent_id
                && entry.intent.generation == c.generation
                && entry.intent.class == EffectClass::ProviderBillable
                && entry.provider_turn.as_ref().is_some_and(|p| p.response.is_none() && p.error.is_none())
                && response.tool_calls.len() == 1
                && matches!(response.tool_calls[0].name.as_str(), "delegate_task" | "consult_advisor"),
                "invalid task preparation");
            let actor = get_agent(&tx, &c.agent_id)?;
            tx.execute("INSERT INTO temp.effect_worker_holds(run_id,agent_id,root_id,parent_id,task_preparation) VALUES (?1,?2,?3,?4,1)",
                params![c.run_id,actor.id,actor.root_id,actor.parent_id])?;
            event(&tx, &c.agent_id, "task_preparation_started",
                json!({"provider_invocation_id":id,"call_id":response.tool_calls[0].id,"origin":c,"proposal":response}))?;
            tx.commit()?;
            Ok(true)
        }).await?
    }

    pub(crate) async fn task_preparation_live(
        &self,
        run: &NativeRun,
        provider_id: &str,
    ) -> Result<bool> {
        check_store(self, &run.policy)?;
        let (run, id) = (run.clone(), provider_id.to_owned());
        self.db
            .call_raw(move |db| -> Result<bool> {
                let tx = db.transaction()?;
                Ok(live(&tx, &run.context)?
                    && ledger::lookup(&tx, &id)?.is_some_and(|e| {
                        e.intent.run_id == run.context.run_id && e.state == InvocationState::Started
                    }))
            })
            .await?
    }

    /// Join, not successful result publication, ends the preparation hold.
    pub(crate) async fn release_task_preparation(&self, run: &NativeRun) -> Result<()> {
        check_store(self, &run.policy)?;
        let c = run.context.clone();
        self.db
            .call_raw(move |db| -> Result<()> {
                db.execute(
                    "DELETE FROM temp.effect_worker_holds WHERE run_id=?1 AND agent_id=?2",
                    params![c.run_id, c.agent_id],
                )?;
                Ok(())
            })
            .await?
    }

    /// Single winner. An old grant/approval/read intent, changed role/task, or
    /// cancelled run cannot be adopted by this route. A hold retains transactional
    /// capacity after a fence until the joined worker is finalized.
    pub async fn start_native_tool(&self, run: &NativeRun) -> Result<Option<NativeToolDispatch>> {
        check_store(self, &run.policy)?;
        let owned = run.clone();
        let id = format!("native-task:{}", run.context.run_id);
        let result=self.db.call_raw(move |db| -> Result<_> {
            let tx=db.transaction()?;
            let Some(entry)=ledger::lookup(&tx,&id)? else {return Ok(None)};
            if entry.state != InvocationState::Intent || !live(&tx,&owned.context)? {return Ok(None)}
            let call=validate_receipt(&tx,&owned,&id)?.context("missing native call")?;
            ensure!(tx.execute("UPDATE invocations SET state='started' WHERE id=?1 AND state='intent'",[&id])? == 1,"native start lost");
            let a=get_agent(&tx,&owned.context.agent_id)?;
            tx.execute("INSERT INTO temp.effect_worker_holds(run_id,agent_id,root_id,parent_id) VALUES (?1,?2,?3,?4)",params![owned.context.run_id,a.id,a.root_id,a.parent_id])?;
            event(&tx,&a.id,"invocation_started",json!({"id":id}))?;
            tx.commit()?;
            Ok(Some((id,call)))
        }).await??;
        Ok(result.map(|(invocation_id, call)| NativeToolDispatch {
            run: run.clone(),
            invocation_id,
            call,
        }))
    }

    pub async fn native_tool_live(&self, dispatch: &NativeToolDispatch) -> Result<bool> {
        check_store(self, &dispatch.run.policy)?;
        let (run, id) = (dispatch.run.clone(), dispatch.invocation_id.clone());
        self.db
            .call_raw(move |db| -> Result<bool> {
                let tx = db.transaction()?;
                Ok(live(&tx, &run.context)?
                    && ledger::lookup(&tx, &id)?
                        .is_some_and(|i| i.state == InvocationState::Started)
                    && validate_receipt(&tx, &run, &id)?.is_some())
            })
            .await?
    }

    /// Runtime finalizer, called ONLY after the adapter and its work have joined.
    /// None means no trustworthy observation (host error/panic). Fenced observations
    /// remain inspectable but are never paired, published or used to wake old work.
    pub async fn finish_native_tool(
        &self,
        dispatch: &NativeToolDispatch,
        output: Option<NativeToolResult>,
    ) -> Result<bool> {
        self.finish_joined_native_tool(dispatch, output, false)
            .await
    }

    /// A cooperative stop forbids publication even if its durable fence failed.
    /// Recording failure cannot undo observed execution or keep a joined worker's
    /// ephemeral capacity hold alive. Never retry result publication after error.
    pub(crate) async fn finish_joined_native_tool(
        &self,
        dispatch: &NativeToolDispatch,
        output: Option<NativeToolResult>,
        fence_only: bool,
    ) -> Result<bool> {
        check_store(self, &dispatch.run.policy)?;
        let finalized = match self
            .record_native_tool(dispatch, output.clone(), fence_only)
            .await
        {
            Ok(published) => Ok(published),
            Err(error) => match self.record_native_tool(dispatch, output, true).await {
                Ok(_) => Err(error),
                Err(observation) => {
                    Err(error.context(format!("native observation fallback: {observation:#}")))
                }
            },
        };
        // This deletion is deliberately outside the result transaction: join,
        // not successful publication/reconciliation, ends the worker's hold.
        let c = dispatch.context().clone();
        let released = self
            .db
            .call_raw(move |db| -> Result<()> {
                // Retain join provenance across a process restart. Failure to
                // record it is fail-closed for future managed jj mutations, but
                // MUST NOT strand a joined worker's ephemeral capacity hold.
                let joined = db.execute(
                    "INSERT OR IGNORE INTO managed_jj_joined_users VALUES (?1)",
                    [&c.run_id],
                );
                let released = db.execute(
                    "DELETE FROM temp.effect_worker_holds WHERE run_id=?1 AND agent_id=?2",
                    params![c.run_id, c.agent_id],
                );
                released?;
                joined?;
                Ok(())
            })
            .await
            .map_err(anyhow::Error::from)
            .and_then(|result| result);
        match (finalized, released) {
            (result, Ok(())) => result,
            (Ok(_), Err(release)) => Err(release),
            (Err(error), Err(release)) => {
                Err(error.context(format!("native capacity release: {release:#}")))
            }
        }
    }

    async fn record_native_tool(
        &self,
        dispatch: &NativeToolDispatch,
        output: Option<NativeToolResult>,
        fence_only: bool,
    ) -> Result<bool> {
        let (run, id) = (dispatch.run.clone(), dispatch.invocation_id.clone());
        self.db.call_raw(move |db| -> Result<bool> {
            let tx=db.transaction()?;
            let entry=ledger::lookup(&tx,&id)?.context("missing native effect")?;
            let held:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM temp.effect_worker_holds WHERE run_id=?1 AND agent_id=?2)",params![run.context.run_id,run.context.agent_id],|r|r.get(0))?;
            if !held { return Ok(false); }
            let call=validate_receipt(&tx,&run,&id)?.context("missing native call")?;
            // A fenced invocation can be reconciled while the host is still
            // joining. Retain its observation without changing that decision.
            let observed_success=matches!(output,Some(NativeToolResult::Output(_)));
            let text=output.map(|o|policy::result_text(o,&call.id));
            let malformed=observed_success && text.as_ref().is_some_and(|t|t==&json!({"error":"limit"}).to_string());
            let publish=!fence_only && live(&tx,&run.context)? && entry.state==InvocationState::Started && text.is_some() && !malformed;
            // A joined adapter that never finalized its typed intent cannot turn
            // a subprocess observation (or panic/error) into lifecycle success.
            super::managed_workspace::interrupt_operation(&tx,&id)?;
            if publish {
                let managed_unknown: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM managed_jj_operations WHERE invocation_id=?1 AND json_extract(record,'$.state')='unknown')",[&id],|r|r.get(0))?;
                let state=if managed_unknown {"unknown"} else if observed_success {"succeeded"} else {"failed"};
                tx.execute("UPDATE invocations SET state=?2 WHERE id=?1",params![id,state])?;
                native::result(&tx,&id,&run.context.agent_id,&call.id,text.as_deref().expect("observed"))?;
                native::ready(&tx,&run.context.agent_id,&run.context.run_id)?;
                if managed_unknown {
                    tx.execute("UPDATE agents SET state='needs_attention' WHERE id=?1",[&run.context.agent_id])?;
                    delegation::terminal_task(&tx,&run.context.agent_id,Some(&run.context.run_id),"Managed jj operation uncertain; inspect retained observations. No automatic replay.","error")?;
                }
                event(&tx,&run.context.agent_id,"native_task_observed",json!({"id":id,"state":state,"published":true}))?;
            } else {
                if let Some(text)=text {
                    // This is a private observation, NOT a transcript result pair.
                    tx.execute("UPDATE native_calls SET result=COALESCE(result,?2) WHERE invocation_id=?1",params![id,text])?;
                }
                if matches!(entry.state,InvocationState::Started|InvocationState::Unknown) {
                    ledger::late_observation(&tx,&entry,if observed_success {"late successful native outcome observed after fence or invalid result"} else {"native outcome interrupted or observed after fence"})?;
                }
            }
            tx.commit()?;
            if !publish {
                // Preserve private evidence even if a separate run-fence write
                // fails. No publication/Ready transition is possible on this path.
                let tx = db.transaction()?;
                if live(&tx,&run.context)? {
                    tx.execute("UPDATE runs SET state='interrupted' WHERE id=?1",[&run.context.run_id])?;
                    tx.execute("UPDATE agents SET state='needs_attention',active_run=NULL,generation=generation+1 WHERE id=?1",[&run.context.agent_id])?;
                    delegation::terminal_task(&tx,&run.context.agent_id,Some(&run.context.run_id),"","error")?;
                }
                tx.commit()?;
            }
            Ok(publish)
        }).await?
    }

    /// Bounded observed result, including a late/fenced result that was NOT
    /// published. Private trusted inspection; never inject it as executed history.
    pub async fn native_tool_observation(&self, id: &str) -> Result<Option<String>> {
        let id = id.to_owned();
        self.db.call_raw(move |db| -> Result<_> {
            Ok(db.query_row("SELECT n.result FROM native_calls n JOIN invocations i ON i.id=n.invocation_id WHERE i.id=?1 AND json_extract(i.intent,'$.version')=?2",params![id,policy::VERSION],|r|r.get(0)).optional()?.flatten())
        }).await?
    }
}
