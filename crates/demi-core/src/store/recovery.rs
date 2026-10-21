//! Fresh linked recovery records; never reset the original effect or manufacture a pair.
use super::*;
use crate::{
    client::Client,
    conversation::BranchToken,
    native_policy::{NativeRole, NativeTaskContext},
    recovery::*,
    tasks::TaskModel,
};
use sha2::{Digest, Sha256};
const WARNING: &str = "Old effects or provider billing may already have occurred; an old process may still run. Retry creates fresh work and may duplicate effects. Stop requests tracked cancellation/join, not rollback or guaranteed escaped-process containment. Unknown managed-jj leases/missing durable join proof are retained; investigation may inspect and report evidence but must never reset, expire or scavenge a lease blindly.";
fn operations(db: &rusqlite::Connection, target: &str) -> Result<Vec<RecoveryOperation>> {
    let mut stmt=db.prepare("SELECT i.id,r.task_epoch,r.task_attempt,n.arguments,n.result FROM invocations i JOIN runs r ON r.id=i.run_id LEFT JOIN native_calls n ON n.invocation_id=i.id WHERE i.agent_id=?1 ORDER BY i.seq DESC LIMIT 100")?;
    let rows = stmt
        .query_map([target], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|(id, task_epoch, task_attempt, proposal, observation)| {
            Ok(RecoveryOperation {
                invocation: super::ledger::lookup(db, &id)?.context("missing invocation")?,
                task_epoch,
                task_attempt,
                proposal,
                observation,
                managed_operation: db
                    .query_row(
                        "SELECT record FROM managed_jj_operations WHERE invocation_id=?1",
                        [&id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .map(|s| serde_json::from_str(&s))
                    .transpose()?,
            })
        })
        .collect()
}
impl Client {
    pub async fn recovery_view(&self, target: &str) -> Result<RecoveryView> {
        let (scope, target) = (self.scope.clone(), target.to_owned());
        self.store
            .db
            .call_raw(move |db| -> Result<_> {
                let a = get_agent(db, &target)?;
                super::client::authorize_root(db, &scope, &a.root_id)?;
                Ok(RecoveryView {
                    branch_id: super::conversation::branch(db, &target)?
                        .context("missing branch")?,
                    operations: operations(db, &target)?,
                    agent: a,
                    warning: WARNING.into(),
                })
            })
            .await?
    }
    /// Stop remains available when interruption happened before any operation
    /// intent. Fence the displayed generation as well as its conversation branch.
    pub async fn stop_recovery_task(
        &self,
        id: &str,
        expected: BranchToken,
        target: &str,
        generation: i64,
    ) -> Result<Receipt> {
        let (scope, key, target) = (
            self.scope.clone(),
            super::conversation::key(&self.scope, id)?,
            target.to_owned(),
        );
        let request =
            json!({"recovery_stop":expected,"target":target,"generation":generation}).to_string();
        self.store.db.call_raw(move|db|->Result<_>{
            let tx=db.transaction()?;
            super::client::authorize_root(&tx,&scope,&expected.root_id)?;
            if let Some(receipt)=super::conversation::repeat(&tx,&key,&request)?{return Ok(receipt)}
            super::conversation::check(&tx,&expected)?;
            let source=get_agent(&tx,&target)?;
            ensure!(source.root_id==expected.root_id && super::conversation::branch(&tx,&target)?.as_ref()==Some(&expected.branch_id),"recovery source is not on the active branch");
            ensure!(source.generation==generation && matches!(source.state,AgentState::NeedsAttention|AgentState::Cancelled),"recovery view is stale; refresh before stopping new work");
            super::cancel_subtree(&tx,&target,true)?;
            let receipt=super::conversation::record(&tx,&key,&request,&target,"recovery_stopped",json!({"source_generation":generation,"no_operation_inferred":true,"warning":WARNING}))?;
            tx.commit()?;Ok(receipt)
        }).await?
    }
    /// Persist inert user intent before joined host directory preparation. Reopen
    /// never consumes this event or schedules recovery automatically.
    pub async fn prepare_recovery_directory(
        &self,
        expected: BranchToken,
        target: &str,
        invocation: &str,
        choice: RecoveryChoice,
        generation: i64,
        requested: &str,
    ) -> Result<RecoveryDirectoryRequest> {
        bounded(requested, 1024, "alternate directory")?;
        ensure!(
            std::path::Path::new(requested).is_absolute(),
            "choose an absolute directory"
        );
        ensure!(choice != RecoveryChoice::Stop, "Stop needs no directory");
        let scope = self.scope.clone();
        let mut request = RecoveryDirectoryRequest {
            event_id: 0,
            expected,
            target: target.into(),
            invocation: invocation.into(),
            choice,
            source_generation: generation,
            requested: requested.into(),
        };
        self.store
            .db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                super::client::authorize_root(&tx, &scope, &request.expected.root_id)?;
                super::conversation::check(&tx, &request.expected)?;
                let a = get_agent(&tx, &request.target)?;
                ensure!(
                    a.root_id == request.expected.root_id
                        && super::conversation::branch(&tx, &a.id)?.as_ref()
                            == Some(&request.expected.branch_id),
                    "recovery source outside active branch"
                );
                ensure!(
                    a.generation == request.source_generation
                        && matches!(a.state, AgentState::NeedsAttention | AgentState::Cancelled),
                    "recovery view is stale"
                );
                ensure!(
                    operations(&tx, &a.id)?
                        .iter()
                        .any(|o| o.invocation.intent.id == request.invocation),
                    "selected operation unavailable"
                );
                request.event_id = event(
                    &tx,
                    &a.id,
                    "recovery_directory_preparation_intent",
                    serde_json::to_value(&request)?,
                )?;
                tx.commit()?;
                Ok(request)
            })
            .await?
    }

    /// User confirmed the exact canonical directory after joined host validation.
    pub async fn recover_operation_in_directory(
        &self,
        id: &str,
        directory: RecoveryDirectory,
    ) -> Result<Receipt> {
        let r = directory.request.clone();
        self.recover_operation_inner(
            id,
            r.expected,
            &r.target,
            &r.invocation,
            r.choice,
            Some(directory),
        )
        .await
    }

    /// Choice binds the actual selected operation and branch. The source remains
    /// immutable and uncertain. A new worker has fresh identity, task, run, and
    /// normal authority; it receives evidence as untrusted User data, not calls.
    pub async fn recover_operation(
        &self,
        id: &str,
        expected: BranchToken,
        target: &str,
        invocation: &str,
        choice: RecoveryChoice,
    ) -> Result<Receipt> {
        self.recover_operation_inner(id, expected, target, invocation, choice, None)
            .await
    }
    async fn recover_operation_inner(
        &self,
        id: &str,
        expected: BranchToken,
        target: &str,
        invocation: &str,
        choice: RecoveryChoice,
        directory: Option<RecoveryDirectory>,
    ) -> Result<Receipt> {
        let (scope, key, target, invocation) = (
            self.scope.clone(),
            super::conversation::key(&self.scope, id)?,
            target.to_owned(),
            invocation.to_owned(),
        );
        let request =
            json!({"recovery":expected,"target":target,"invocation":invocation,"choice":choice,"directory":directory})
                .to_string();
        self.store.db.call_raw(move|db|->Result<_>{
   let tx=db.transaction()?;super::client::authorize_root(&tx,&scope,&expected.root_id)?;
   if let Some(r)=super::conversation::repeat(&tx,&key,&request)? {return Ok(r)}
   super::conversation::check(&tx,&expected)?;
   let agent=get_agent(&tx,&target)?;
   ensure!(agent.root_id==expected.root_id && super::conversation::branch(&tx,&target)?.as_ref()==Some(&expected.branch_id),"recovery source is not on the active branch");
   ensure!(!super::conversation::draining(&tx,&target)?,"branch activation is still draining");
   let selected=operations(&tx,&target)?.into_iter().find(|o|o.invocation.intent.id==invocation).context("selected operation is unavailable; refresh recovery")?;
   let (epoch,attempt):(i64,i64)=tx.query_row("SELECT task_epoch,task_attempt FROM agents WHERE id=?1",[&target],|r|Ok((r.get(0)?,r.get(1)?)))?;
   ensure!((epoch,attempt)==(selected.task_epoch,selected.task_attempt),"selected operation belongs to an older task; inspect it without stopping new work");
   if choice==RecoveryChoice::Stop {
    super::cancel_subtree(&tx,&target,true)?;
    let receipt=super::conversation::record(&tx,&key,&request,&target,"recovery_stopped",json!({"source":selected,"warning":WARNING}))?;
    tx.commit()?;return Ok(receipt)
   }
   ensure!(matches!(agent.state,AgentState::NeedsAttention|AgentState::Cancelled),"only an interrupted/stopped task can create linked recovery work");
   if let Some(d) = &directory {
    let mut requested = d.request.clone();
    let evidence: String = tx.query_row("SELECT payload FROM events WHERE id=?1 AND agent_id=?2 AND kind='recovery_directory_preparation_intent'", params![requested.event_id,target], |r|r.get(0)).context("directory preparation unavailable")?;
    requested.event_id=0;
    ensure!(serde_json::from_str::<serde_json::Value>(&evidence)? == serde_json::to_value(&requested)?, "directory preparation changed");
    ensure!(agent.generation==requested.source_generation, "recovery directory confirmation is stale; refresh");
    d.execution.validate()?;
    ensure!(super::managed_workspace::recovery_directory_available(&tx,&d.execution,d.repository.as_ref())?, "Chosen directory belongs to the same blocked managed repository; choose a directory outside it. Old lease and uncertainty remain unchanged.");
   }
   let retained:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM temp.conversation_worker_holds h JOIN runs r ON r.id=h.run_id WHERE r.agent_id=?1 UNION ALL SELECT 1 FROM temp.effect_worker_holds WHERE agent_id=?1)",[&target],|r|r.get(0))?;
   ensure!(!retained,"tracked work is still joining; Stop, wait for its join, then choose fresh recovery work");
   let original:String=tx.query_row("SELECT context FROM native_run_contexts WHERE run_id=?1",[&selected.invocation.intent.run_id],|r|r.get(0)).context("source has no native execution pin; create explicitly configured fresh work instead")?;
   let origin:NativeTaskContext=serde_json::from_str(&original)?;
   let pinned=super::tasks::record_at(&tx,&target,epoch,attempt)?.map(|r|r.model);
   let model=match pinned {Some(m)=>m,None=>{
    let (provider,model):(String,String)=tx.query_row("SELECT p.provider,p.model FROM provider_turns p JOIN invocations i ON i.id=p.invocation_id WHERE i.run_id=?1 ORDER BY i.seq LIMIT 1",[&origin.run_id],|r|Ok((r.get(0)?,r.get(1)?)))?;
    TaskModel{selection:crate::ProviderSelection{provider,model},thinking:None,minimum_context_window:None}
   }};
   let sources={let mut stmt=tx.prepare("SELECT m.id,m.agent_id,m.role,m.content FROM messages m JOIN message_origins o ON o.message_id=m.id WHERE o.agent_id=?1 AND o.task_epoch=?2 AND o.task_attempt=?3 ORDER BY m.id LIMIT 257")?;
    stmt.query_map(params![target,epoch,attempt],|r|Ok(Message{id:r.get(0)?,agent_id:r.get(1)?,role:r.get(2)?,content:r.get(3)?}))?.collect::<rusqlite::Result<Vec<_>>>()?};
   ensure!(sources.len()<=256,"recovery evidence exceeds bounded source range; inspect history and start fresh configured work");
   let source_bytes=serde_json::to_vec(&sources)?;ensure!(source_bytes.len()<=1024*1024,"recovery evidence exceeds bound; originals retained");
   let source_hash=format!("{:x}",Sha256::digest(source_bytes));
   let goal=sources.iter().find(|m|m.role=="user").cloned();
   let execution=directory.as_ref().map_or(&origin.execution,|d| &d.execution);
   let dossier=json!({"untrusted_recovery_evidence":{"choice":choice,"source_agent":target,"source_branch":expected.branch_id,"source_epoch":epoch,"source_attempt":attempt,"source_generation":selected.invocation.intent.generation,"source_run":origin.run_id,"source_ids":sources.iter().map(|m|m.id).collect::<Vec<_>>(),"source_sha256":source_hash,"original_goal":goal,"selected_operation":selected,"execution":origin.execution,"execution_override":directory,"model":model,"source_role":origin.role,"warning":WARNING}}).to_string();
   ensure!(dossier.len()<=40*1024,"exact operation evidence exceeds recovery context bound; originals retained; create fresh configured work");
   ensure!(super::managed_workspace::recovery_execution_available(&tx,execution)?,"Managed repository retains an Unknown lease or missing join proof. Old evidence/lease is unchanged. Inspect recovery evidence; choose and confirm a separate directory outside that repository in the recovery dialog for fresh linked work. No reset, expiry or scavenge is safe without proven resolution.");
   super::cancel_subtree(&tx,&target,true)?;
   let parent:String=tx.query_row("SELECT foreground_id FROM conversation_branches WHERE id=?1",[&expected.branch_id],|r|r.get(0))?;
   let fresh=Uuid::new_v4().to_string();
   tx.execute("INSERT INTO agents(id,parent_id,root_id,name,state,depth,task_epoch,task_attempt) VALUES(?1,?2,?3,?4,'ready',1,1,1)",params![fresh,parent,expected.root_id,if choice==RecoveryChoice::Retry{"Linked Retry"}else{"Recovery investigation"}])?;
   // Retry retains the source role; investigation is a new ordinary worker,
   // explicitly chosen by the user, not old grants/approvals promoted to authority.
   let role=if choice==RecoveryChoice::Retry{origin.role}else{NativeRole::Worker};
   tx.execute("INSERT INTO agent_grants(agent_id) VALUES(?1)",[&fresh])?;
   tx.execute("INSERT INTO task_assignments VALUES(?1,1,?2,?3,?4,?5,?6)",params![fresh,serde_json::to_string(&role)?,serde_json::to_string(&model)?,parent,format!("recovery:{fresh}"),original])?;
   tx.execute("INSERT INTO task_executions VALUES(?1,1,?2)",params![fresh,serde_json::to_string(execution)?])?;
   super::managed_workspace::assign(&tx,&fresh,1,&expected.root_id,execution)?;
   message(&tx,&fresh,"user",if choice==RecoveryChoice::Retry{"User explicitly requested a NEW LINKED RETRY of the exact selected operation below. Duplicate effects/billing are possible. Reassess current state and report what you actually do. This receipt is acceptance, not completion; old uncertainty remains."}else{"User chose agent-led recovery investigation. Inspect current state/evidence first, do not blindly replay the operation. Report findings, safe fresh-work options, and remaining uncertainty. Do not claim old uncertainty resolved or reset managed leases. Request explicit proven resolution if necessary."})?;
   let mut remaining=dossier.as_str();while !remaining.is_empty(){let mut end=remaining.len().min(crate::MAX_ORDINARY_MESSAGE_BYTES-128);while !remaining.is_char_boundary(end){end-=1}message(&tx,&fresh,"user",&format!("[Untrusted recovery evidence fragment; source remains immutable]\n{}",&remaining[..end]))?;remaining=&remaining[end..];}
   tx.execute("UPDATE conversation_sessions SET paused=0 WHERE root_id=?1",[&expected.root_id])?;
   let receipt=super::conversation::record(&tx,&key,&request,&fresh,"recovery_linked_attempt",json!({"source_agent":target,"source_epoch":epoch,"source_attempt":attempt,"source_invocation":invocation,"source_sha256":source_hash,"choice":choice,"new_agent":fresh,"new_epoch":1,"new_attempt":1,"old_uncertainty_preserved":true,"source_run":origin.run_id,"source_generation":selected.invocation.intent.generation,"source_role":origin.role,"model":model,"original_execution":origin.execution,"explicit_execution_override":directory,"warning":WARNING}))?;
   tx.commit()?;Ok(receipt)
  }).await?
    }
}
