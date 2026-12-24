//! An advisory snapshot. Never acquire a coordination permit, start an actor,
//! run jj, or reconcile anything here. Remove still checks its own gates.

use demi_protocol::agent::{CleanupNext, CleanupPlan, CleanupWorkspace, WorkspaceReq};
use demi_protocol::authority::{ProjectAuthority, ProjectHandler};

use super::{
    AgentId, AgentRecord, Daemon, Lifecycle, RemoveWorkspace, Role, RpcError, WorkspaceRecord,
    authorize_remove_workspace, is_in_subtree, refused, removal_workspace, visible_agent,
};
use crate::registry::WorkspaceState;
use crate::util::Result;

pub(super) fn plan(
    d: &Daemon,
    caller: Option<&AgentId>,
    target: AgentId,
) -> std::result::Result<CleanupPlan, RpcError> {
    let caller = caller.ok_or_else(not_visible)?;
    let rec = exact_descendant(d, caller, &target)?;
    let from = d.reg.authority(caller).map_err(|_| unavailable())?;
    let to = d.reg.authority(&target).map_err(|_| unavailable())?;
    let ws = removal_workspace(d, &rec).ok();
    let workspace = match &ws {
        Some(None) => CleanupWorkspace::Unmanaged,
        Some(Some(ws)) if ws.creator_id.as_ref() == Some(&target) => CleanupWorkspace::Created,
        Some(Some(ws)) if ws.creator_id.is_some() => CleanupWorkspace::Joined,
        _ => CleanupWorkspace::Unknown,
    };
    let next = next_step(d, caller, &rec, ws.as_ref(), from.as_ref(), to.as_ref())
        .unwrap_or(CleanupNext::Refresh);

    // Callers may have resolved a name in a prior RPC. Never reuse that
    // authority; recheck the exact id and scope before exposing this snapshot.
    let current = exact_descendant(d, caller, &target)?;
    let unchanged = current.parent_id == rec.parent_id
        && current.lifecycle == rec.lifecycle
        && current.stop_intent.is_some() == rec.stop_intent.is_some()
        && current.workspace_id == rec.workspace_id
        && current.spec.workspace == rec.spec.workspace
        && d.reg.authority(caller).is_ok_and(|a| a == from)
        && d.reg.authority(&target).is_ok_and(|a| a == to)
        && removal_workspace(d, &current).ok() == ws;
    exact_descendant(d, caller, &target)?;
    let (workspace, next) = if unchanged {
        (workspace, next)
    } else {
        (CleanupWorkspace::Unknown, CleanupNext::Refresh)
    };
    Ok(CleanupPlan {
        agent_id: target,
        workspace,
        next,
    })
}

fn not_visible() -> RpcError {
    refused("cleanup_plan requires an exact visible descendant")
}

fn unavailable() -> RpcError {
    refused("cleanup plan unavailable; refresh and inspect again")
}

fn exact_descendant(
    d: &Daemon,
    caller: &AgentId,
    target: &AgentId,
) -> std::result::Result<AgentRecord, RpcError> {
    // Do not distinguish an unknown id from a peer, another tree, or an
    // owner-held descendant. None is a usable target for this tool.
    if caller == target || !is_in_subtree(d, caller, target, false).unwrap_or(false) {
        return Err(not_visible());
    }
    visible_agent(d, Some(caller), target).map_err(|_| not_visible())
}

fn next_step(
    d: &Daemon,
    caller: &AgentId,
    rec: &AgentRecord,
    ws: Option<&Option<WorkspaceRecord>>,
    from: Option<&ProjectAuthority>,
    to: Option<&ProjectAuthority>,
) -> Result<CleanupNext> {
    use CleanupNext::*;

    // Non-root directors are not removable by the actor. No project record
    // or pending note is returned by this advisory check.
    if rec.role == Role::Director || project_hold(d, caller, &rec.id, from, to)? {
        return Ok(ProjectHold);
    }
    if rec.stop_intent.is_some()
        || matches!(
            rec.lifecycle,
            Lifecycle::Starting | Lifecycle::Queued | Lifecycle::Running | Lifecycle::Attached
        )
        || d.rpc_live(&rec.id)?
        || d.reg.lease(&rec.id)?.is_some_and(|l| l.active())
        || unresolved_writer_fence(d, &rec.id)?
    {
        return Ok(SettleWriter);
    }
    // panel::fenced can clear a proven-stopped intent; we only observe.
    if let Some((agent, launch, _)) = d.reg.panel_intent()?
        && agent == rec.id
        && crate::writer::proof(
            &d.cfg.paths.agent_dir(&agent),
            &format!("headless-{launch}"),
        )
        .map_err(|_| "could not read panel writer proof")?
        .is_none()
    {
        return Ok(SettleWriter);
    }
    if d.reg
        .agents()?
        .iter()
        .any(|a| a.parent_id.as_ref() == Some(&rec.id))
    {
        return Ok(RemoveChildren);
    }

    match ws {
        Some(Some(ws)) => workspace_step(d, caller, rec, ws),
        Some(None) => Ok(RemoveKeep),
        None => Ok(ReviewWorkspace),
    }
}

