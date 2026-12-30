//! Admission fence for calls whose effects or replies cross a project edge.
//!
//! The gate is never held across an await or pipe write. Permits outlive the
//! admitting RPC (actor receipts, socket output, or a delivery claim own them).
//! The SQLite epoch is the authority; these permits just drain old effects.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

mod claims;
use std::time::Duration;

use demi_protocol::agent::Lifecycle;
use demi_protocol::authority::{AuthorityFence, ProjectAuthority, ProjectHandler, TransferReceipt};
use demi_protocol::ids::AgentId;
use demi_protocol::meta::Origin;

use crate::daemon::Daemon;
use crate::registry::{Registry, Transfer, TxError};
use crate::util::Result;

#[derive(Default)]
pub(crate) struct Coordinator(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    active: HashMap<AgentId, usize>,
    // Pin only the protected sender/recipient, not sibling actors, while
    // its private bytes are already on their way to a native writer.
    finishing: HashMap<AgentId, Finishing>,
    switching: HashSet<AgentId>,
    replacing: HashSet<AgentId>,
}

#[derive(Default)]
struct Finishing {
    count: usize,
    recheck: Option<Arc<tokio::sync::Notify>>,
}

/// A read or mutation is pinned through its exact effect, not through the
/// recipient's subsequent work. Even internal replies may contain private data.
pub(crate) struct Permit {
    gate: Arc<Mutex<State>>,
    leads: Vec<AgentId>,
    actors: Vec<AgentId>,
}

impl Permit {
    pub(crate) fn leads(&self) -> &[AgentId] {
        &self.leads
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.gate.lock().unwrap();
        for id in &self.actors {
            let entry = state
                .finishing
                .get_mut(id)
                .expect("registered actor permit");
            entry.count -= 1;
            if entry.count == 0
                && let Some(entry) = state.finishing.remove(id)
                && let Some(recheck) = entry.recheck
            {
                recheck.notify_one();
            }
        }
        for lead in &self.leads {
            let count = state
                .active
                .get_mut(lead)
                .expect("registered authority permit");
            *count -= 1;
            if *count == 0 {
                state.active.remove(lead);
            }
        }
    }
}

struct Switching {
    gate: Arc<Mutex<State>>,
    lead: AgentId,
}
impl Drop for Switching {
    fn drop(&mut self) {
        self.gate.lock().unwrap().switching.remove(&self.lead);
    }
}

pub(crate) struct Replacement {
    gate: Arc<Mutex<State>>,
    director: AgentId,
}
impl Drop for Replacement {
    fn drop(&mut self) {
        self.gate.lock().unwrap().replacing.remove(&self.director);
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Action<'a> {
    Read,
    Mutate,
    Remove {
        owner: bool,
    },
    Send {
        fence: Option<&'a AuthorityFence>,
        legacy_cli: bool,
    },
    /// Only for the exact publisher resolved by the checked viewer submission.
    ArtifactFeedback {
        fence: Option<&'a AuthorityFence>,
    },
    Respond {
        fence: Option<&'a AuthorityFence>,
    },
}

fn same_branch(a: &ProjectAuthority, other: Option<&ProjectAuthority>) -> bool {
    other.is_some_and(|other| other.lead_id == a.lead_id)
}

fn check_fence(a: Option<&ProjectAuthority>, fence: Option<&AuthorityFence>) -> Result<()> {
    if let Some(fence) = fence
        && !a.is_some_and(|a| a.lead_id == fence.lead_id && a.revision == fence.revision)
    {
        return Err("project authority changed; refresh before acting".into());
    }
    Ok(())
}

impl Coordinator {
    /// Serialize only the edge of actor activity with the transfer snapshot;
    /// the actor's work itself never runs under this lock.
    pub(crate) fn actor_activity(&self, dirty: &AtomicBool) {
        let _gate = self.0.lock().unwrap();
        dirty.store(true, Ordering::Release);
    }

    pub(crate) fn at_actor_boundary(
        &self,
        id: &AgentId,
        recheck: &Arc<tokio::sync::Notify>,
        f: impl FnOnce() -> Result<bool>,
    ) -> Result<bool> {
        let mut gate = self.0.lock().unwrap();
        if let Some(active) = gate.finishing.get_mut(id) {
            active.recheck = Some(recheck.clone());
            return Ok(false);
        }
        f()
    }

