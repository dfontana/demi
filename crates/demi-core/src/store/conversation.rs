//! All path/activation operations serialize on the existing SQLite worker.
use super::*;
use crate::{
    client::{Client, Cursor, Scope},
    conversation::*,
};

pub(super) fn init(db: &rusqlite::Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS conversation_branches(
        id TEXT PRIMARY KEY,root_id TEXT NOT NULL REFERENCES agents(id),
        parent_branch_id TEXT REFERENCES conversation_branches(id),fork_message_id INTEGER REFERENCES messages(id),
        foreground_id TEXT NOT NULL UNIQUE REFERENCES agents(id));
        CREATE TABLE IF NOT EXISTS agent_branches(agent_id TEXT PRIMARY KEY REFERENCES agents(id),branch_id TEXT NOT NULL REFERENCES conversation_branches(id));
        CREATE TABLE IF NOT EXISTS branch_messages(branch_id TEXT NOT NULL REFERENCES conversation_branches(id),position INTEGER NOT NULL,message_id INTEGER NOT NULL REFERENCES messages(id),PRIMARY KEY(branch_id,position),UNIQUE(branch_id,message_id));
        CREATE TABLE IF NOT EXISTS conversation_sessions(root_id TEXT PRIMARY KEY REFERENCES agents(id),branch_id TEXT NOT NULL REFERENCES conversation_branches(id),epoch INTEGER NOT NULL DEFAULT 0,paused INTEGER NOT NULL DEFAULT 0,pending_branch TEXT REFERENCES conversation_branches(id),pending_mode TEXT);
        CREATE TABLE IF NOT EXISTS branch_drain(root_id TEXT NOT NULL,agent_id TEXT NOT NULL,task_epoch INTEGER NOT NULL,task_attempt INTEGER NOT NULL,PRIMARY KEY(root_id,agent_id));
        CREATE TABLE IF NOT EXISTS message_origins(message_id INTEGER PRIMARY KEY REFERENCES messages(id),branch_id TEXT NOT NULL,agent_id TEXT NOT NULL,task_epoch INTEGER NOT NULL,task_attempt INTEGER NOT NULL,generation INTEGER NOT NULL,run_id TEXT REFERENCES runs(id));
        CREATE TABLE IF NOT EXISTS mail_origins(mail_id INTEGER PRIMARY KEY REFERENCES mail(id),target_branch TEXT NOT NULL,source_branch TEXT,target_epoch INTEGER NOT NULL,target_attempt INTEGER NOT NULL,target_generation INTEGER NOT NULL);
        CREATE TRIGGER IF NOT EXISTS message_origin_insert AFTER INSERT ON messages BEGIN
          INSERT INTO message_origins SELECT new.id,b.branch_id,a.id,a.task_epoch,a.task_attempt,a.generation,a.active_run FROM agents a JOIN agent_branches b ON b.agent_id=a.id WHERE a.id=new.agent_id;
        END;
        CREATE TRIGGER IF NOT EXISTS mail_origin_insert AFTER INSERT ON mail BEGIN
          INSERT INTO mail_origins SELECT new.id,b.branch_id,(SELECT branch_id FROM agent_branches WHERE agent_id=new.source_id),a.task_epoch,a.task_attempt,a.generation FROM agents a JOIN agent_branches b ON b.agent_id=a.id WHERE a.id=new.target_id;
        END;
        CREATE TEMP TABLE activation_live(root_id TEXT PRIMARY KEY);
        CREATE TEMP TABLE conversation_worker_holds(run_id TEXT PRIMARY KEY);
        CREATE TRIGGER IF NOT EXISTS branch_membership_insert AFTER INSERT ON messages BEGIN
          INSERT INTO branch_messages(branch_id,position,message_id)
            SELECT b.id,coalesce((SELECT max(position)+1 FROM branch_messages WHERE branch_id=b.id),0),new.id
            FROM conversation_branches b WHERE b.foreground_id=new.agent_id;
        END;
        CREATE TRIGGER IF NOT EXISTS branch_messages_immutable_update BEFORE UPDATE ON branch_messages BEGIN SELECT RAISE(ABORT,'path membership is immutable'); END;
        CREATE TRIGGER IF NOT EXISTS branch_messages_immutable_delete BEFORE DELETE ON branch_messages BEGIN SELECT RAISE(ABORT,'path membership is immutable'); END;
        CREATE TRIGGER IF NOT EXISTS agent_branch_inherit AFTER INSERT ON agents WHEN new.parent_id IS NOT NULL BEGIN
          INSERT INTO agent_branches SELECT new.id,branch_id FROM agent_branches WHERE agent_id=new.parent_id;
        END;
        CREATE TRIGGER IF NOT EXISTS agent_branch_immutable BEFORE UPDATE ON agent_branches BEGIN SELECT RAISE(ABORT,'branch origin is immutable'); END;")?;
    Ok(())
}
pub(super) fn create_root(tx: &Transaction<'_>, root: &str) -> Result<()> {
    let id = Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO conversation_branches(id,root_id,foreground_id) VALUES (?1,?2,?2)",
        params![id, root],
    )?;
    tx.execute(
        "INSERT INTO agent_branches VALUES (?1,?2)",
        params![root, id],
    )?;
    tx.execute(
        "INSERT INTO conversation_sessions(root_id,branch_id) VALUES (?1,?2)",
        params![root, id],
    )?;
    Ok(())
}
pub(super) fn branch(db: &rusqlite::Connection, agent: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT branch_id FROM agent_branches WHERE agent_id=?1",
            [agent],
            |r| r.get(0),
        )
        .optional()?)
}
pub(super) fn same_branch(db: &rusqlite::Connection, a: &str, b: &str) -> Result<bool> {
    Ok(branch(db, a)? == branch(db, b)?)
}
pub(super) fn foreground(db: &rusqlite::Connection, agent: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM conversation_branches WHERE foreground_id=?1)",
        [agent],
        |r| r.get(0),
    )?)
}
pub(super) fn draining(db: &rusqlite::Connection, agent: &str) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM agents a JOIN conversation_sessions s ON s.root_id=a.root_id WHERE a.id=?1 AND s.pending_branch IS NOT NULL)",[agent],|r|r.get(0))?)
}
pub(super) fn claim_allowed(db: &rusqlite::Connection, agent: &str) -> Result<bool> {
    let a = get_agent(db, agent)?;
    if let Some(request) = super::compaction::pending_request(db, agent, a.generation)? {
        // Maintenance is admitted independently of the completed user task. Only
        // a live acceptance (or explicit Resume) permits its first claim. Wait
        // drains that reservation at the exact recorded task epoch/attempt; Stop,
        // stale attempts and a durable receipt on reopen are not admission.
        return Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM agents a JOIN agent_branches b ON b.agent_id=a.id JOIN conversation_sessions s ON s.root_id=a.root_id AND s.branch_id=b.branch_id WHERE a.id=?1 AND EXISTS(SELECT 1 FROM temp.context_maintenance_live WHERE request_id=?2) AND (s.pending_branch IS NULL OR (s.pending_mode='wait' AND EXISTS(SELECT 1 FROM temp.activation_live WHERE root_id=s.root_id) AND EXISTS(SELECT 1 FROM branch_drain d WHERE d.root_id=s.root_id AND d.agent_id=a.id AND d.task_epoch=a.task_epoch AND d.task_attempt=a.task_attempt))))",params![agent,request],|r|r.get(0))?);
    }
    Ok(db.query_row("SELECT NOT EXISTS(SELECT 1 FROM agents a JOIN agent_branches b ON b.agent_id=a.id JOIN conversation_sessions s ON s.root_id=a.root_id WHERE a.id=?1 AND (b.branch_id<>s.branch_id OR (s.paused=1 AND s.pending_branch IS NULL) OR (s.pending_branch IS NOT NULL AND (s.pending_mode<>'wait' OR EXISTS(SELECT 1 FROM temp.context_maintenance_drains m WHERE m.root_id=s.root_id AND m.agent_id=a.id) OR NOT EXISTS(SELECT 1 FROM branch_drain d WHERE d.root_id=s.root_id AND d.agent_id=a.id AND d.task_epoch=a.task_epoch AND d.task_attempt=a.task_attempt)))))",[agent],|r|r.get(0))?)
}
fn busy(db: &rusqlite::Connection, branch: &str) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM agents a JOIN agent_branches b ON b.agent_id=a.id WHERE b.branch_id=?1 AND a.state IN ('ready','running','waiting_input','waiting_child','waiting_approval') AND NOT (a.state='ready' AND EXISTS(SELECT 1 FROM temp.context_maintenance_drains d JOIN events c ON c.agent_id=d.agent_id AND c.kind='context_maintenance_claimed' AND json_extract(c.payload,'$.request_id')=d.request_id JOIN runs r ON r.id=json_extract(c.payload,'$.run_id') WHERE d.agent_id=a.id AND d.generation=a.generation AND r.state IN ('completed','interrupted'))) UNION ALL SELECT 1 FROM temp.effect_worker_holds h JOIN agent_branches b ON b.agent_id=h.agent_id WHERE b.branch_id=?1 UNION ALL SELECT 1 FROM temp.conversation_worker_holds h JOIN runs r ON r.id=h.run_id JOIN agent_branches b ON b.agent_id=r.agent_id WHERE b.branch_id=?1)", [branch], |r| r.get(0))?)
}