/// Observe the durable may-start fence without opening or acquiring the
/// writer lock. This is not proof that the session is free; remove probes
/// the actual lock and rechecks the fence under its ordinary rules.
fn unresolved_writer_fence(d: &Daemon, id: &AgentId) -> Result<bool> {
    let dir = d.cfg.paths.agent_dir(id);
    let unreadable = |_| "could not read writer fence or proof";
    let Some(generation) = crate::writer::active_generation(&dir).map_err(unreadable)? else {
        return Ok(false);
    };
    Ok(crate::writer::proof(&dir, &generation)
        .map_err(unreadable)?
        .is_none())
}

fn project_hold(
    d: &Daemon,
    caller: &AgentId,
    target: &AgentId,
    from: Option<&ProjectAuthority>,
    to: Option<&ProjectAuthority>,
) -> Result<bool> {
    let Some(to) = to else { return Ok(false) };
    if to.lead_id == *target
        && (to.handler == ProjectHandler::Owner || d.reg.pending_project_note(target)?.is_some())
    {
        return Ok(true);
    }
    // Mirror only the visible, durable private-run gate. Do not take a permit
    // to inspect transient admission; the real remove RPC can still refuse.
    let internal = from.is_some_and(|a| a.lead_id == to.lead_id);
    Ok(to.handler == ProjectHandler::Director
        && (internal && d.reg.protected_work(caller)?) != d.reg.protected_work(target)?)
}