    /// List-style reads may skip held parts of a tree; they must not abort
    /// normal operations in the remainder. Exact actions use `admit` instead.
    pub(crate) fn can_read(
        &self,
        reg: &Registry,
        caller: Option<&AgentId>,
        target: &AgentId,
    ) -> Result<bool> {
        let Some(caller) = caller else {
            return Ok(true);
        };
        let s = self.0.lock().unwrap();
        Ok(match reg.authority(target)? {
            Some(a) if a.handler == ProjectHandler::Owner || s.switching.contains(&a.lead_id) => {
                same_branch(&a, reg.authority(caller)?.as_ref())
            }
            Some(_) => true,
            // A list snapshot can predate deletion. Missing authority is
            // not permission to return a formerly private row.
            None => reg.agent_exists(target)?,
        })
    }

    /// Observe a delegated boundary, or stay inside one exact owner-held branch.
    /// Never observe work finishing under an older private audience, and take no
    /// permit that could delay a transfer.
    pub(crate) fn observe_send_authority(
        &self,
        reg: &Registry,
        caller: &AgentId,
        target: &AgentId,
    ) -> Result<(Option<ProjectAuthority>, Option<ProjectAuthority>)> {
        let state = self.0.lock().unwrap();
        let from = reg.authority(caller)?;
        let to = reg.authority(target)?;
        if [&from, &to].into_iter().flatten().any(|a| {
            (a.handler == ProjectHandler::Owner && from != to)
                || state.switching.contains(&a.lead_id)
                || state.replacing.contains(&a.director_id)
        }) || state.replacing.contains(caller)
            || state.replacing.contains(target)
            || reg.protected_work(caller)?
            || reg.protected_work(target)?
        {
            return Err("Send readiness unavailable".into());
        }
        Ok((from, to))
    }

    pub(crate) fn admit(
        &self,
        reg: &Registry,
        caller: Option<&AgentId>,
        target: &AgentId,
        action: Action<'_>,
    ) -> Result<Permit> {
        let mut s = self.0.lock().unwrap();
        if caller.is_none() && matches!(action, Action::Read) {
            return Ok(Permit {
                gate: self.0.clone(),
                actors: Vec::new(),
                leads: Vec::new(),
            });
        }
        if matches!(action, Action::ArtifactFeedback { .. }) && caller.is_some() {
            return Err("artifact feedback requires a checked viewer submission".into());
        }
        let to = reg.authority(target)?;
        // A request push can already hold the body from a prior snapshot.
        // Don't admit it as unscoped after its source disappears.
        if to.is_none() && matches!(action, Action::Read) && !reg.agent_exists(target)? {
            return Err("agent is no longer registered".into());
        }
        let from = caller.map(|id| reg.authority(id)).transpose()?.flatten();
        let mut leads = Vec::new();
        let mut actors = Vec::new();
        let private_sender = if let Some(sender) = caller
            && from.is_some()
            && reg.protected_work(sender)?
        {
            actors.push(sender.clone());
            true
        } else {
            false
        };
        if let Some(a) = &to {
            let internal = same_branch(a, from.as_ref());
            if s.switching.contains(&a.lead_id) || s.replacing.contains(&a.director_id) {
                return Err("project coordination is changing; refresh before acting".into());
            }
            if caller.is_some() && !internal && a.handler == ProjectHandler::Owner {
                return Err("the owner is handling this project directly".into());
            }
            if a.handler == ProjectHandler::Director && !matches!(action, Action::Read) {
                let protected = reg.protected_work(target)?;
                let sender_private = internal && private_sender;
                if protected && !actors.contains(target) {
                    actors.push(target.clone());
                }
                // An owner can still answer the original request or manage
                // the writer. Shared steering never joins an older private run.
                if (protected
                    && !(sender_private
                        || caller.is_none()
                            && matches!(action, Action::Respond { .. } | Action::Mutate)))
                    || (sender_private && !protected)
                {
                    return Err("retry after private run".into());
                }
            }
            if let Action::Remove { owner } = action
                && target == &a.lead_id
            {
                if a.handler == ProjectHandler::Owner && !owner {
                    return Err("only the owner can remove a directly handled project lead".into());
                }
                if let Some(note) = reg.pending_project_note(&a.lead_id)? {
                    let director = reg.require_agent(&a.director_id)?;
                    return Err(note.refusal(&director.name, &director.id));
                }
            }
            leads.push(a.lead_id.clone());
        }
        if let Some(a) = &from
            && matches!(action, Action::Send { .. })
            && !same_branch(a, to.as_ref())
        {
            if a.handler == ProjectHandler::Owner
                || private_sender
                || s.switching.contains(&a.lead_id)
                || s.replacing.contains(&a.director_id)
            {
                return Err(
                    "the owner is handling this project directly; use the branch's own channels"
                        .into(),
                );
            }
            leads.push(a.lead_id.clone());
        }
        if caller.is_none() {
            match action {
                Action::Send { fence, legacy_cli } => {
                    check_fence(to.as_ref(), fence)?;
                    if let Some(a) = &to
                        && fence.is_none()
                        && !(legacy_cli && a.revision == 0)
                    {
                        return Err("refresh project authority before sending".into());
                    }
                    if reg.owner_decision_pending(target)?
                        || fence.is_some() && reg.target_decision_pending(target)?
                    {
                        return Err("resolve the outstanding owner decision before sending".into());
                    }
                }
                Action::ArtifactFeedback { fence } => {
                    // This is an internal snapshot, not an optional legacy RPC fence.
                    if fence.is_none() && to.is_some() {
                        return Err("project authority changed; refresh before acting".into());
                    }
                    check_fence(to.as_ref(), fence)?;
                    if reg.owner_decision_pending(target)? {
                        return Err("resolve the outstanding owner decision before sending".into());
                    }
                }
                Action::Respond { fence } => {
                    check_fence(to.as_ref(), fence)?;
                    if fence.is_none() && to.is_some_and(|a| a.revision != 0) {
                        return Err(
                            "refresh project authority before answering this request".into()
                        );
                    }
                }
                _ => {}
            }
        }
        for id in &actors {
            s.finishing.entry(id.clone()).or_default().count += 1;
        }
        for lead in &leads {
            *s.active.entry(lead.clone()).or_default() += 1;
        }
        Ok(Permit {
            gate: self.0.clone(),
            actors,
            leads,
        })
    }

