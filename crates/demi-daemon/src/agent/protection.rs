//! The queued-launch permit fences admission. The durable work marker fences
//! the audience of already admitted work. They end at different boundaries.

use super::{AUTO_PARK_RECHECK, Actor, PendingControl};
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Idle;
use demi_protocol::agent::{Lifecycle, RunStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;
use tokio::time::Instant;

pub(super) struct Boundary {
    dirty: AtomicBool,
    pub(super) recheck: Arc<Notify>,
}

impl Default for Boundary {
    fn default() -> Self {
        Self {
            dirty: AtomicBool::new(true),
            recheck: Arc::default(),
        }
    }
}

impl Boundary {
    pub(super) fn may_continue(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub(super) struct Work {
    pub(super) boundary: Arc<Boundary>,
    settled_generation: u64,
    native_idle: bool,
    probe_after: Option<Instant>,
    pub(super) waiting_for_writer_proof: bool,
}

impl Work {
    pub(super) fn new_launch(&mut self) {
        self.settled_generation = 0;
        self.native_idle = false;
        self.probe_after = None;
        self.waiting_for_writer_proof = false;
    }

    pub(super) fn settled(&mut self, generation: u64) {
        self.settled_generation = generation;
        self.native_idle = false;
        self.probe_after = None;
    }

    pub(super) fn observe_native_idle(&mut self, confirmed: bool) {
        self.native_idle = confirmed;
    }
}

impl Actor {
    pub(super) fn release_launch_coordination(&mut self) {
        if self.launch_coordination.is_some()
            && (self.conn.is_none()
                || (!self.runtime().pipe_pending
                    && !self.receipts.controls.values().any(|receipt| {
                        matches!(
                            receipt,
                            PendingControl::Prompt { .. }
                                | PendingControl::ProjectOpening { .. }
                                | PendingControl::SendPreflight { .. }
                        )
                    })))
        {
            // The correlated Control reply owns admission, even if it queued
            // the prompt. Accepted may still await *consumption*, and an outer
            // turn can run or block on an Inbox request for much longer.
            self.launch_coordination = None;
        }
    }

    pub(super) fn begin_protected_activity(&self) {
        let boundary = &self.protection.boundary;
        if !boundary.may_continue() {
            // Only this actor changes the signal. Serialize clean -> dirty
            // with the coordinator's transfer snapshot before any effect.
            self.d.reg.coordination.actor_activity(&boundary.dirty);
        }
    }

    fn clean_protection_candidate(&self) -> bool {
        let runtime = self.runtime();
        if runtime.writer_in_transition()
            || runtime.compaction_queued
            || runtime.pipe_pending
            || runtime.awaiting_input
            || runtime.driver_busy
            || runtime.native_dialog
            || runtime.receipts.outstanding()
            || !self.pending_prompts.is_empty()
            || !self.opening_input.is_empty()
            || self.launch_coordination.is_some()
            || self.fresh_drain.is_some()
            || self.transport_error.is_some()
        {
            return false;
        }
        if !runtime.connected {
            return !runtime.driver_present;
        }
        !runtime.compacting
            && self.rpc_live.load(Ordering::Relaxed)
            && self.conn.as_ref().is_some_and(super::Stdio::accepts_input)
            && matches!(
                self.status,
                RunStatus::Idle | RunStatus::Error | RunStatus::WaitingInput | RunStatus::Starting
            )
            && self
                .codec
                .as_ref()
                .is_some_and(|codec| codec.run_generation() == self.protection.settled_generation)
    }

    fn prove_protection_storage_clear(&mut self) -> crate::util::Result<bool> {
        let record = self.record()?;
        if record.stop_intent.is_some()
            || self
                .d
                .reg
                .lease(&self.id)?
                .is_some_and(|lease| lease.active())
            || !self.d.reg.held_prompts(&self.id)?.is_empty()
            || !self.d.reg.open_requests(Some(&self.id))?.is_empty()
        {
            return Ok(false);
        }
        if self.conn.is_some() {
            Ok(record.lifecycle == Lifecycle::Running)
        } else if matches!(
            record.lifecycle,
            Lifecycle::Queued | Lifecycle::Starting | Lifecycle::Running | Lifecycle::Attached
        ) {
            Ok(false)
        } else {
            // A dormant startup may complete before the old guard publishes
            // its stop proof. Recheck on the existing idle tick, without waking
            // a writer or replaying any input. Never poll unrelated dormant rows.
            let busy = self.d.writer_busy(&self.id);
            self.protection.waiting_for_writer_proof = !matches!(busy, Ok(false));
            busy.map(|busy| !busy)
        }
    }

    pub(super) async fn finish_protection(&mut self, recheck: bool) {
        self.protection.waiting_for_writer_proof = false;
        if (!recheck && !self.protection.boundary.may_continue())
            || !self.clean_protection_candidate()
        {
            return;
        }
        let native_clear = self
            .codec
            .as_ref()
            .is_none_or(|codec| self.protection.native_idle && codec.idle() == Idle::Confirmed);
        let now = Instant::now();
        if !native_clear && !recheck && self.protection.probe_after.is_some_and(|at| at > now) {
            return;
        }
        let protected = match self.d.reg.protected_work(&self.id) {
            Ok(active) => active,
            Err(error) => {
                eprintln!("demid: {}: read protected work: {error}", self.id);
                return;
            }
        };
        if !native_clear {
            self.protection.probe_after = Some(now + AUTO_PARK_RECHECK);
            if protected {
                // State must affirm the native queue is empty. An ordinary
                // display snapshot or a quiet driver can miss queued follow-ups.
                if let Err(error) = self.write_cmd(HarnessCommand::GetState).await {
                    eprintln!("demid: {}: protected work state probe: {error}", self.id);
                }
            }
            return;
        }
        if protected {
            match self.prove_protection_storage_clear() {
                Ok(false) => return,
                Err(error) => {
                    eprintln!("demid: {}: check protected work boundary: {error}", self.id);
                    return;
                }
                Ok(true) => {}
            }
        }
        // Becoming clean doesn't start work and needn't take the authority
        // gate. If a transfer just observed dirty it will mark and wake us;
        // this check (or the one after that wake) clears its marker.
        self.protection
            .boundary
            .dirty
            .store(false, Ordering::Release);
        if protected {
            match self
                .d
                .reg
                .finish_protected_work(&self.id, &self.protection.boundary.recheck)
            {
                Ok(true) => self.d.publish_row(&self.id),
                Ok(false) => {}
                Err(error) => {
                    self.begin_protected_activity();
                    eprintln!("demid: {}: finish protected work: {error}", self.id);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "protection_tests.rs"]
mod tests;
