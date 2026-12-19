//! Admission fence for calls whose effects or replies cross a project edge.
//!
//! The gate is never held across an await or pipe write. Permits outlive the
//! admitting RPC (actor receipts, socket output, or a delivery claim own them).
//! The SQLite epoch is the authority; these permits just drain old effects.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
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
    switching: HashSet<AgentId>,
    replacing: HashSet<AgentId>,
}

/// Empty for an operation entirely within an agent's own branch.
pub(crate) struct Permit {
    gate: Arc<Mutex<State>>,
    leads: Vec<AgentId>,
}

impl Permit {
    pub(crate) fn leads(&self) -> &[AgentId] {
        &self.leads
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut state = self.gate.lock().unwrap();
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
    Remove,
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
            _ => true,
        })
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
                leads: Vec::new(),
            });
        }
        if matches!(action, Action::ArtifactFeedback { .. }) && caller.is_some() {
            return Err("artifact feedback requires a checked viewer submission".into());
        }
        let to = reg.authority(target)?;
        let from = caller.map(|id| reg.authority(id)).transpose()?.flatten();
        let mut leads = Vec::new();
        if let Some(a) = &to
            && !same_branch(a, from.as_ref())
        {
            if s.switching.contains(&a.lead_id) || s.replacing.contains(&a.director_id) {
                return Err("project coordination is changing; refresh before acting".into());
            }
            if caller.is_some() && a.handler == ProjectHandler::Owner {
                return Err("the owner is handling this project directly".into());
            }
            if matches!(action, Action::Remove) && target == &a.lead_id {
                if a.handler == ProjectHandler::Owner {
                    return Err("hand back this project before removing its lead".into());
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
                        && !(a.handler == ProjectHandler::Owner && fence.is_some()
                            || legacy_cli && fence.is_none() && a.revision == 0)
                    {
                        return Err("work directly with the project and refresh its authority before sending".into());
                    }
                    if reg.owner_decision_pending(target)? {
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
        for lead in &leads {
            *s.active.entry(lead.clone()).or_default() += 1;
        }
        Ok(Permit {
            gate: self.0.clone(),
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
                leads: Vec::new(),
            }));
        };
        if s.switching.contains(&a.lead_id) || s.replacing.contains(&a.director_id) {
            return Ok(None);
        }
        *s.active.entry(a.lead_id.clone()).or_default() += 1;
        Ok(Some(Permit {
            gate: self.0.clone(),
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
                    let barrier = if busy {
                        Some(
                            "a prior project operation is still in flight; check before making a new transfer",
                        )
                    } else if d.reg.authority(lead)?.is_some_and(|a| {
                        a.revision == expected && a.lead_id == *lead && a.director_id == *director
                    }) {
                        d.authority_input_barrier(lead, returning)?
                    } else {
                        None
                    };
                    break d.reg.transfer_authority(&intent, barrier)?;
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
                d.publish_replayed_row(&id);
            }
        }
        Ok(receipt)
    }
}

impl Daemon {
    /// Do not transfer with cross-edge input waiting for admission. Take may
    /// leave ongoing work in place; Handback must let direct work settle first.
    fn authority_input_barrier(
        &self,
        lead: &AgentId,
        returning: bool,
    ) -> Result<Option<&'static str>> {
        if let Some(project) = self.reg.authority(lead)?
            && self
                .reg
                .unresolved_bridge_offer(lead, &project.director_id)?
        {
            return Ok(Some(
                "a prior bridge delivery is unconfirmed; release that attached director before transferring",
            ));
        }
        let ids = self.reg.branch_members(lead)?;
        for id in &ids {
            let rec = self.reg.require_agent(id)?;
            let writer_live = self.rpc_live(id)?;
            if !writer_live && self.writer_busy(id)? {
                return Ok(Some("an earlier branch writer has not been proved stopped"));
            }
            // RPC closes at reap, but the actor can still settle buffered
            // output before it records the terminal lifecycle.
            if returning && !writer_live && rec.lifecycle == Lifecycle::Running {
                return Ok(Some(
                    "a branch writer is still draining; check again when it settles",
                ));
            }
            if returning && rec.lifecycle == Lifecycle::Starting {
                return Ok(Some(
                    "a branch writer is still starting; check again when it settles",
                ));
            }
            if id == lead && matches!(rec.lifecycle, Lifecycle::Queued | Lifecycle::Starting) {
                return Ok(Some(
                    "the lead still has a launch or capacity action pending",
                ));
            }
            if self.reg.lease(id)?.is_some_and(|l| l.active()) {
                return Ok(Some(
                    "release the branch's attached writer before transferring coordination",
                ));
            }
            let row = self.reg.row(&rec)?;
            if row
                .queued
                .iter()
                .any(|m| matches!(m.origin, None | Some(Origin::Director | Origin::Human)))
            {
                return Ok(Some(
                    "branch input is still queued in a writer; let it settle or recall it before transferring",
                ));
            }
            if self
                .reg
                .held_prompts(id)?
                .iter()
                .any(|m| matches!(m.origin, Origin::Director | Origin::Human))
            {
                return Ok(Some(
                    "a prior actor still has held branch input; resolve it before transferring",
                ));
            }
            if rec.stop_intent.is_some() {
                return Ok(Some(
                    "a branch writer is stopping; check again when it settles",
                ));
            }
            // Check live work after inspecting both queues: owner text can
            // leave a queue and enter a turn during the inspection. There is
            // no durable prompt-to-turn proof, including for descendants, so
            // conservatively wait for live work before changing the handler
            // that settlement uses to mark private results.
            if returning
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
                return Ok(Some(
                    "let the branch's live turns and input settle before handing back",
                ));
            }
        }
        for (id, _, intent) in self.reg.queue()? {
            if ids.contains(&id)
                && intent
                    .prompt
                    .iter()
                    .chain(intent.followups.iter())
                    .any(|p| matches!(p.origin, Origin::Director | Origin::Human))
            {
                return Ok(Some(
                    "branch input is queued for capacity; check again after admission",
                ));
            }
        }
        Ok(None)
    }
}
