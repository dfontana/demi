//! One serialized admission gate for dispatch, relaunch and attach. Queued
//! intents are durable; admission discards the intent before external work.
//! A lightweight project's opening stays durable through the reservation
//! so that Stop can win before the actor claims it. A file opening then
//! moves to held input for the startup probe: never a replayable intent.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use demi_protocol::agent::{Lifecycle, Role, StopReason, WorkspaceReq};
use demi_protocol::daemon::{SendMode, StopMode};
use demi_protocol::ids::AgentId;
use demi_protocol::meta::Origin;
use serde::{Deserialize, Serialize};

use crate::agent::{AttachBeginError, Cmd};
use crate::attachments::ProjectOpeningFiles;
use crate::daemon::Daemon;
use crate::registry::AgentRecord;
use crate::util::{Result, ctx};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredPrompt", into = "StoredPrompt")]
pub struct Prompt {
    pub text: String,
    pub mode: SendMode,
    pub origin: Origin,
    pub(crate) files: Option<Box<ProjectOpeningFiles>>,
}

// Keep ordinary prompts byte-compatible. A daemon that only understands
// text must reject the entire file opening, not send its caption alone.
#[derive(Serialize, Deserialize)]
struct StoredPrompt {
    text: StoredText,
    mode: SendMode,
    origin: Origin,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum StoredText {
    Plain(String),
    Opening {
        caption: String,
        files: Box<ProjectOpeningFiles>,
    },
}

impl From<Prompt> for StoredPrompt {
    fn from(p: Prompt) -> Self {
        Self {
            text: match p.files {
                Some(files) => StoredText::Opening {
                    caption: p.text,
                    files,
                },
                None => StoredText::Plain(p.text),
            },
            mode: p.mode,
            origin: p.origin,
        }
    }
}

impl From<StoredPrompt> for Prompt {
    fn from(p: StoredPrompt) -> Self {
        let (text, files) = match p.text {
            StoredText::Opening { caption, files } => (caption, Some(files)),
            StoredText::Plain(text) => (text, None),
        };
        Self {
            text,
            files,
            mode: p.mode,
            origin: p.origin,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LaunchIntent {
    pub prompt: Option<Prompt>,
    /// Messages sent while the agent was queued, delivered in order after
    /// `prompt` once it is admitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub followups: Vec<Prompt>,
}

impl LaunchIntent {
    pub(crate) fn has_file_opening(&self) -> bool {
        self.prompt.as_ref().is_some_and(|p| p.files.is_some())
    }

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
    /// Isolated and join placements count against the per-repository writer
    /// limit; shared placement is not a read-only mode. Persist the owning
    /// root before creation so a starting writer counts before its workspace exists.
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
        let Some(id) = ws_id else {
            return Err(format!(
                "agent {} has no persisted workspace placement; refusing to infer one from cwd",
                rec.id
            ));
        };
        let workspace = self
            .reg
            .workspace(id)?
            .ok_or_else(|| format!("unknown workspace {id}"))?;
        if !workspace.state.is_active()
            && workspace.state != crate::registry::WorkspaceState::Creating
        {
            return Err(format!("workspace is {}", workspace.state));
        }
        let cwd = workspace.repo_root;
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
    /// them. Only the durable primary director is exempt from `max_running`;
    /// peer directors consume ordinary slots while active.
    fn holds_slot(&self, a: &AgentRecord) -> Result<bool> {
        if a.role == Role::Director && self.is_primary_director(&a.id)? {
            return Ok(false);
        }
        Ok(
            matches!(a.lifecycle, Lifecycle::Starting | Lifecycle::Attached)
                || self.reg.lease(&a.id)?.is_some_and(|l| l.active())
                || (a.run_status.is_starting_or_mid_turn()
                    && !self.deliveries.waiting(&a.id)
                    && (a.lifecycle == Lifecycle::Running
                        || (a.lifecycle != Lifecycle::Queued
                            && self.writer_busy(&a.id)?
                            && self
                                .reg
                                .latest_launch(&a.id)?
                                .is_none_or(|l| l.exit.is_none())))),
        )
    }

    /// Called only with the admission mutex held; counts the same slot holders
    /// against both the global and canonical writer-repository limits.
    pub(crate) fn capacity(&self, repo: Option<&Path>) -> Result<bool> {
        let limits = self.cfg.limits.current();
        let mut running = 0;
        let mut writers = 0;
        for a in self.reg.agents()? {
            if self.holds_slot(&a)? {
                running += 1;
                if repo.is_some() && self.reg.admission_repo(&a.id)?.as_deref() == repo {
                    writers += 1;
                }
            }
        }
        Ok(running < limits.max_running.get() as usize
            && (repo.is_none() || writers < limits.writers_per_repo.get() as usize))
    }

    /// Called only with the admission mutex held. Keep the full FIFO query so
    /// registry errors (including another queued intent's decode) still surface.
    fn queued_intent(&self, id: &AgentId) -> Result<Option<LaunchIntent>> {
        Ok(self
            .reg
            .queue()?
            .into_iter()
            .find(|(q, _, _)| q == id)
            .map(|(_, _, intent)| intent))
    }

    /// Hold a message for a queued agent in its durable intent. False if
    /// the agent is no longer queued (admitted or cancelled meanwhile).
    pub(crate) fn add_queued_prompt(&self, id: &AgentId, prompt: Prompt) -> Result<bool> {
        let _gate = self.admission.lock().unwrap();
        let Some(mut intent) = self.queued_intent(id)? else {
            return Ok(false);
        };
        // An unattended relaunch may already be waiting for capacity. An
        // explicit Send claims the earlier held input before its own text.
        let held = self.reg.held_prompts(id)?;
        let had_held = !held.is_empty();
        if prompt.origin != Origin::Human && held.iter().any(|p| p.files.is_some()) {
            return Err("Only the owner can release held project files".into());
        }
        intent.merge_held(held);
        if intent.prompt.is_none() {
            intent.prompt = Some(prompt);
        } else {
            intent.followups.push(prompt);
        }
        let updated = self.reg.set_queued_intent(id, &intent, had_held)?;
        if updated && had_held {
            self.publish_row(id);
        }
        Ok(updated)
    }

    /// Takes the messages a queued stop held (see [`Self::cancel_queued`]).
    pub(crate) fn take_held_prompts(&self, id: &AgentId) -> Result<Vec<Prompt>> {
        let _gate = self.admission.lock().unwrap();
        let held = self.reg.held_prompts(id)?;
        // The writer could have launched without claiming these (e.g. an
        // attach). A live Send must not turn an opening into a later prompt.
        if held.iter().any(|p| p.files.is_some()) {
            return Err(
                "Park the writer and recover the held project opening before sending".into(),
            );
        }
        if !held.is_empty() {
            self.reg.set_held_prompts(id, &[])?;
            self.publish_row(id);
        }
        Ok(held)
    }

    fn is_primary_director(&self, id: &AgentId) -> Result<bool> {
        Ok(self
            .reg
            .primary_director()?
            .is_some_and(|director| director.id == *id))
    }

    /// Reserve immediately or persist a queue intent. Only the primary
    /// director is always reserved immediately. The caller executes an immediate reservation
    /// itself; the drain sends queued ones to the actor.
    ///
    /// Messages held by an earlier queued stop join `intent` here (see
    /// [`LaunchIntent::merge_held`]); a queued intent keeps them durably.
    pub(crate) fn submit(
        &self,
        id: &AgentId,
        repo: Option<&Path>,
        intent: &mut LaunchIntent,
        merge_held: bool,
    ) -> Result<bool> {
        self.submit_inner(id, repo, intent, merge_held, true)
    }

    /// A revision must reach a live writer with its private correlation
    /// intact. Never queue a bare prompt or a grant for a future launch.
    pub(crate) fn reserve_review(&self, id: &AgentId, repo: Option<&Path>) -> Result<bool> {
        self.submit_inner(id, repo, &mut LaunchIntent::default(), false, false)
    }

    fn submit_inner(
        &self,
        id: &AgentId,
        repo: Option<&Path>,
        intent: &mut LaunchIntent,
        merge_held: bool,
        allow_queue: bool,
    ) -> Result<bool> {
        let _gate = self.admission.lock().unwrap();
        self.require_open()?;
        if self.writer_busy(id)? {
            return Err("previous session writer has not been proved stopped".into());
        }
        // A guard can finish after startup's bounded wait. Its proof makes
        // the old terminal intent obsolete before this next generation.
        self.reg.set_stop_intent(id, None)?;
        if merge_held {
            let held = self.reg.held_prompts(id)?;
            if intent
                .prompt
                .as_ref()
                .is_some_and(|p| p.origin != Origin::Human)
                && held.iter().any(|p| p.files.is_some())
            {
                return Err("Recover the held project opening before sending other work".into());
            }
            intent.merge_held(held);
        }
        let admitted = self.is_primary_director(id)?
            || (self.reg.queue()?.is_empty() && self.capacity(repo)?);
        if !admitted && !allow_queue {
            return Ok(false);
        }
        self.reg
            .schedule(id, repo, (!admitted).then_some(&*intent), merge_held)?;
        self.publish_row(id);
        Ok(admitted)
    }

    /// Strict FIFO: a writer blocked by its repo cap holds the head of the
    /// queue, even if another repository could use an otherwise free slot.
    pub(crate) fn drain_queue(self: &Arc<Self>) {
        let _gate = self.admission.lock().unwrap();
        if self.closing() {
            return;
        }
        let drain = || -> Result<()> {
            for (id, repo, intent) in self.reg.queue()? {
                // A primary queued by an older demid is admitted regardless;
                // peer directors use the same FIFO capacity as workers.
                if !self.is_primary_director(&id)? && !self.capacity(repo.as_deref())? {
                    break;
                }
                let cross_input = intent
                    .prompt
                    .iter()
                    .chain(intent.followups.iter())
                    .any(|p| matches!(p.origin, Origin::Human | Origin::Director));
                let boundary = if cross_input {
                    let Some(permit) = self.reg.coordination.pending_launch(&self.reg, &id)? else {
                        break;
                    };
                    Some(permit)
                } else {
                    None
                };
                let handle = self.handle(&id)?;
                let command = if let Some(seq) = self.reg.reserve_opening(&id, &intent)? {
                    Cmd::AdmittedOpening { seq, boundary }
                } else {
                    self.reg.clear_admission(&id, &Lifecycle::Starting)?;
                    Cmd::Admitted { intent, boundary }
                };
                handle
                    .tx
                    .send(command)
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
        if !self.reg.hold_opening(id, &rec.lifecycle, &lifecycle)? {
            if let Some(intent) = self.queued_intent(id)? {
                self.hold_unstarted(&rec, intent, false)?;
            }
            self.reg.clear_admission(id, &lifecycle)?;
        }
        self.publish_row(id);
        Ok(true)
    }

    /// Called under the admission gate, before any prompt was sent. Keep
    /// accepted input for explicit retry. Unlike a cancelled queue entry, a
    /// refused continuation must keep its original interruption notice: the
    /// new Failed lifecycle no longer identifies that interruption.
    pub(crate) fn hold_unstarted(
        &self,
        rec: &AgentRecord,
        intent: LaunchIntent,
        keep_continuation: bool,
    ) -> Result<()> {
        let launched = self.reg.latest_launch(&rec.id)?.is_some();
        let rederived = |p: &Prompt| {
            (!keep_continuation && p.origin == Origin::Demi)
                || (!launched && rec.spec.task.as_deref() == Some(p.text.as_str()))
        };
        let mut held = self.reg.held_prompts(&rec.id)?;
        held.extend(intent.prompt.filter(|p| !rederived(p)));
        held.extend(intent.followups);
        self.reg.set_held_prompts(&rec.id, &held)
    }

    /// Attach from a dormant row cannot jump the queue. A running agent
    /// already owns a slot and retains it until the lease is completed.
    pub(crate) fn reserve_attach(
        &self,
        id: &AgentId,
        repo: Option<&Path>,
    ) -> std::result::Result<(), AttachBeginError> {
        use AttachBeginError::{NotAdmitted, Unconfirmed};

        let _gate = self.admission.lock().unwrap();
        let check = || -> Result<()> {
            self.require_open()?;
            if self.writer_busy(id)? {
                return Err("previous session writer has not been proved stopped".into());
            }
            let rec = self.reg.agent(id)?.ok_or("unknown agent")?;
            if matches!(rec.lifecycle, Lifecycle::Queued | Lifecycle::Starting) {
                return Err(
                    "agent is queued or starting; wait for admission before attaching".into(),
                );
            }
            if !self.is_primary_director(id)?
                && (!self.reg.queue()?.is_empty() || !self.capacity(repo)?)
            {
                return Err("capacity limit reached; wait for a slot, then retry attach".into());
            }
            Ok(())
        };
        check().map_err(NotAdmitted)?;
        // Once admission writes begin, do not claim a definite refusal.
        self.reg.set_stop_intent(id, None).map_err(Unconfirmed)?;
        self.reg
            .schedule(id, repo, None, false)
            .map_err(Unconfirmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::test_support::{daemon, director_record, record, scratch_daemon};
    use demi_protocol::agent::RunStatus;
    use demi_protocol::attach::LeaseState;
    use demi_protocol::delivery::WaitParams;
    use rusqlite::Connection;

    #[test]
    fn capacity_preserves_each_status_slot_rule() {
        let temp = tempfile::tempdir().unwrap();
        let mut d = daemon(temp.path());
        Arc::get_mut(&mut d).unwrap().cfg.limits =
            Arc::new(crate::config::LiveLimits::fixed(crate::config::Limits {
                max_running: std::num::NonZeroU32::new(1).unwrap(),
                ..crate::config::Limits::default()
            }));
        let mut worker = record(AgentId("worker".into()));
        worker.lifecycle = Lifecycle::Running;
        d.reg.insert_agent(&worker).unwrap();

        // A running worker is enough to exercise the status part of admission;
        // no shim, harness, lease or background actor is needed.
        let _gate = d.admission.lock().unwrap();
        for (status, capacity_available) in [
            (RunStatus::Starting, false),
            (RunStatus::Idle, true),
            (RunStatus::Thinking, false),
            (RunStatus::Tool, false),
            (RunStatus::WaitingInput, false),
            (RunStatus::Compacting, false),
            (RunStatus::Retrying, false),
            (RunStatus::RateLimited, true),
            (RunStatus::Error, true),
        ] {
            d.reg.set_status(&worker.id, status).unwrap();
            assert_eq!(d.capacity(None).unwrap(), capacity_available, "{status:?}");
        }
    }

    #[test]
    fn revision_cannot_queue_bare_input_for_a_future_writer() {
        let (_tmp, mut d) = scratch_daemon();
        Arc::get_mut(&mut d).unwrap().cfg.limits =
            Arc::new(crate::config::LiveLimits::fixed(crate::config::Limits {
                max_running: std::num::NonZeroU32::new(1).unwrap(),
                ..crate::config::Limits::default()
            }));
        let mut active = record("busy".into());
        active.lifecycle = Lifecycle::Starting;
        d.reg.insert_agent(&active).unwrap();
        let publisher = record("parked".into());
        d.reg.insert_agent(&publisher).unwrap();
        assert!(!d.reserve_review(&publisher.id, None).unwrap());
        assert!(d.reg.queue().unwrap().is_empty());
        assert!(d.reg.held_prompts(&publisher.id).unwrap().is_empty());
        assert_eq!(
            d.reg.require_agent(&publisher.id).unwrap().lifecycle,
            publisher.lifecycle
        );
    }

    #[test]
    fn only_primary_director_is_exempt_from_the_existing_capacity_limit() {
        let (_temp, mut d) = scratch_daemon();
        Arc::get_mut(&mut d).unwrap().cfg.limits =
            Arc::new(crate::config::LiveLimits::fixed(crate::config::Limits {
                max_running: std::num::NonZeroU32::new(1).unwrap(),
                ..crate::config::Limits::default()
            }));
        let mut primary = director_record("primary".into());
        primary.lifecycle = Lifecycle::Starting;
        d.reg.insert_agent(&primary).unwrap();
        assert_eq!(d.reg.primary_director().unwrap().unwrap().id, primary.id);
        let mut peer = director_record("peer".into());
        peer.lifecycle = Lifecycle::Starting;
        d.reg.insert_agent(&peer).unwrap();

        assert!(!d.holds_slot(&primary).unwrap());
        assert!(d.holds_slot(&peer).unwrap());
        let _gate = d.admission.lock().unwrap();
        assert!(!d.capacity(None).unwrap(), "peer root consumes max_running");
        d.reg
            .set_lifecycle(&peer.id, &Lifecycle::Parked { auto: None })
            .unwrap();
        assert!(d.capacity(None).unwrap(), "primary alone is exempt");
    }

    #[tokio::test]
    async fn native_wait_frees_only_headless_slots_after_the_lease_check() {
        let (_temp, d) = scratch_daemon();
        let mut a = record(AgentId("parent".into()));
        a.lifecycle = Lifecycle::Running;
        a.run_status = RunStatus::Tool;
        d.reg.insert_agent(&a).unwrap();
        let mut wait = Box::pin(crate::delivery::wait(
            d.clone(),
            Some(a.id.clone()),
            WaitParams::default(),
        ));
        tokio::select! {
            biased;
            _ = &mut wait => panic!("wait must remain pending"),
            _ = std::future::ready(()) => {}
        }
        assert!(d.deliveries.waiting(&a.id));
        let _gate = d.admission.lock().unwrap();
        assert!(!d.holds_slot(&a).unwrap());
        for lifecycle in [Lifecycle::Starting, Lifecycle::Attached] {
            a.lifecycle = lifecycle;
            assert!(d.holds_slot(&a).unwrap());
        }
        a.lifecycle = Lifecycle::Running;
        let mut lease = crate::attach::Lease::new(&d.cfg, &a, false);
        for state in [
            LeaseState::Releasing,
            LeaseState::Attached,
            LeaseState::Resuming,
            LeaseState::Completed,
        ] {
            lease.status.state = state;
            d.reg.save_lease(&a.id, &lease).unwrap();
            assert_eq!(d.holds_slot(&a).unwrap(), lease.active());
        }
        Connection::open(d.cfg.paths.db())
            .unwrap()
            .execute("UPDATE attach_leases SET payload = 'invalid'", [])
            .unwrap();
        assert!(
            d.holds_slot(&a).is_err(),
            "lease errors precede wait exclusion"
        );
        d.reg.save_lease(&a.id, &lease).unwrap();
        drop(wait);
        assert!(!d.deliveries.waiting(&a.id));
        assert!(d.holds_slot(&a).unwrap());
    }
}