    /// Keep capacity admission from moving cross-boundary input out of the
    /// durable queue while a transfer is checking it. The actor owns the
    /// permit through staged/native admission, not just the mailbox send.
    pub(crate) fn pending_launch(&self, reg: &Registry, id: &AgentId) -> Result<Option<Permit>> {
        let mut s = self.0.lock().unwrap();
        let Some(a) = reg.authority(id)? else {
            return Ok(Some(Permit {
                gate: self.0.clone(),
                actors: Vec::new(),
                leads: Vec::new(),
            }));
        };
        if s.switching.contains(&a.lead_id) || s.replacing.contains(&a.director_id) {
            return Ok(None);
        }
        *s.active.entry(a.lead_id.clone()).or_default() += 1;
        Ok(Some(Permit {
            gate: self.0.clone(),
            actors: Vec::new(),
            leads: vec![a.lead_id],
        }))
    }

    pub(crate) fn replace(&self, reg: &Registry, director: &AgentId) -> Result<Replacement> {
        let mut s = self.0.lock().unwrap();
        if reg.director_has_boundary(director)? || s.replacing.contains(director) {
            return Err(
                "resolve direct work and wait for in-flight project deliveries before replacing the director".into(),
            );
        }
        for lead in s.switching.iter().chain(s.active.keys()) {
            if reg
                .authority(lead)?
                .is_some_and(|a| &a.director_id == director)
            {
                return Err(
                    "project coordination is in flight; check again before replacing the director"
                        .into(),
                );
            }
        }
        s.replacing.insert(director.clone());
        Ok(Replacement {
            gate: self.0.clone(),
            director: director.clone(),
        })
    }