/// Only an explicit branch-fenced user Send can start a new foreground task.
/// Never revive workers, replay pending old mail, or reset cancelled run/effect
/// rows. Retained workers must join first, even if their publication is fenced.
fn continue_foreground(tx: &Transaction<'_>, target: &str) -> Result<()> {
    let agent = get_agent(tx, target)?;
    if agent.state != AgentState::Cancelled {
        return Ok(());
    }
    ensure!(foreground(tx, target)?, "cannot send to cancelled agent");
    let branch = branch(tx, target)?.context("missing conversation branch")?;
    ensure!(
        !draining(tx, target)? && !busy(tx, &branch)?,
        "stopped conversation is still draining"
    );
    let previous_epoch: i64 =
        tx.query_row("SELECT task_epoch FROM agents WHERE id=?1", [target], |r| {
            r.get(0)
        })?;
    // Preserve original mail/provenance as stopped evidence, not newly admitted
    // work. An old input wait is no longer answerable; its proposal stays intact.
    tx.execute(
        "UPDATE mail SET status='stopped' WHERE target_id=?1 AND status IN ('pending','claimed')",
        [target],
    )?;
    tx.execute("DELETE FROM waits WHERE agent_id=?1", [target])?;
    tx.execute(
        "UPDATE agents SET state='idle',generation=generation+1 WHERE id=?1",
        [target],
    )?;
    event(
        tx,
        target,
        "foreground_continued",
        json!({"previous_task_epoch":previous_epoch,"new_task_epoch":previous_epoch+1,"old_work_replayed":false}),
    )?;
    // inbound's existing Idle path pins a fresh epoch/attempt, preserving cwd.
    Ok(())
}

