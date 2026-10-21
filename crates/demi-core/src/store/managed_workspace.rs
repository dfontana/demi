//! jj ownership and advisory lifecycle leases. All SQLite stays on its worker.
#[cfg(test)]
mod tests;
use super::*;
use crate::{
    managed_workspace::{
        ManagedRepository, ManagedWorkspace, WorkspaceAction, WorkspaceLease, WorkspaceOperation,
        WorkspaceState, valid_commit,
    },
    native_policy::NativeToolDispatch,
};

pub(super) fn init(db: &rusqlite::Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS managed_jj_repositories(
        repository TEXT PRIMARY KEY, descriptor TEXT NOT NULL, lease TEXT);
        CREATE TABLE IF NOT EXISTS managed_jj_workspaces(
        id TEXT PRIMARY KEY, root_id TEXT NOT NULL REFERENCES agents(id),
        repository TEXT NOT NULL REFERENCES managed_jj_repositories(repository),
        path TEXT NOT NULL UNIQUE, record TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS managed_jj_operations(
        invocation_id TEXT PRIMARY KEY REFERENCES invocations(id),
        repository TEXT NOT NULL REFERENCES managed_jj_repositories(repository),
        record TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS managed_jj_joined_users(
        run_id TEXT PRIMARY KEY REFERENCES runs(id));
        CREATE TABLE IF NOT EXISTS task_managed_workspaces(
        agent_id TEXT NOT NULL REFERENCES agents(id), task_epoch INTEGER NOT NULL,
        workspace_id TEXT NOT NULL REFERENCES managed_jj_workspaces(id),
        PRIMARY KEY(agent_id,task_epoch));",
    )?;
    // Opening the same-version Store performs no jj work. Preserve the original
    // intent and observations, classify abandoned leases as unknown, never replay.
    let rows = {
        let mut stmt = db.prepare("SELECT invocation_id,record FROM managed_jj_operations")?;
        stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (id, text) in rows {
        let mut op: WorkspaceOperation = serde_json::from_str(&text)?;
        if op.state == "intent" {
            op.state = "unknown".into();
            db.execute(
                "UPDATE managed_jj_operations SET record=?2 WHERE invocation_id=?1",
                params![id, serde_json::to_string(&op)?],
            )?;
            for mut w in workspaces(db)? {
                if w.id == op.action.workspace_id()
                    || matches!(&op.action,WorkspaceAction::Integrate{target_id,..} if target_id==&w.id)
                {
                    w.state = WorkspaceState::Unknown;
                    db.execute(
                        "UPDATE managed_jj_workspaces SET record=?2 WHERE id=?1",
                        params![w.id, serde_json::to_string(&w)?],
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn workspaces(db: &rusqlite::Connection) -> Result<Vec<ManagedWorkspace>> {
    let mut stmt = db.prepare("SELECT record FROM managed_jj_workspaces ORDER BY rowid")?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter()
        .map(|s| serde_json::from_str(&s).map_err(Into::into))
        .collect()
}
fn get(db: &rusqlite::Connection, id: &str, root: &str) -> Result<ManagedWorkspace> {
    let text: String = db
        .query_row(
            "SELECT record FROM managed_jj_workspaces WHERE id=?1 AND root_id=?2",
            params![id, root],
            |r| r.get(0),
        )
        .optional()?
        .context("managed_workspace_unowned")?;
    Ok(serde_json::from_str(&text)?)
}
fn belongs(cwd: &Path, repository: &ManagedRepository, spaces: &[ManagedWorkspace]) -> bool {
    cwd.starts_with(&repository.root)
        || spaces
            .iter()
            .any(|w| w.repository.store == repository.store && cwd.starts_with(&w.path))
}

/// Lifecycle coordination only. Ordinary shell and outside-cwd file access can
/// bypass it; it is not a global contention-prevention or OS authority boundary.
pub(super) fn execution_available(
    db: &rusqlite::Connection,
    execution: &crate::tasks::TaskExecution,
) -> Result<bool> {
    let spaces = workspaces(db)?;
    let mut stmt = db.prepare("SELECT r.descriptor,o.record FROM managed_jj_repositories r JOIN managed_jj_operations o ON o.invocation_id=r.lease")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (repo, operation) in rows {
        let repo: ManagedRepository = serde_json::from_str(&repo)?;
        let operation: WorkspaceOperation = serde_json::from_str(&operation)?;
        if matches!(operation.state.as_str(), "intent" | "unknown")
            && belongs(&execution.cwd, &repo, &spaces)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Explicit recovery must not mistake lost TEMP holds after a crash for proof
/// that old OS users have joined. Unknown leases and missing durable join proof
/// keep a managed directory unavailable; no lease/proof is changed here.
pub(super) fn recovery_execution_available(
    tx: &Transaction<'_>,
    execution: &crate::tasks::TaskExecution,
) -> Result<bool> {
    if !execution_available(tx, execution)? {
        return Ok(false);
    }
    let spaces = workspaces(tx)?;
    let mut stmt = tx.prepare("SELECT descriptor FROM managed_jj_repositories")?;
    let repositories = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for repository in repositories {
        let repository: ManagedRepository = serde_json::from_str(&repository)?;
        if belongs(&execution.cwd, &repository, &spaces) && no_users(tx, &repository, "").is_err() {
            return Ok(false);
        }
    }
    Ok(true)
}
/// Match host-observed shared repository identity as well as lexical workspace
/// membership. An unregistered linked jj workspace is not an outside directory.
pub(super) fn recovery_directory_available(
    tx: &Transaction<'_>,
    execution: &crate::tasks::TaskExecution,
    observed: Option<&ManagedRepository>,
) -> Result<bool> {
    if !recovery_execution_available(tx, execution)? {
        return Ok(false);
    }
    let mut stmt = tx.prepare("SELECT descriptor,lease FROM managed_jj_repositories")?;
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (text, lease) in rows {
        let repo: ManagedRepository = serde_json::from_str(&text)?;
        if observed.is_some_and(|o| o.store == repo.store || o.identity == repo.identity)
            && (lease.is_some() || no_users(tx, &repo, "").is_err())
        {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(super) fn check_assignment(
    db: &rusqlite::Connection,
    root: &str,
    execution: &crate::tasks::TaskExecution,
) -> Result<()> {
    ensure!(
        execution_available(db, execution)?,
        "managed_repository_busy"
    );
    for w in workspaces(db)? {
        if execution.cwd.starts_with(&w.path) {
            ensure!(
                w.origin.root_id == root && w.state == WorkspaceState::Ready,
                "managed_workspace_unavailable"
            );
        }
    }
    Ok(())
}
pub(super) fn assign(
    tx: &Transaction<'_>,
    agent: &str,
    epoch: i64,
    root: &str,
    execution: &crate::tasks::TaskExecution,
) -> Result<()> {
    check_assignment(tx, root, execution)?;
    for w in workspaces(tx)? {
        if execution.cwd.starts_with(&w.path) {
            tx.execute(
                "INSERT INTO task_managed_workspaces VALUES (?1,?2,?3)",
                params![agent, epoch, w.id],
            )?;
        }
    }
    Ok(())
}

fn no_users(tx: &Transaction<'_>, repository: &ManagedRepository, exclude: &str) -> Result<()> {
    let spaces = workspaces(tx)?;
    // Runs claimed before binding still have their accepted task execution.
    let mut stmt = tx.prepare(
        "SELECT a.id,a.task_epoch FROM agents a WHERE a.state='running' AND a.active_run<>?1",
    )?;
    let agents = stmt
        .query_map([exclude], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, epoch) in agents {
        let role:Option<String> = tx.query_row("SELECT json_extract(context,'$.role') FROM native_run_contexts WHERE run_id=(SELECT active_run FROM agents WHERE id=?1)",[&id],|r|r.get(0)).optional()?;
        // Conversational foreground inspection must not be parked behind jj.
        if role.as_deref() == Some("emissary") {
            continue;
        }
        let mut execution = tasks::execution_at(tx, &id, epoch)?;
        if execution.is_none() {
            let parent: Option<(String,i64)> = tx.query_row("SELECT p.id,p.task_epoch FROM agents a JOIN agents p ON p.id=a.parent_id WHERE a.id=?1",[&id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
            if let Some((parent, epoch)) = parent {
                execution = tasks::execution_at(tx, &parent, epoch)?;
            }
        }
        if let Some(execution) = execution {
            ensure!(
                !belongs(&execution.cwd, repository, &spaces),
                "managed_repository_in_use"
            );
        }
    }
    // A process crash loses TEMP holds, not the possibility of a surviving shell.
    // Only a durable joined finalizer is proof that this old harness user stopped;
    // a timeout, recovered agent state, or missing output artifact is not proof.
    let mut interrupted = tx.prepare("SELECT c.context FROM invocations i JOIN native_run_contexts c ON c.run_id=i.run_id WHERE i.run_id<>?1 AND i.state IN ('started','unknown') AND json_extract(i.intent,'$.class')='unsafe' AND json_extract(i.intent,'$.version')=?2 AND NOT EXISTS(SELECT 1 FROM temp.effect_worker_holds h WHERE h.run_id=i.run_id) AND NOT EXISTS(SELECT 1 FROM managed_jj_joined_users j WHERE j.run_id=i.run_id)")?;
    let contexts = interrupted
        .query_map(params![exclude, crate::native_policy::VERSION], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for text in contexts {
        let context: crate::native_policy::NativeTaskContext = serde_json::from_str(&text)?;
        ensure!(
            !belongs(&context.execution.cwd, repository, &spaces),
            "managed_repository_interrupted_user"
        );
    }
    let mut stmt = tx.prepare("SELECT c.context FROM temp.effect_worker_holds h JOIN native_run_contexts c ON c.run_id=h.run_id WHERE h.run_id<>?1")?;
    let rows = stmt
        .query_map([exclude], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for text in rows {
        let context: crate::native_policy::NativeTaskContext = serde_json::from_str(&text)?;
        ensure!(
            !belongs(&context.execution.cwd, repository, &spaces),
            "managed_repository_worker_unjoined"
        );
    }
    Ok(())
}
pub(super) fn interrupt_operation(db: &rusqlite::Connection, id: &str) -> Result<()> {
    let text: Option<String> = db
        .query_row(
            "SELECT record FROM managed_jj_operations WHERE invocation_id=?1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(text) = text else {
        return Ok(());
    };
    let mut op: WorkspaceOperation = serde_json::from_str(&text)?;
    if op.state != "intent" {
        return Ok(());
    }
    op.state = "unknown".into();
    db.execute(
        "UPDATE managed_jj_operations SET record=?2 WHERE invocation_id=?1",
        params![id, serde_json::to_string(&op)?],
    )?;
    for mut w in workspaces(db)? {
        if w.id == op.action.workspace_id()
            || matches!(&op.action,WorkspaceAction::Integrate { target_id, .. } if target_id == &w.id)
        {
            w.state = WorkspaceState::Unknown;
            db.execute(
                "UPDATE managed_jj_workspaces SET record=?2 WHERE id=?1",
                params![w.id, serde_json::to_string(&w)?],
            )?;
        }
    }
    Ok(())
}
fn validate_repository(repo: &ManagedRepository) -> Result<()> {
    crate::tasks::TaskExecution {
        cwd: repo.root.clone(),
    }
    .validate()?;
    crate::tasks::TaskExecution {
        cwd: repo.store.clone(),
    }
    .validate()?;
    Ok(())
}

impl Store {
    /// A bounded exact-ID inspection; no jj or filesystem work on reopen/status.
    pub async fn managed_workspace(&self, root: &str, id: &str) -> Result<ManagedWorkspace> {
        let (root, id) = (root.to_owned(), id.to_owned());
        self.db.call_raw(move |db| get(db, &id, &root)).await?
    }
    pub async fn managed_workspace_operation(
        &self,
        root: &str,
        id: &str,
    ) -> Result<Option<WorkspaceOperation>> {
        let (root, id) = (root.to_owned(), id.to_owned());
        self.db.call_raw(move |db| -> Result<_> {
            let text: Option<String> = db.query_row("SELECT o.record FROM managed_jj_operations o JOIN invocations i ON i.id=o.invocation_id JOIN agents a ON a.id=i.agent_id WHERE o.invocation_id=?1 AND a.root_id=?2", params![id,root], |r|r.get(0)).optional()?;
            text.map(|s|serde_json::from_str(&s).map_err(Into::into)).transpose()
        }).await?
    }

    /// Commit exact typed ownership/intent and win the repository lease BEFORE
    /// launching jj. This does not report effect completion or hold a transaction
    /// across process waits. Unknown prior operations keep the lease fail-closed.
    pub async fn begin_managed_workspace_operation(
        &self,
        dispatch: &NativeToolDispatch,
        repository: ManagedRepository,
        action: WorkspaceAction,
    ) -> Result<WorkspaceLease> {
        ensure!(
            Arc::ptr_eq(&self.identity, &dispatch.run.policy.identity),
            "wrong_store_authority"
        );
        validate_repository(&repository)?;
        let (run, id) = (dispatch.run.clone(), dispatch.invocation_id.clone());
        let operation = self
            .db
            .call_raw(move |db| -> Result<WorkspaceOperation> {
                let tx = db.transaction()?;
                ensure!(
                    native_policy::live(&tx, &run.context)?
                        && ledger::lookup(&tx, &id)?
                            .is_some_and(|i| i.state == crate::InvocationState::Started),
                    "managed_operation_fenced"
                );
                let call = native_policy::validate_receipt(&tx, &run, &id)?
                    .context("missing native call")?;
                ensure!(
                    call.name == "jj_workspace"
                        && run
                            .context
                            .role
                            .allows(crate::native_policy::NativeAccess::Work),
                    "managed_operation_denied"
                );
                let key = repository.store.to_str().context("invalid repository")?;
                let existing: Option<String> = tx
                    .query_row(
                        "SELECT descriptor FROM managed_jj_repositories WHERE repository=?1",
                        [key],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(text) = existing {
                    let prior: ManagedRepository = serde_json::from_str(&text)?;
                    ensure!(prior == repository, "managed_repository_substituted");
                } else {
                    tx.execute(
                        "INSERT INTO managed_jj_repositories VALUES (?1,?2,NULL)",
                        params![key, serde_json::to_string(&repository)?],
                    )?;
                }
                ensure!(
                    tx.query_row(
                        "SELECT lease IS NULL FROM managed_jj_repositories WHERE repository=?1",
                        [key],
                        |r| r.get::<_, bool>(0)
                    )?,
                    "managed_repository_busy_or_unknown"
                );
                no_users(&tx, &repository, &run.context.run_id)?;
                match &action {
                    WorkspaceAction::Create { workspace: w } => {
                        ensure!(
                            w.repository == repository
                                && w.origin == run.context
                                && w.state == WorkspaceState::Creating
                                && valid_commit(&w.base_commit)
                                && w.result_commit.is_none()
                                && w.result_origin.is_none()
                                && w.identity.is_none()
                                && w.path.parent() == Some(w.owned_parent.as_path()),
                            "invalid managed ownership"
                        );
                        ensure!(
                            tx.query_row(
                                "SELECT count(*) < 256 FROM managed_jj_workspaces",
                                [],
                                |r| r.get::<_, bool>(0)
                            )?,
                            "managed_workspace_limit"
                        );
                        bounded(&w.id, 64, "workspace id")?;
                        bounded(&w.name, 80, "workspace name")?;
                        crate::tasks::TaskExecution {
                            cwd: w.path.clone(),
                        }
                        .validate()?;
                        tx.execute(
                            "INSERT INTO managed_jj_workspaces VALUES (?1,?2,?3,?4,?5)",
                            params![
                                w.id,
                                run.context.root_id,
                                key,
                                w.path.to_str(),
                                serde_json::to_string(w)?
                            ],
                        )?;
                    }
                    _ => {
                        let w = get(&tx, action.workspace_id(), &run.context.root_id)?;
                        ensure!(w.repository == repository, "managed_repository_mismatch");
                        match &action {
                            WorkspaceAction::Collect { validation, .. } => {
                                ensure!(
                                    w.state == WorkspaceState::Ready && w.result_commit.is_none(),
                                    "managed_workspace_not_collectable"
                                );
                                bounded(validation, 2048, "validation evidence")?;
                            }
                            WorkspaceAction::Cleanup { .. } => ensure!(
                                w.state == WorkspaceState::Collected && w.result_commit.is_some(),
                                "managed_cleanup_requires_retained_result"
                            ),
                            WorkspaceAction::Integrate {
                                target_id,
                                expected_target_commit,
                                ..
                            } => {
                                let target =
                                    get(&tx, target_id, &run.context.root_id).map_err(|_| {
                                        anyhow::anyhow!("managed_integration_requires_owned_target")
                                    })?;
                                ensure!(
                                    w.state == WorkspaceState::Collected
                                        && w.result_commit.is_some()
                                        && target.repository == repository
                                        && target.state == WorkspaceState::Ready
                                        && target.id != w.id,
                                    "managed_integration_requires_owned_target"
                                );
                                ensure!(
                                    valid_commit(expected_target_commit)
                                        && target.head_commit.as_ref()
                                            == Some(expected_target_commit),
                                    "managed_target_mismatch"
                                );
                            }
                            _ => unreachable!(),
                        }
                    }
                }
                let operation = WorkspaceOperation {
                    invocation_id: id.clone(),
                    origin: run.context.clone(),
                    repository: repository.clone(),
                    action,
                    state: "intent".into(),
                    observations: vec![],
                };
                tx.execute(
                    "INSERT INTO managed_jj_operations VALUES (?1,?2,?3)",
                    params![id, key, serde_json::to_string(&operation)?],
                )?;
                tx.execute(
                    "UPDATE managed_jj_repositories SET lease=?2 WHERE repository=?1",
                    params![key, id],
                )?;
                event(
                    &tx,
                    &run.context.agent_id,
                    "managed_workspace_intent",
                    json!({"invocation_id":id,"workspace_id":operation.action.workspace_id()}),
                )?;
                tx.commit()?;
                Ok(operation)
            })
            .await??;
        Ok(WorkspaceLease {
            operation,
            identity: self.identity.clone(),
        })
    }

    /// Record bounded subprocess observations while preserving the original
    /// intent. Evidence never silently resolves an interrupted effect.
    pub async fn observe_managed_workspace_operation(
        &self,
        lease: &WorkspaceLease,
        observation: Value,
    ) -> Result<()> {
        ensure!(
            Arc::ptr_eq(&self.identity, &lease.identity),
            "wrong_store_authority"
        );
        let id = lease.operation.invocation_id.clone();
        self.db
            .call_raw(move |db| -> Result<()> {
                let text: String = db.query_row(
                    "SELECT record FROM managed_jj_operations WHERE invocation_id=?1",
                    [&id],
                    |r| r.get(0),
                )?;
                let mut op: WorkspaceOperation = serde_json::from_str(&text)?;
                ensure!(op.state == "intent", "managed operation no longer active");
                op.observations.push(observation);
                ensure!(
                    serde_json::to_vec(&op.observations)?.len() <= 12 * 1024,
                    "managed observation limit"
                );
                db.execute(
                    "UPDATE managed_jj_operations SET record=?2 WHERE invocation_id=?1",
                    params![id, serde_json::to_string(&op)?],
                )?;
                Ok(())
            })
            .await?
    }

    /// ONLY after all external workers have joined. Refusal is allowed only if
    /// no mutating jj command was launched. Otherwise failure/cancellation is
    /// unknown and retains the lease; no expiry, scavenging, or automatic replay.
    pub async fn finish_managed_workspace_operation(
        &self,
        dispatch: &NativeToolDispatch,
        lease: WorkspaceLease,
        updates: Vec<ManagedWorkspace>,
        observed: bool,
        refused_before_effect: bool,
    ) -> Result<bool> {
        ensure!(
            Arc::ptr_eq(&self.identity, &dispatch.run.policy.identity),
            "wrong_store_authority"
        );
        ensure!(
            Arc::ptr_eq(&self.identity, &lease.identity)
                && dispatch.invocation_id == lease.operation.invocation_id,
            "managed receipt mismatch"
        );
        let run = dispatch.run.clone();
        self.db
            .call_raw(move |db| -> Result<bool> {
                let tx = db.transaction()?;
                let id = &lease.operation.invocation_id;
                ensure!(
                    *id == format!("native-task:{}", run.context.run_id),
                    "managed receipt mismatch"
                );
                let text: String = tx.query_row(
                    "SELECT record FROM managed_jj_operations WHERE invocation_id=?1",
                    [id],
                    |r| r.get(0),
                )?;
                let mut op: WorkspaceOperation = serde_json::from_str(&text)?;
                ensure!(
                    op.state == "intent" && op.origin == run.context,
                    "managed operation changed"
                );
                let live = native_policy::live(&tx, &run.context)?
                    && ledger::lookup(&tx, id)?
                        .is_some_and(|i| i.state == crate::InvocationState::Started);
                let publish = live && observed;
                op.state = if publish {
                    "observed"
                } else if live && refused_before_effect {
                    "refused"
                } else {
                    "unknown"
                }
                .into();
                if publish {
                    ensure!(
                        updates.len() == 1,
                        "managed operation requires exact update"
                    );
                    for w in updates {
                        let expected = match &op.action {
                            WorkspaceAction::Integrate { target_id, .. } => target_id.as_str(),
                            _ => op.action.workspace_id(),
                        };
                        ensure!(w.id == expected, "unrelated managed update");
                        let prior = get(&tx, &w.id, &run.context.root_id)?;
                        ensure!(
                            w.origin == prior.origin
                                && w.repository == prior.repository
                                && w.path == prior.path
                                && w.name == prior.name
                                && w.owned_parent == prior.owned_parent
                                && w.base_commit == prior.base_commit
                                && (prior.identity.is_none()
                                    || (w.identity == prior.identity
                                        && w.parent_identity == prior.parent_identity))
                                && (prior.result_commit.is_none()
                                    || (w.result_commit == prior.result_commit
                                        && w.result_origin == prior.result_origin
                                        && w.validation == prior.validation
                                        && w.conflicts == prior.conflicts
                                        && w.head_commit == prior.head_commit)),
                            "managed ownership changed"
                        );
                        ensure!(
                            w.identity.is_some()
                                && w.parent_identity.is_some()
                                && w.head_commit.as_deref().is_some_and(valid_commit)
                                && w.conflicts.is_some(),
                            "incomplete managed observation"
                        );
                        match &op.action {
                            WorkspaceAction::Create { .. } => ensure!(
                                w.state == WorkspaceState::Ready
                                    && w.result_commit.is_none()
                                    && w.result_origin.is_none(),
                                "invalid create observation"
                            ),
                            WorkspaceAction::Collect { validation, .. } => ensure!(
                                w.state == WorkspaceState::Collected
                                    && w.result_commit == w.head_commit
                                    && w.result_origin.as_ref() == Some(&op.origin)
                                    && w.validation.as_ref() == Some(validation),
                                "invalid collection observation"
                            ),
                            WorkspaceAction::Integrate { .. } => ensure!(
                                w.state == WorkspaceState::Ready
                                    && w.result_commit.is_none()
                                    && w.result_origin.is_none(),
                                "invalid integration observation"
                            ),
                            WorkspaceAction::Cleanup { .. } => ensure!(
                                w.state == WorkspaceState::Forgotten,
                                "invalid cleanup observation"
                            ),
                        }
                        if let Some(result) = &w.result_commit {
                            ensure!(valid_commit(result), "invalid result commit");
                        }
                        tx.execute(
                            "UPDATE managed_jj_workspaces SET record=?2 WHERE id=?1",
                            params![w.id, serde_json::to_string(&w)?],
                        )?;
                    }
                } else if op.state == "refused" {
                    if let WorkspaceAction::Create { .. } = &op.action {
                        let mut w = get(&tx, op.action.workspace_id(), &run.context.root_id)?;
                        w.state = WorkspaceState::Refused;
                        tx.execute(
                            "UPDATE managed_jj_workspaces SET record=?2 WHERE id=?1",
                            params![w.id, serde_json::to_string(&w)?],
                        )?;
                    }
                } else if op.state == "unknown" {
                    let mut ids = vec![op.action.workspace_id().to_owned()];
                    if let WorkspaceAction::Integrate { target_id, .. } = &op.action {
                        ids.push(target_id.clone());
                    }
                    for id in ids {
                        let mut w = get(&tx, &id, &run.context.root_id)?;
                        w.state = WorkspaceState::Unknown;
                        tx.execute(
                            "UPDATE managed_jj_workspaces SET record=?2 WHERE id=?1",
                            params![id, serde_json::to_string(&w)?],
                        )?;
                    }
                }
                tx.execute(
                    "UPDATE managed_jj_operations SET record=?2 WHERE invocation_id=?1",
                    params![id, serde_json::to_string(&op)?],
                )?;
                if op.state != "unknown" {
                    tx.execute(
                        "UPDATE managed_jj_repositories SET lease=NULL WHERE lease=?1",
                        [id],
                    )?;
                }
                event(
                    &tx,
                    &run.context.agent_id,
                    "managed_workspace_observed",
                    json!({"invocation_id":id,"state":op.state}),
                )?;
                tx.commit()?;
                Ok(publish)
            })
            .await?
    }
}