    pub(crate) async fn transfer(
        &self,
        d: &Arc<Daemon>,
        intent: Transfer<'_>,
    ) -> std::result::Result<TransferReceipt, TxError> {
        let (lead, director, expected, _) = intent.target();
        let change = {
            let mut s = self.0.lock().unwrap();
            // Do not steal a different in-flight operation. The caller can
            // query its own receipt without running another mutation.
            if s.replacing.contains(director) || !s.switching.insert(lead.clone()) {
                return Err("another project coordination change is in flight".into());
            }
            Switching {
                gate: self.0.clone(),
                lead: lead.clone(),
            }
        };
        let returning = intent.next_handler() == ProjectHandler::Director;
        let live = matches!(intent, Transfer::HandbackLive(_));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let (receipt, changed) = loop {
            {
                // Keep in-branch Send/Stop from moving earlier owner input
                // between held and launch intents during the handback scan.
                // Capacity drain takes admission before coordination, too.
                let _admission = returning.then(|| d.admission.lock().unwrap());
                let s = self.0.lock().unwrap();
                let busy = s.active.contains_key(lead);
                if !busy || tokio::time::Instant::now() >= deadline {
                    let mut protected = Vec::new();
                    let barrier = if busy {
                        Some(
                            "a prior project operation is still in flight; check before making a new transfer".to_owned(),
                        )
                    } else if d.reg.authority(lead)?.is_some_and(|a| {
                        a.revision == expected && a.lead_id == *lead && a.director_id == *director
                    }) {
                        d.authority_input_barrier(lead, returning, live, &mut protected)?
                    } else {
                        None
                    };
                    break d
                        .reg
                        .transfer_with_work(&intent, barrier.as_deref(), &protected)?;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        drop(change);
        // Quiet transfers must not trigger global admission, even for a
        // refusal, an unrelated project, or a duplicate receipt.
        if !intent.is_quiet() {
            d.drain_queue();
        }
        if changed {
            for id in d.reg.branch_members(lead)? {
                if live && let Some(handle) = d.existing_handle(&id) {
                    handle.recheck_protected_work();
                }
                d.publish_replayed_row(&id);
            }
        }
        Ok(receipt)
    }
}

impl Daemon {
    /// The legacy quiet RPC still requires settled owner work. A live handback
    /// instead snapshots accepted work under the same gate as actor activity,
    /// admission and the registry transaction. No prompt is submitted here.
    fn authority_input_barrier(
        &self,
        lead: &AgentId,
        returning: bool,
        live: bool,
        protected: &mut Vec<AgentId>,
    ) -> Result<Option<String>> {
        if let Some(project) = self.reg.authority(lead)?
            && self
                .reg
                .unresolved_bridge_offer(lead, &project.director_id)?
        {
            return Ok(Some(
                "a prior bridge delivery is unconfirmed; release that attached director before transferring".into(),
            ));
        }
        let ids = self.reg.branch_members(lead)?;
        for id in &ids {
            let rec = self.reg.require_agent(id)?;
            let block = |reason: &str| Ok(Some(format!("{} ({}): {reason}", rec.name, id)));
            if self.reg.lease(id)?.is_some_and(|l| l.active()) {
                return block(
                    "release the branch's attached writer before transferring coordination; quit Pi to return the lease",
                );
            }
            let writer_live = self.rpc_live(id)?;
            if !writer_live && self.writer_busy(id)? {
                return block("an earlier branch writer has not been proved stopped");
            }
            if rec.stop_intent.is_some() {
                return block("a branch writer is stopping; check again when it settles");
            }
            // stdout can still include a settlement after RPC closed. Never
            // mistake process reaping for the actor completing its drain.
            if returning && !writer_live && rec.lifecycle == Lifecycle::Running {
                return block("a branch writer is still draining; check again when it settles");
            }
            if returning && rec.lifecycle == Lifecycle::Starting {
                return block("a branch writer is still starting; check again when it settles");
            }
            if id == lead && matches!(rec.lifecycle, Lifecycle::Queued | Lifecycle::Starting) {
                return block("the lead still has a launch or capacity action pending");
            }
            let row = self.reg.row(&rec)?;
            if row.queued.iter().any(|m| {
                m.origin.is_none()
                    || !live
                        && (returning || !writer_live)
                        && matches!(m.origin, Some(Origin::Director | Origin::Human))
            }) {
                return block(
                    "branch input is still queued in a writer; let it settle or recall it before transferring",
                );
            }
            // Dormant held text is not in a writer. A subsequent Send or
            // Resume would otherwise silently release it to a new audience.
            let held = self.reg.held_prompts(id)?;
            if returning
                && !writer_live
                && rec.lifecycle != Lifecycle::Queued
                && rec.spec.task.is_some()
                && self.reg.latest_launch(id)?.is_none()
            {
                return block(
                    "a canceled first task would run on Send; resolve that task or remove this unused worker before handing back",
                );
            }
            if held
                .iter()
                .any(|m| returning || matches!(m.origin, Origin::Director | Origin::Human))
                && !(live && writer_live && row.held == 0)
            {
                return block(
                    "a prior actor still has held branch input; resolve it before transferring",
                );
            }
            if live {
                if writer_live
                    && (rec.run_status.is_starting_or_mid_turn()
                        || !row.queued.is_empty()
                        || !held.is_empty()
                        || self
                            .existing_handle(id)
                            .is_some_and(|h| h.protected_work_may_continue()))
                    || rec.lifecycle == Lifecycle::Queued
                {
                    protected.push(id.clone());
                }
            } else if returning
                && writer_live
                && (self
                    .reg
                    .require_agent(id)?
                    .run_status
                    .is_starting_or_mid_turn()
                    || self
                        .existing_handle(id)
                        .is_some_and(|h| h.holds_deliveries()))
            {
                return block("let the branch's live turns and input settle before handing back");
            }
        }
        for (id, _, intent) in self.reg.queue()? {
            if ids.contains(&id)
                && intent
                    .prompt
                    .iter()
                    .chain(intent.followups.iter())
                    .any(|p| {
                        (returning && !live) || matches!(p.origin, Origin::Director | Origin::Human)
                    })
            {
                return Ok(Some(format!(
                    "{id}: branch input is queued for capacity; check again after admission"
                )));
            }
        }
        Ok(None)
    }
}