fn validate_token(token: &BranchToken) -> Result<()> {
    bounded(&token.root_id, 128, "conversation root")?;
    bounded(&token.branch_id, 128, "branch id")?;
    ensure!(token.activation_epoch >= 0, "invalid activation epoch");
    Ok(())
}
pub(super) fn check(db: &rusqlite::Connection, token: &BranchToken) -> Result<()> {
    ensure!(db.query_row("SELECT EXISTS(SELECT 1 FROM conversation_sessions WHERE root_id=?1 AND branch_id=?2 AND epoch=?3)",params![token.root_id,token.branch_id,token.activation_epoch],|r|r.get::<_,bool>(0))?,"stale conversation activation");
    Ok(())
}
pub(super) fn view(db: &rusqlite::Connection, root: &str) -> Result<ConversationView> {
    let (id,epoch,paused,pending,mode):(String,i64,bool,Option<String>,Option<String>)=db.query_row("SELECT branch_id,epoch,paused,pending_branch,pending_mode FROM conversation_sessions WHERE root_id=?1",[root],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    let mut stmt=db.prepare("SELECT id,root_id,parent_branch_id,fork_message_id,foreground_id FROM conversation_branches WHERE root_id=?1 ORDER BY rowid")?;
    let branches = stmt
        .query_map([root], |r| {
            Ok(ConversationBranch {
                id: r.get(0)?,
                root_id: r.get(1)?,
                parent_branch_id: r.get(2)?,
                fork_message_id: r.get(3)?,
                foreground_id: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ConversationView {
        token: BranchToken {
            root_id: root.into(),
            branch_id: id,
            activation_epoch: epoch,
        },
        branches,
        paused,
        pending: pending.map(|branch_id| PendingActivation {
            branch_id,
            mode: if mode.as_deref() == Some("stop") {
                ActivationMode::Stop
            } else {
                ActivationMode::Wait
            },
        }),
        cursor: Cursor(db.query_row("SELECT coalesce(max(id),0) FROM events", [], |r| r.get(0))?),
    })
}
pub(super) fn repeat(tx: &Transaction<'_>, key: &str, request: &str) -> Result<Option<Receipt>> {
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
pub(super) fn record(
    tx: &Transaction<'_>,
    key: &str,
    request: &str,
    agent: &str,
    kind: &str,
    payload: Value,
) -> Result<Receipt> {
    let event_id = event(tx, agent, kind, payload)?;
    tx.execute(
        "INSERT INTO commands VALUES (?1,?2,?3,?4)",
        params![key, request, agent, event_id],
    )?;
    Ok(Receipt {
        agent_id: agent.into(),
        event_id,
    })
}
pub(super) fn key(scope: &Scope, id: &str) -> Result<String> {
    bounded(id, 128, "command id")?;
    Ok(serde_json::to_string(&(
        "branch-v1",
        match scope {
            Scope::LocalOwner => "owner",
            Scope::Root(root) => root,
        },
        id,
    ))?)
}
impl Client {
    pub async fn conversation(&self, root: &str) -> Result<ConversationView> {
        bounded(root, 128, "conversation root")?;
        let (scope, root) = (self.scope.clone(), root.to_owned());
        self.store
            .db
            .call_raw(move |db| -> Result<_> {
                super::client::authorize_root(db, &scope, &root)?;
                view(db, &root)
            })
            .await?
    }
    /// Creates an inert path ending BEFORE the selected user message. The editor
    /// receives its original text separately; neither fork nor browse executes it.
    pub async fn fork_conversation(
        &self,
        id: &str,
        source_branch: &str,
        user_message: i64,
    ) -> Result<Receipt> {
        bounded(source_branch, 128, "source branch")?;
        ensure!(user_message > 0, "invalid source message");
        let (scope, key, source) = (
            self.scope.clone(),
            key(&self.scope, id)?,
            source_branch.to_owned(),
        );
        let request = json!({"fork":source,"user_message":user_message}).to_string();
        self.store.db.call_raw(move|db|->Result<_>{let tx=db.transaction()?;
            let (root,foreground):(String,String)=tx.query_row("SELECT root_id,foreground_id FROM conversation_branches WHERE id=?1",[&source],|r|Ok((r.get(0)?,r.get(1)?)))?;
            super::client::authorize_root(&tx,&scope,&root)?;
            if let Some(r)=repeat(&tx,&key,&request)?{return Ok(r)}
            let position:i64=tx.query_row("SELECT p.position FROM branch_messages p JOIN messages m ON m.id=p.message_id WHERE p.branch_id=?1 AND m.id=?2 AND m.role='user'",params![source,user_message],|r|r.get(0))?;
            let path=super::messages(&tx,&foreground)?;
            // A user boundary cannot bisect a call/result pair, even if storage
            // was written by a trusted native caller rather than the runtime.
            if position>0 {ensure!(path.get(position as usize-1).is_some_and(|m|m.role!="assistant_calls"),"fork splits a tool pair");}
            let count:i64=tx.query_row("SELECT count(*) FROM conversation_branches WHERE root_id=?1",[&root],|r|r.get(0))?;
            ensure!(count<256,"branch limit");
            let agent=Uuid::new_v4().to_string();let branch=Uuid::new_v4().to_string();
            // Parentless foreground records share a stable root, but NOT the
            // worker hierarchy. Thus subtree Stop can never include lateral paths.
            tx.execute("INSERT INTO agents(id,root_id,name,state,depth) VALUES (?1,?2,?3,'idle',0)",params![agent,root,format!("branch-{}",count+1)])?;
            tx.execute("INSERT INTO conversation_branches VALUES (?1,?2,?3,?4,?5)",params![branch,root,source,user_message,agent])?;
            tx.execute("INSERT INTO agent_branches VALUES (?1,?2)",params![agent,branch])?;
            tx.execute("INSERT INTO branch_messages SELECT ?1,position,message_id FROM branch_messages WHERE branch_id=?2 AND position<?3 ORDER BY position",params![branch,source,position])?;
            tx.execute("INSERT INTO agent_grants(agent_id,can_spawn,remaining_spawns) VALUES (?1,1,1)",[&agent])?;
            tx.execute("INSERT INTO task_executions SELECT ?1,0,e.execution FROM task_executions e JOIN agents a ON a.id=e.agent_id AND a.task_epoch=e.task_epoch WHERE a.id=?2",params![agent,foreground])?;
            let r=record(&tx,&key,&request,&agent,"conversation_forked",json!({"branch_id":branch,"source_branch":source,"source_message":user_message,"workspace_unchanged":true}))?;tx.commit()?;Ok(r)
        }).await?
    }
    pub async fn activate_conversation(
        &self,
        id: &str,
        expected: BranchToken,
        target: &str,
        mode: ActivationMode,
    ) -> Result<Receipt> {
        validate_token(&expected)?;
        bounded(target, 128, "target branch")?;
        let (scope, key, target) = (self.scope.clone(), key(&self.scope, id)?, target.to_owned());
        let request =
            serde_json::to_string(&json!({"activation":expected,"target":target,"mode":mode}))?;
        self.store.db.call_raw(move|db|->Result<_>{let tx=db.transaction()?;
            super::client::authorize_root(&tx,&scope,&expected.root_id)?;
            if let Some(r)=repeat(&tx,&key,&request)?{return Ok(r)}check(&tx,&expected)?;
            let root=&expected.root_id;
            ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM conversation_branches WHERE id=?1 AND root_id=?2)",params![target,root],|r|r.get::<_,bool>(0))?,"branch outside conversation");
            if mode==ActivationMode::Cancel {
                tx.execute("UPDATE conversation_sessions SET pending_branch=NULL,pending_mode=NULL WHERE root_id=?1",[root])?;
                tx.execute("DELETE FROM branch_drain WHERE root_id=?1",[root])?;
                tx.execute("DELETE FROM temp.context_maintenance_drains WHERE root_id=?1",[root])?;
                tx.execute("DELETE FROM temp.activation_live WHERE root_id=?1",[root])?;
            } else {
                ensure!(!tx.query_row("SELECT pending_branch IS NOT NULL FROM conversation_sessions WHERE root_id=?1",[root],|r|r.get::<_,bool>(0))?,"activation already pending");
                tx.execute("UPDATE conversation_sessions SET pending_branch=?2,pending_mode=?3 WHERE root_id=?1",params![root,target,if mode==ActivationMode::Wait{"wait"}else{"stop"}])?;
                tx.execute("INSERT OR REPLACE INTO temp.activation_live VALUES (?1)",[root])?;
                tx.execute("INSERT INTO branch_drain SELECT ?1,a.id,a.task_epoch,a.task_attempt FROM agents a JOIN agent_branches b ON b.agent_id=a.id WHERE b.branch_id=?2 AND a.state IN ('ready','running','waiting_input','waiting_child','waiting_approval')",params![root,expected.branch_id])?;
                if mode==ActivationMode::Wait {
                    super::compaction::record_drain(&tx,root,&expected.branch_id)?;
                }
                if mode==ActivationMode::Stop {
                    let fg:String=tx.query_row("SELECT foreground_id FROM conversation_branches WHERE id=?1",[&expected.branch_id],|r|r.get(0))?;
                    super::cancel_subtree(&tx,&fg,true)?;
                }
            }
            let r=record(&tx,&key,&request,root,"conversation_activation_requested",json!({"expected":expected,"target":target,"mode":mode}))?;tx.commit()?;Ok(r)
        }).await?
    }
    /// Epoch and branch checks, target validation, input acceptance, and resumption
    /// are one transaction. A stale UI cannot send to a newly activated path.
    pub async fn submit_branch_input(
        &self,
        id: &str,
        expected: BranchToken,
        input: BranchInput,
    ) -> Result<Receipt> {
        validate_token(&expected)?;
        match &input {
            BranchInput::Send { target_id, text } | BranchInput::Steer { target_id, text } => {
                bounded(target_id, 128, "input target")?;
                bounded(text, crate::MAX_ORDINARY_MESSAGE_BYTES, "input")?
            }
            BranchInput::Resume => {}
        }
        let (scope, key) = (self.scope.clone(), key(&self.scope, id)?);
        let request = serde_json::to_string(&json!({"input":input,"expected":expected}))?;
        self.store.db.call_raw(move|db|->Result<_>{let tx=db.transaction()?;super::client::authorize_root(&tx,&scope,&expected.root_id)?;
            if let Some(r)=repeat(&tx,&key,&request)?{return Ok(r)}check(&tx,&expected)?;
            let root=&expected.root_id;
            let pending:bool=tx.query_row("SELECT pending_branch IS NOT NULL FROM conversation_sessions WHERE root_id=?1",[root],|r|r.get(0))?;
            let target=match &input{BranchInput::Send{target_id,..}|BranchInput::Steer{target_id,..}=>target_id.clone(),BranchInput::Resume=>tx.query_row("SELECT foreground_id FROM conversation_branches WHERE id=?1",[&expected.branch_id],|r|r.get(0))?};
            ensure!(branch(&tx,&target)?.as_deref()==Some(&expected.branch_id),"input target belongs to another branch");
            // WAIT may require an answer to an already admitted input wait. This
            // exception does not admit a new task, steering, or explicit Resume.
            if pending {ensure!(matches!(input,BranchInput::Send{..}) && tx.query_row("SELECT EXISTS(SELECT 1 FROM waits WHERE agent_id=?1 AND kind='input' UNION ALL SELECT 1 FROM agents WHERE id=?1 AND state='waiting_input')",[&target],|r|r.get::<_,bool>(0))?,"activation is draining; answer a pending question or Cancel activation");}
            match input{BranchInput::Send{text,..}=>{bounded(&text,crate::MAX_ORDINARY_MESSAGE_BYTES,"input")?;continue_foreground(&tx,&target)?;inbound(&tx,&target,None,&text,"send")?},BranchInput::Steer{text,..}=>{bounded(&text,crate::MAX_ORDINARY_MESSAGE_BYTES,"steering")?;inbound(&tx,&target,None,&text,"steer")?},BranchInput::Resume=>{}}
            super::compaction::resume_branch(&tx,&expected.branch_id)?;
            tx.execute("UPDATE conversation_sessions SET paused=0 WHERE root_id=?1",[root])?;
            let r=record(&tx,&key,&request,&target,"branch_input_accepted",json!({"branch":expected}))?;tx.commit()?;Ok(r)
        }).await?
    }
    /// Import a recorded result, never an executable worker or assignment. Exact
    /// source message identities/content, attempt and result run remain visible.
    pub async fn import_worker_findings(
        &self,
        id: &str,
        expected: BranchToken,
        worker: &str,
        epoch: i64,
        attempt: i64,
    ) -> Result<Receipt> {
        validate_token(&expected)?;
        bounded(worker, 128, "source worker")?;
        ensure!(epoch > 0 && attempt > 0, "invalid source task");
        let (scope, key, worker) = (self.scope.clone(), key(&self.scope, id)?, worker.to_owned());
        let request = json!({"import":worker,"epoch":epoch,"attempt":attempt,"expected":expected})
            .to_string();
        self.store.db.call_raw(move|db|->Result<_>{let tx=db.transaction()?;super::client::authorize_root(&tx,&scope,&expected.root_id)?;
            if let Some(r)=repeat(&tx,&key,&request)?{return Ok(r)}check(&tx,&expected)?;ensure!(!draining(&tx,&expected.root_id)?,"activation pending");
            let agent=get_agent(&tx,&worker)?;ensure!(agent.root_id==expected.root_id && agent.parent_id.is_some(),"worker outside conversation");
            let source_branch=branch(&tx,&worker)?.context("worker has no branch")?;
            let (status,text,run,generation):(String,String,Option<String>,i64)=tx.query_row("SELECT status,text,run_id,generation FROM task_results WHERE agent_id=?1 AND task_epoch=?2 AND task_attempt=?3",params![worker,epoch,attempt],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
            let sources = { let mut stmt=tx.prepare("SELECT m.id,m.agent_id,m.role,m.content,o.branch_id,o.task_epoch,o.task_attempt,o.generation,o.run_id FROM messages m JOIN message_origins o ON o.message_id=m.id WHERE o.agent_id=?1 AND o.task_epoch=?2 AND o.task_attempt=?3 ORDER BY m.id")?; stmt.query_map(params![worker,epoch,attempt],|r|Ok(json!({"message_id":r.get::<_,i64>(0)?,"agent_id":r.get::<_,String>(1)?,"role":r.get::<_,String>(2)?,"content":r.get::<_,String>(3)?,"branch_id":r.get::<_,String>(4)?,"task_epoch":r.get::<_,i64>(5)?,"task_attempt":r.get::<_,i64>(6)?,"generation":r.get::<_,i64>(7)?,"run_id":r.get::<_,Option<String>>(8)?})))?.collect::<rusqlite::Result<Vec<_>>>()? };
            let result=json!({"imported_worker_findings":{"source_branch":source_branch,"worker_id":worker,"task_epoch":epoch,"task_attempt":attempt,"result":{"status":status,"text":text,"run_id":run,"generation":generation},"messages":sources}}).to_string();
            bounded(&result,crate::MAX_ORDINARY_MESSAGE_BYTES,"imported findings")?;
            let fg:String=tx.query_row("SELECT foreground_id FROM conversation_branches WHERE id=?1",[&expected.branch_id],|r|r.get(0))?;
            inbound(&tx,&fg,None,&result,"imported_findings")?;
            let r=record(&tx,&key,&request,&fg,"worker_findings_imported",json!({"source_branch":source_branch,"worker_id":worker,"task_epoch":epoch,"task_attempt":attempt,"target_branch":expected.branch_id}))?;tx.commit()?;Ok(r)
        }).await?
    }
}
impl Store {
    pub(crate) async fn conversation_draining(&self, agent: &str) -> Result<bool> {
        let agent = agent.to_owned();
        self.db.call_raw(move |db| draining(db, &agent)).await?
    }
    pub(crate) async fn conversation_claim_allowed(&self, agent: &str) -> Result<bool> {
        let agent = agent.to_owned();
        self.db
            .call_raw(move |db| claim_allowed(db, &agent))
            .await?
    }
    /// Called after consuming joins, independently of result/fence publication.
    /// Remaining active entries include every retained, not-yet-joined worker.
    pub(crate) async fn sync_conversation_workers(&self, runs: Vec<String>) -> Result<()> {
        self.db
            .call_raw(move |db| -> Result<_> {
                let tx = db.transaction()?;
                let held = {
                    let mut s = tx.prepare("SELECT run_id FROM temp.conversation_worker_holds")?;
                    s.query_map([], |r| r.get::<_, String>(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?
                };
                for run in held {
                    if !runs.contains(&run) {
                        tx.execute(
                            "DELETE FROM temp.conversation_worker_holds WHERE run_id=?1",
                            [run],
                        )?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await?
    }
    /// Only intents explicitly requested in THIS process are progressed. A saved
    /// pending intent is inspectable on reopen, never automatically replayed.
    pub async fn progress_conversation_activation(&self) -> Result<usize> {
        self.db.call_raw(move|db|->Result<_>{let tx=db.transaction()?;
            let roots={let mut s=tx.prepare("SELECT s.root_id,s.branch_id,s.pending_branch FROM conversation_sessions s JOIN temp.activation_live l ON l.root_id=s.root_id WHERE pending_branch IS NOT NULL")?;s.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?};let mut n=0;
            for(root,old,new)in roots{
                if busy(&tx,&old)?{continue}tx.execute("UPDATE conversation_sessions SET branch_id=?2,epoch=epoch+1,paused=1,pending_branch=NULL,pending_mode=NULL WHERE root_id=?1",params![root,new])?;
                tx.execute("DELETE FROM branch_drain WHERE root_id=?1",[&root])?;
                tx.execute("DELETE FROM temp.context_maintenance_drains WHERE root_id=?1",[&root])?;
                tx.execute("DELETE FROM temp.activation_live WHERE root_id=?1",[&root])?;
                event(&tx,&root,"conversation_activated",json!({"branch_id":new,"previous_branch":old,"paused":true,"workspace_unchanged":true,"warning":"Conversation only; workspace unchanged. Uncertain external effects and old processes may remain; navigation does not resolve or contain them."}))?;n+=1;
            }tx.commit()?;Ok(n)
        }).await?
    }
}