fn workspace_step(
    d: &Daemon,
    caller: &AgentId,
    rec: &AgentRecord,
    ws: &WorkspaceRecord,
) -> Result<CleanupNext> {
    use CleanupNext::*;

    // Use the actual workspace authority policy, including the special case
    // of a director's own direct isolated creator. Do not surface its errors,
    // which may include ids or paths the caller does not otherwise see.
    let permits = |choice| authorize_remove_workspace(d, None, Some(caller), rec, choice).is_ok();
    if permits(RemoveWorkspace::Keep) {
        return Ok(RemoveKeep);
    }
    if ws.creator_id.as_ref() != Some(&rec.id) || !permits(RemoveWorkspace::Forget) {
        return Ok(AskLeadOrOwner);
    }
    // Missing or uncertain owner metadata and failed leftovers are not a
    // deletion recipe. The existing removal path performs the actual store,
    // registration, checkout and cache checks.
    if rec.workspace_id.as_ref() != Some(&ws.id)
        || matches!(rec.spec.workspace, Some(WorkspaceReq::Join { .. }))
    {
        return Ok(ReviewWorkspace);
    }
    let path = std::fs::symlink_metadata(&ws.path);
    match ws.state {
        WorkspaceState::Active => {
            if !path.is_ok_and(|metadata| metadata.is_dir())
                || crate::workspace::validate_owned_path(
                    &d.cfg.paths.workspaces(),
                    &ws.into(),
                    ws.owned,
                )
                .is_err()
                || d.reg.row(rec)?.workspace_stale
            {
                return Ok(ReviewWorkspace);
            }
        }
        WorkspaceState::Creating | WorkspaceState::Failed | WorkspaceState::Forgotten => {
            if !path.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                return Ok(ReviewWorkspace);
            }
        }
    }
    if !d.workspace_users(ws, Some(&rec.id), true)?.is_empty() {
        // Includes dormant and cross-tree users. Give the same guidance as
        // stale or uncertain workspace state, not a signal about their presence.
        return Ok(ReviewWorkspace);
    }
    Ok(PreserveThenRemoveForget)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::test_support::{director_record, record, scratch_daemon};
    use crate::{attach, writer};
    use serde_json::json;

    fn child(d: &Daemon, name: &str, parent: &AgentRecord) -> AgentRecord {
        let mut rec = record(name.into());
        rec.parent_id = Some(parent.id.clone());
        rec.spec.parent_id.clone_from(&rec.parent_id);
        rec.depth = parent.depth + 1;
        d.reg.insert_agent(&rec).unwrap();
        rec
    }

    fn check(d: &Daemon, caller: &AgentRecord, target: &AgentRecord) -> CleanupNext {
        plan(d, Some(&caller.id), target.id.clone()).unwrap().next
    }

    #[tokio::test]
    async fn exact_scope_is_rechecked_after_a_project_is_taken() {
        use super::super::{ClientKind, call, rpc_method};

        let (_tmp, d) = scratch_daemon();
        let root = director_record("director".into());
        let peer = director_record("peer".into());
        d.reg.insert_agent(&root).unwrap();
        d.reg.insert_agent(&peer).unwrap();
        let lead = child(&d, "lead", &root);
        let worker = child(&d, "worker", &lead);
        let sibling = child(&d, "sibling", &lead);
        let rpc = |caller: Option<AgentId>, target: AgentId| {
            call(
                &d,
                rpc_method::AGENTS_CLEANUP_PLAN,
                json!({"id":target}),
                caller,
                Some(ClientKind::Bridge),
            )
        };
        assert_eq!(
            rpc(Some(root.id.clone()), worker.id.clone()).await.unwrap(),
            json!({"agentId":worker.id,"workspace":"unmanaged","next":"removeKeep"}),
        );
        let refused = rpc(None, worker.id.clone()).await.unwrap_err().message;
        for (caller, target) in [
            (&peer.id, &worker.id),
            (&worker.id, &sibling.id),
            (&worker.id, &lead.id),
            (&worker.id, &worker.id),
            (&root.id, &AgentId::from("absent")),
        ] {
            assert_eq!(
                rpc(Some(caller.clone()), target.clone())
                    .await
                    .unwrap_err()
                    .message,
                refused
            );
        }
        // Take after a successful inspection (the earlier id is now stale
        // authority for this caller even though the agent still exists).
        call(
            &d,
            rpc_method::PROJECT_TAKE_QUIET,
            json!({"leadId":lead.id,"directorId":root.id,"expectedRevision":0,"operationId":crate::util::ulid()}),
            None,
            Some(ClientKind::Tui),
        )
        .await
        .unwrap();
        assert_eq!(
            rpc(Some(root.id.clone()), worker.id.clone())
                .await
                .unwrap_err()
                .message,
            refused
        );
        assert_eq!(check(&d, &lead, &worker), CleanupNext::RemoveKeep);
        assert!(d.existing_handle(&worker.id).is_none());
        assert!(!d.cfg.paths.agent_dir(&worker.id).exists());
    }

    #[tokio::test]
    async fn writer_lease_panel_and_children_block_advice_without_repairing_state() {
        let (_tmp, d) = scratch_daemon();
        let root = director_record("director".into());
        d.reg.insert_agent(&root).unwrap();
        let target = child(&d, "target", &root);
        let blocker = child(&d, "child", &target);
        assert_eq!(check(&d, &root, &target), CleanupNext::RemoveChildren);
        d.reg
            .set_lifecycle(&target.id, &Lifecycle::Running)
            .unwrap();
        assert_eq!(check(&d, &root, &target), CleanupNext::SettleWriter);
        d.reg
            .set_lifecycle(&target.id, &Lifecycle::Parked { auto: None })
            .unwrap();

        let dir = d.cfg.paths.agent_dir(&target.id);
        std::fs::create_dir_all(&dir).unwrap();
        let lock = writer::try_lock(&dir).unwrap();
        // A bare lock alone is not observed by this advisory call. The
        // recorded may-start fence then blocks, even after the lock is gone.
        assert_eq!(check(&d, &root, &target), CleanupNext::RemoveChildren);
        writer::arm(&lock, &dir, "headless-1").unwrap();
        drop(lock);
        assert_eq!(check(&d, &root, &target), CleanupNext::SettleWriter);
        assert!(writer::proof(&dir, "headless-1").unwrap().is_none());
        let lock = writer::try_lock(&dir).unwrap();
        writer::resolve(&lock, &dir, "headless-1", writer::Proof::NoSpawn).unwrap();
        drop(lock);

        let mut lease = attach::Lease::new(&d.cfg, &target, false);
        d.reg.save_lease(&target.id, &lease).unwrap();
        assert_eq!(check(&d, &root, &target), CleanupNext::SettleWriter);
        assert!(d.reg.lease(&target.id).unwrap().unwrap().active());
        lease.status.state = demi_protocol::attach::LeaseState::Completed;
        d.reg
            .save_lease_with_proof(&target.id, &lease, true)
            .unwrap();

        assert!(d.reg.begin_panel_intent(&target.id, 2, "panel").unwrap());
        assert_eq!(check(&d, &root, &target), CleanupNext::SettleWriter);
        let lock = writer::try_lock(&dir).unwrap();
        writer::arm(&lock, &dir, "headless-2").unwrap();
        writer::resolve(&lock, &dir, "headless-2", writer::Proof::NoSpawn).unwrap();
        drop(lock);
        assert_eq!(check(&d, &root, &target), CleanupNext::RemoveChildren);
        assert_eq!(
            d.reg.panel_intent().unwrap(),
            Some((target.id.clone(), 2, "panel".into()))
        );
        assert!(d.reg.require_agent(&blocker.id).is_ok());
        assert!(d.existing_handle(&target.id).is_none());
    }

    #[tokio::test]
    async fn creator_scope_joiners_stale_and_hidden_workspace_users_are_distinct() {
        let (tmp, d) = scratch_daemon();
        let root = director_record("director".into());
        let peer = director_record("peer".into());
        d.reg.insert_agent(&root).unwrap();
        assert_eq!(d.reg.primary_director().unwrap().unwrap().id, root.id);
        d.reg.insert_agent(&peer).unwrap();
        let lead = child(&d, "lead", &root);
        let parent = child(&d, "parent", &lead);
        let mut creator = record("creator".into());
        creator.parent_id = Some(parent.id.clone());
        creator.spec.workspace = Some(WorkspaceReq::Isolated { base: None });
        let repo = tmp.path().canonicalize().unwrap();
        let id = demi_protocol::ids::WorkspaceId::from("workspace");
        let ws = WorkspaceRecord {
            path: d
                .cfg
                .paths
                .workspaces()
                .join(crate::workspace::repo_slug(&repo))
                .join(&id.0),
            id,
            repo_root: repo.clone(),
            jj_name: "demi-creator".into(),
            base: "trunk()".into(),
            base_commit: None,
            colocated: None,
            source_root: Some(repo),
            creator_id: Some(creator.id.clone()),
            project_lead_id: Some(lead.id.clone()),
            owned: false,
            state: WorkspaceState::Active,
        };
        creator.workspace_id = Some(ws.id.clone());
        d.reg.insert_agent(&creator).unwrap();
        assert_eq!(check(&d, &lead, &creator), CleanupNext::ReviewWorkspace);
        d.reg.insert_workspace(&ws).unwrap();
        assert_eq!(check(&d, &lead, &creator), CleanupNext::ReviewWorkspace);
        std::fs::create_dir_all(&ws.path).unwrap();
        // An existing directory and an Active row alone do not establish
        // ownership. Insertion records intent with owned=0.
        assert_eq!(check(&d, &lead, &creator), CleanupNext::ReviewWorkspace);
        d.reg.set_workspace_created(&ws.id, false).unwrap();
        assert_eq!(check(&d, &parent, &creator), CleanupNext::AskLeadOrOwner);
        assert_eq!(
            check(&d, &lead, &creator),
            CleanupNext::PreserveThenRemoveForget
        );
        d.reg.set_workspace_stale(&ws.id, true);
        assert_eq!(check(&d, &lead, &creator), CleanupNext::ReviewWorkspace);
        d.reg.set_workspace_stale(&ws.id, false);

        let mut joined = record("joined".into());
        joined.parent_id = Some(parent.id.clone());
        joined.spec.workspace = Some(WorkspaceReq::Join {
            workspace_id: ws.id.clone(),
        });
        // A not-yet-assigned Join intent counts as a user, even without a
        // workspace id on the row. Its parent can still remove only the row.
        d.reg.insert_agent(&joined).unwrap();
        let p = plan(&d, Some(&parent.id), joined.id.clone()).unwrap();
        assert_eq!(
            (p.workspace, p.next),
            (CleanupWorkspace::Joined, CleanupNext::RemoveKeep)
        );
        d.reg.remove_agent(&joined.id).unwrap();

        let mut hidden = record("private-workspace-user".into());
        hidden.parent_id = Some(peer.id.clone());
        hidden.cwd = ws.path.join("subdir");
        d.reg.insert_agent(&hidden).unwrap();
        assert!(plan(&d, Some(&lead.id), hidden.id.clone()).is_err());
        let p = plan(&d, Some(&lead.id), creator.id.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(p).unwrap(),
            json!({"agentId":creator.id,"workspace":"created","next":"reviewWorkspace"}),
        );
        assert!(ws.path.is_dir());
        assert!(d.reg.workspace(&ws.id).unwrap().unwrap().state.is_active());
        assert!(d.existing_handle(&creator.id).is_none());
    }
}
