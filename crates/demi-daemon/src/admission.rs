//! One serialized admission gate for dispatch, relaunch and attach. Queued
//! intents are durable; admission discards the intent before external work.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use demi_protocol::agent::{Lifecycle, Role, RunStatus, StopReason, WorkspaceReq};
use demi_protocol::daemon::{SendMode, StopMode};
use demi_protocol::ids::AgentId;
use demi_protocol::meta::Origin;
use serde::{Deserialize, Serialize};

use crate::agent::Cmd;
use crate::daemon::Daemon;
use crate::registry::AgentRecord;
use crate::util::{Result, ctx};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prompt {
    pub text: String,
    pub mode: SendMode,
    pub origin: Origin,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchIntent {
    pub prepare: bool,
    pub prompt: Option<Prompt>,
    /// Messages sent while the agent was queued, delivered in order after
    /// `prompt` once it is admitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub followups: Vec<Prompt>,
}

impl LaunchIntent {
    /// Puts messages held by an earlier stop (`cancel_queued`) back in
    /// arrival order: after Demi's own launch prompt (the resume message or
    /// the original task), before a sender's message, which arrived later.
    pub(crate) fn merge_held(&mut self, mut held: Vec<Prompt>) {
        if held.is_empty() {
            return;
        }
        match self.prompt.take() {
            Some(p) if p.origin == Origin::Demi => {
                held.append(&mut self.followups);
                self.prompt = Some(p);
                self.followups = held;
            }
            own => {
                let mut rest = held.split_off(1);
                rest.extend(own);
                rest.append(&mut self.followups);
                self.prompt = held.pop();
                self.followups = rest;
            }
        }
    }
}

impl Daemon {
    /// Shared work is assumed read-only (not enforced). Isolated and join
    /// agents are writers. Store their canonical owning root before creation,
    /// so starting writers count even before their workspace exists.
    pub(crate) async fn writer_repo(&self, rec: &AgentRecord) -> Result<Option<PathBuf>> {
        if !matches!(
            rec.spec.workspace,
            Some(WorkspaceReq::Isolated { .. } | WorkspaceReq::Join { .. })
        ) {
            return Ok(None);
        }
        if let Some(repo) = self.reg.admission_repo(&rec.id)? {
            return Ok(Some(repo));
        }
        let ws_id = rec.workspace_id.as_ref().or(match &rec.spec.workspace {
            Some(WorkspaceReq::Join { workspace_id }) => Some(workspace_id),
            _ => None,
        });
        let cwd = if let Some(id) = ws_id {
            self.reg
                .workspace(id)?
                .ok_or_else(|| format!("unknown workspace {id}"))?
                .repo_root
        } else {
            rec.spec.cwd.clone()
        };
        let jj = self.cfg.jj.clone();
        let root = tokio::task::spawn_blocking(move || {
            // A bad isolated cwd still gets the normal asynchronous workspace
            // failure after admission; this query never prepares a workspace.
            let root = jj.canonical_repo_root(&cwd).unwrap_or(cwd);
            std::fs::canonicalize(root).map_err(ctx("repository root"))
        })
        .await
        .map_err(ctx("repository query"))??;
        Ok(Some(root))
    }

    /// Called only with the admission mutex held. A slot is held by a worker
    /// that is starting, attached (or handing an attach lease back, including
    /// the process-free gap), or whose live harness is mid-turn. An idle or
    /// settled worker holds none, and neither does one whose turn is blocked
    /// in a native `wait`, so parents waiting on their children never starve
    /// them. The global director is exempt from `max_running`: it never
    /// counts toward the cap, so retiring or stopping it frees no slot.
    pub(crate) fn capacity(&self, repo: Option<&Path>) -> Result<bool> {
        let limits = self.cfg.limits.current();
        let mut running = 0;
        let mut writers = 0;
        for a in self.reg.agents()? {
            if a.role == Role::Director {
                continue;
            }
            let active = matches!(a.lifecycle, Lifecycle::Starting | Lifecycle::Attached)
                || self.reg.lease(&a.id)?.is_some_and(|l| l.active())
                || (mid_turn(a.run_status)
                    && !self.deliveries.waiting(&a.id)
                    && (a.lifecycle == Lifecycle::Running
                        || (a.lifecycle != Lifecycle::Queued
                            && crate::shim::alive(&self.cfg.paths.agent_dir(&a.id))
                            && self
                                .reg
                                .latest_launch(&a.id)?
                                .is_none_or(|l| l.exit.is_none()))));
            if active {
                running += 1;
                if repo.is_some() && self.reg.admission_repo(&a.id)?.as_deref() == repo {
                    writers += 1;
                }
            }
        }
        Ok(running < limits.max_running.get() as usize
            && (repo.is_none() || writers < limits.writers_per_repo.get() as usize))
    }

    /// Hold a message for a queued agent in its durable intent. False if
    /// the agent is no longer queued (admitted or cancelled meanwhile).
    pub(crate) fn add_queued_prompt(&self, id: &AgentId, prompt: Prompt) -> Result<bool> {
        let _gate = self.admission.lock().unwrap();
        let Some((_, _, mut intent)) = self.reg.queue()?.into_iter().find(|(q, _, _)| q == id)
        else {
            return Ok(false);
        };
        if intent.prompt.is_none() {
            intent.prompt = Some(prompt);
        } else {
            intent.followups.push(prompt);
        }
        self.reg.set_queued_intent(id, &intent)
    }

    /// Takes the messages a queued stop held (see [`Self::cancel_queued`]).
    pub(crate) fn take_held_prompts(&self, id: &AgentId) -> Result<Vec<Prompt>> {
        let _gate = self.admission.lock().unwrap();
        let held = self.reg.held_prompts(id)?;
        if !held.is_empty() {
            self.reg.set_held_prompts(id, &[])?;
            self.publish_row(id);
        }
        Ok(held)
    }

    fn is_director(&self, id: &AgentId) -> Result<bool> {
        Ok(self
            .reg
            .agent(id)?
            .is_some_and(|a| a.role == Role::Director))
    }

    /// Reserve immediately or persist a queue intent. Directors are always
    /// reserved immediately. The caller executes an immediate reservation
    /// itself; the drain sends queued ones to the actor.
    ///
    /// Messages held by an earlier queued stop join `intent` here (see
    /// [`LaunchIntent::merge_held`]); a queued intent keeps them durably.
    pub(crate) fn submit(
        &self,
        id: &AgentId,
        repo: Option<&Path>,
        intent: &mut LaunchIntent,
    ) -> Result<bool> {
        let _gate = self.admission.lock().unwrap();
        intent.merge_held(self.reg.held_prompts(id)?);
        let admitted =
            self.is_director(id)? || (self.reg.queue()?.is_empty() && self.capacity(repo)?);
        self.reg
            .schedule(id, repo, (!admitted).then_some(&*intent))?;
        self.reg.set_held_prompts(id, &[])?;
        self.publish_row(id);
        Ok(admitted)
    }

    /// Strict FIFO: a writer blocked by its repo cap holds the head of the
    /// queue, even if another repository could use an otherwise free slot.
    pub(crate) fn drain_queue(self: &Arc<Self>) {
        let _gate = self.admission.lock().unwrap();
        let drain = || -> Result<()> {
            for (id, repo, intent) in self.reg.queue()? {
                // A director queued by an older demid is admitted regardless.
                if !self.is_director(&id)? && !self.capacity(repo.as_deref())? {
                    break;
                }
                self.reg.clear_admission(&id, &Lifecycle::Starting)?;
                let handle = self.handle(&id)?;
                handle
                    .tx
                    .send(Cmd::Admitted(intent))
                    .map_err(|_| "agent task ended".to_owned())?;
                self.publish_row(&id);
            }
            Ok(())
        };
        if let Err(e) = drain() {
            eprintln!("demid: admission: {e}");
        }
    }

    pub(crate) fn cancel_queued(&self, id: &AgentId, mode: StopMode) -> Result<bool> {
        let _gate = self.admission.lock().unwrap();
        let rec = self.reg.agent(id)?.ok_or("unknown agent")?;
        // Also cancel a reservation whose Admitted command hasn't reached the
        // actor yet. The actor checks the lifecycle before using that command.
        if !matches!(rec.lifecycle, Lifecycle::Queued | Lifecycle::Starting) {
            return Ok(false);
        }
        let lifecycle = if mode == StopMode::Kill {
            Lifecycle::Stopped(StopReason::User)
        } else {
            Lifecycle::Parked { auto: None }
        };
        // Messages senders were told are queued stay held for the next
        // send or resume. The launch prompt is not held when the resume
        // re-derives it: Demi's own message, or a never-launched agent's task.
        if let Some((_, _, intent)) = self.reg.queue()?.into_iter().find(|(q, _, _)| q == id) {
            let launched = self.reg.latest_launch(id)?.is_some();
            let rederived = |p: &Prompt| {
                p.origin == Origin::Demi
                    || (!launched && rec.spec.task.as_deref() == Some(p.text.as_str()))
            };
            let mut held = self.reg.held_prompts(id)?;
            held.extend(intent.prompt.filter(|p| !rederived(p)));
            held.extend(intent.followups);
            self.reg.set_held_prompts(id, &held)?;
        }
        self.reg.clear_admission(id, &lifecycle)?;
        self.publish_row(id);
        Ok(true)
    }

    /// Attach from a dormant row cannot jump the queue. A running agent
    /// already owns a slot and retains it until the lease is completed.
    pub(crate) fn reserve_attach(&self, id: &AgentId, repo: Option<&Path>) -> Result<()> {
        let _gate = self.admission.lock().unwrap();
        let rec = self.reg.agent(id)?.ok_or("unknown agent")?;
        if matches!(rec.lifecycle, Lifecycle::Queued | Lifecycle::Starting) {
            return Err("agent is queued or starting; wait for admission before attaching".into());
        }
        if rec.role != Role::Director && (!self.reg.queue()?.is_empty() || !self.capacity(repo)?) {
            return Err(
                "capacity limit reached; resume the agent to queue it before attaching".into(),
            );
        }
        self.reg.schedule(id, repo, None)
    }
}

/// A live harness working on a turn (including a dialog awaiting an answer).
/// Idle and settled states (`idle`, `error`, `rate_limited`) hold no slot.
pub(crate) fn mid_turn(status: RunStatus) -> bool {
    !matches!(
        status,
        RunStatus::Idle | RunStatus::Error | RunStatus::RateLimited
    )
}
