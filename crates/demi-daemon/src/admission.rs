//! One serialized admission gate for dispatch, relaunch and attach. Queued
//! intents are durable; admission discards the intent before external work.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use demi_protocol::agent::{Lifecycle, Role, StopReason, WorkspaceReq};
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
    fn holds_slot(&self, a: &AgentRecord) -> Result<bool> {
        if a.role == Role::Director {
            return Ok(false);
        }
        Ok(
            matches!(a.lifecycle, Lifecycle::Starting | Lifecycle::Attached)
                || self.reg.lease(&a.id)?.is_some_and(|l| l.active())
                || (a.run_status.is_starting_or_mid_turn()
                    && !self.deliveries.waiting(&a.id)
                    && (a.lifecycle == Lifecycle::Running
                        || (a.lifecycle != Lifecycle::Queued
                            && crate::shim::alive(&self.cfg.paths.agent_dir(&a.id))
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
        if let Some(intent) = self.queued_intent(id)? {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::test_support::{daemon, record};
    use demi_protocol::agent::RunStatus;
    use demi_protocol::attach::LeaseState;
    use demi_protocol::delivery::WaitParams;
    use rusqlite::Connection;

    fn prompt(text: &str, mode: SendMode, origin: Origin) -> Prompt {
        Prompt {
            text: text.into(),
            mode,
            origin,
        }
    }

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
    fn slot_guards_preserve_lease_error_timing_and_director_exclusion() {
        let temp = tempfile::tempdir().unwrap();
        let mut d = daemon(temp.path());
        Arc::get_mut(&mut d).unwrap().cfg.limits =
            Arc::new(crate::config::LiveLimits::fixed(crate::config::Limits {
                max_running: std::num::NonZeroU32::new(1).unwrap(),
                ..crate::config::Limits::default()
            }));
        let mut a = record(AgentId("worker".into()));
        d.reg.insert_agent(&a).unwrap();
        let lease = crate::attach::Lease::new(&d.cfg, &a, false).unwrap();
        d.reg.save_lease(&a.id, &lease).unwrap();
        Connection::open(d.cfg.paths.db())
            .unwrap()
            .execute("UPDATE attach_leases SET payload = 'invalid'", [])
            .unwrap();

        let _gate = d.admission.lock().unwrap();
        for lifecycle in [Lifecycle::Starting, Lifecycle::Attached] {
            a.lifecycle = lifecycle;
            assert!(d.holds_slot(&a).unwrap());
        }
        for lifecycle in [
            Lifecycle::Running,
            Lifecycle::Queued,
            Lifecycle::Parked { auto: None },
        ] {
            a.lifecycle = lifecycle;
            // Even idle and queued workers query the lease before status.
            assert!(d.holds_slot(&a).is_err());
        }
        a.role = Role::Director;
        a.lifecycle = Lifecycle::Starting;
        assert!(!d.holds_slot(&a).unwrap());

        // Exercise capacity's director exclusion, not just the predicate.
        let mut director = record(AgentId("director".into()));
        director.role = Role::Director;
        director.lifecycle = Lifecycle::Starting;
        d.reg.insert_agent(&director).unwrap();
        d.reg
            .save_lease(
                &director.id,
                &crate::attach::Lease::new(&d.cfg, &director, false).unwrap(),
            )
            .unwrap();
        Connection::open(d.cfg.paths.db())
            .unwrap()
            .execute("UPDATE attach_leases SET payload = 'invalid'", [])
            .unwrap();
        d.reg.remove_agent(&a.id).unwrap();
        assert!(d.capacity(None).unwrap());
    }

    #[tokio::test]
    async fn native_wait_frees_only_headless_slots_after_the_lease_check() {
        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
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
        let mut lease = crate::attach::Lease::new(&d.cfg, &a, false).unwrap();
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

    #[test]
    fn slot_fallback_checks_status_lifecycle_shim_then_latest_launch() {
        use nix::fcntl::{Flock, FlockArg};
        use std::fs::OpenOptions;

        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        let mut a = record(AgentId("worker".into()));
        a.run_status = RunStatus::Thinking;
        d.reg.insert_agent(&a).unwrap();
        let _gate = d.admission.lock().unwrap();
        assert!(
            !d.holds_slot(&a).unwrap(),
            "a dormant row needs a live shim"
        );
        let dir = d.cfg.paths.agent_dir(&a.id);
        std::fs::create_dir_all(&dir).unwrap();
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(demi_shim::paths::SHIM_LOCK))
            .unwrap();
        let held = Flock::lock(file, FlockArg::LockExclusiveNonblock).unwrap();
        assert!(
            d.holds_slot(&a).unwrap(),
            "a live shim with no launch counts"
        );
        d.reg.insert_launch(&a.id, 1).unwrap();
        assert!(d.holds_slot(&a).unwrap());
        d.reg
            .set_launch_exit(&a.id, 1, &serde_json::json!({"code": 0, "at": 1}))
            .unwrap();
        assert!(
            !d.holds_slot(&a).unwrap(),
            "an exited launch frees its slot"
        );
        Connection::open(d.cfg.paths.db())
            .unwrap()
            .execute("UPDATE launches SET exit = 'invalid'", [])
            .unwrap();
        assert!(d.holds_slot(&a).is_err());
        a.lifecycle = Lifecycle::Running;
        assert!(
            d.holds_slot(&a).unwrap(),
            "running bypasses shim/launch lookup"
        );
        a.lifecycle = Lifecycle::Queued;
        assert!(
            !d.holds_slot(&a).unwrap(),
            "queued bypasses shim/launch lookup"
        );
        a.lifecycle = Lifecycle::Parked { auto: None };
        a.run_status = RunStatus::Idle;
        assert!(
            !d.holds_slot(&a).unwrap(),
            "idle bypasses shim/launch lookup"
        );
        a.run_status = RunStatus::Thinking;
        drop(held);
        assert!(
            !d.holds_slot(&a).unwrap(),
            "dead shim bypasses launch lookup"
        );
    }

    #[test]
    fn queued_lookup_preserves_prompt_order_metadata_and_fifo() {
        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        let mut a = record(AgentId("first".into()));
        a.spec.task = Some("task".into());
        let b = record(AgentId("second".into()));
        for rec in [&a, &b] {
            d.reg.insert_agent(rec).unwrap();
            d.reg
                .schedule(
                    &rec.id,
                    None,
                    Some(&LaunchIntent {
                        prepare: true,
                        prompt: None,
                        followups: vec![],
                    }),
                )
                .unwrap();
        }
        let prompts = [
            prompt("task", SendMode::Auto, Origin::Human),
            prompt("steer", SendMode::Steer, Origin::Demi),
            prompt("follow", SendMode::FollowUp, Origin::Human),
        ];
        for p in &prompts {
            assert!(d.add_queued_prompt(&a.id, p.clone()).unwrap());
        }
        let queue = d.reg.queue().unwrap();
        assert_eq!(
            queue.iter().map(|(id, _, _)| id).collect::<Vec<_>>(),
            [&a.id, &b.id]
        );
        assert!(queue[0].2.prepare);
        let stored = queue[0]
            .2
            .prompt
            .iter()
            .chain(&queue[0].2.followups)
            .collect::<Vec<_>>();
        assert_eq!(
            serde_json::to_value(stored).unwrap(),
            serde_json::to_value(&prompts).unwrap()
        );
        assert!(d.cancel_queued(&a.id, StopMode::Park).unwrap());
        assert_eq!(
            serde_json::to_value(d.take_held_prompts(&a.id).unwrap()).unwrap(),
            serde_json::to_value(&prompts[1..]).unwrap(),
        );
        assert!(!d.add_queued_prompt(&a.id, prompts[0].clone()).unwrap());
        assert!(!d.cancel_queued(&a.id, StopMode::Kill).unwrap());
        assert_eq!(d.reg.queue().unwrap()[0].0, b.id);
    }

    #[test]
    fn queued_lookup_still_decodes_other_intents_before_returning_a_match() {
        let temp = tempfile::tempdir().unwrap();
        let d = daemon(temp.path());
        for id in ["first", "second"] {
            let a = record(AgentId(id.into()));
            d.reg.insert_agent(&a).unwrap();
            d.reg
                .schedule(
                    &a.id,
                    None,
                    Some(&LaunchIntent {
                        prepare: false,
                        prompt: None,
                        followups: vec![],
                    }),
                )
                .unwrap();
        }
        Connection::open(d.cfg.paths.db())
            .unwrap()
            .execute(
                "UPDATE admissions SET intent = 'invalid' WHERE agent_id = 'second'",
                [],
            )
            .unwrap();
        let id = AgentId("first".into());
        assert!(
            d.add_queued_prompt(&id, prompt("new", SendMode::Auto, Origin::Human))
                .is_err()
        );
        assert!(d.cancel_queued(&id, StopMode::Park).is_err());
        assert_eq!(
            d.reg.agent(&id).unwrap().unwrap().lifecycle,
            Lifecycle::Queued
        );
        d.reg
            .set_lifecycle(&id, &Lifecycle::Parked { auto: None })
            .unwrap();
        assert!(
            !d.cancel_queued(&id, StopMode::Park).unwrap(),
            "lifecycle guard precedes queue errors"
        );
    }
}
