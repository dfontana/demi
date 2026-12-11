use super::{Actor, Cmd};
use crate::attach::Lease;
use crate::util::now;
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Idle;
use demi_protocol::agent::{AutoPark, Lifecycle, Role, RunStatus};
use demi_protocol::daemon::StopMode;
use demi_protocol::event::AgentEvent;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Records continuous eligibility with an injected monotonic timestamp. A
/// blocker resets the baseline; no elapsed interval is restored after restart.
fn idle_timeout_elapsed(
    since: &mut Option<Instant>,
    eligible: bool,
    now: Instant,
    timeout: Duration,
) -> bool {
    if !eligible {
        *since = None;
        return false;
    }
    let started = *since.get_or_insert(now);
    now.saturating_duration_since(started) >= timeout
}

/// Events other than idle/usage samples mean the harness has done work since
/// the last park check. Resetting here preserves a continuous-idle interval
/// even when a short turn starts and settles between periodic checks.
pub(super) fn resets_idle_baseline(event: &AgentEvent) -> bool {
    match event {
        AgentEvent::Status { status, .. } => *status != RunStatus::Idle,
        AgentEvent::Usage(_) => false,
        _ => true,
    }
}

#[cfg(test)]
mod idle_park_tests {
    use super::*;

    #[test]
    fn one_minute_idle_timer_uses_injected_monotonic_time() {
        let start = Instant::now();
        let minute = Duration::from_secs(60);
        let mut since = None;
        assert!(!idle_timeout_elapsed(&mut since, true, start, minute));
        assert!(!idle_timeout_elapsed(
            &mut since,
            true,
            start + Duration::from_secs(59),
            minute,
        ));
        assert!(idle_timeout_elapsed(
            &mut since,
            true,
            start + minute,
            minute,
        ));
        assert!(!idle_timeout_elapsed(
            &mut since,
            false,
            start + minute,
            minute,
        ));
        assert!(!idle_timeout_elapsed(
            &mut since,
            true,
            start + minute + Duration::from_secs(59),
            minute,
        ));
    }

    #[test]
    fn a_short_harness_turn_resets_continuous_idle_time() {
        let start = Instant::now();
        let minute = Duration::from_secs(60);
        let mut since = None;
        assert!(!idle_timeout_elapsed(&mut since, true, start, minute));
        assert!(resets_idle_baseline(&AgentEvent::Status {
            status: RunStatus::Thinking,
            detail: None,
        }));

        // Even if this turn begins and settles between 5-second park checks,
        // its activity clears the old baseline before idle sampling resumes.
        since = None;
        assert!(!idle_timeout_elapsed(
            &mut since,
            true,
            start + Duration::from_secs(10),
            minute,
        ));
        assert!(!idle_timeout_elapsed(
            &mut since,
            true,
            start + Duration::from_secs(69),
            minute,
        ));
        assert!(idle_timeout_elapsed(
            &mut since,
            true,
            start + Duration::from_secs(70),
            minute,
        ));
    }
}

#[cfg(test)]
#[path = "auto_park_tests.rs"]
mod auto_park_tests;

impl Actor {
    /// Start the idle baseline only after the actor, codec, shim receipts,
    /// persisted requests and pending delivery store agree
    /// that this worker is idle. Pi's get_state probe also rules out queued
    /// follow-ups (`pendingMessageCount`); a row labelled idle is insufficient.
    pub(super) async fn auto_park_check(&mut self, commands: &mpsc::UnboundedReceiver<Cmd>) {
        let Some(idle) = self.auto_park_idle() else {
            self.idle_since = None;
            return;
        };
        if idle != Idle::Confirmed {
            self.idle_since = None;
            if idle == Idle::Unconfirmed && !self.checking_idle {
                self.checking_idle = true;
                if let Err(error) = self.write_cmd(HarnessCommand::GetState).await {
                    self.checking_idle = false;
                    eprintln!("demid: {}: idle park probe: {error}", self.id);
                }
            }
            return;
        }
        let due = idle_timeout_elapsed(
            &mut self.idle_since,
            commands.is_empty(),
            Instant::now(),
            self.d.cfg.idle_park_after(),
        );
        if due {
            let info = AutoPark {
                idle_minutes: self.d.cfg.idle_park_minutes,
                at: now(),
            };
            self.stop(StopMode::Park, Some(info), None, false).await;
        }
    }

    /// Check local blockers before touching the registry, then require the
    /// stored lease, requests and deliveries to be clear before any idle probe.
    pub(super) fn auto_park_idle(&self) -> Option<Idle> {
        let conn = self.conn.as_ref()?;
        let codec = self.codec.as_ref()?;
        if self.status != RunStatus::Idle
            || self.stopping.is_some()
            || codec.is_busy()
            || codec.has_open_requests()
            || self.compaction_queued != 0
            || self.compacting()
            || self.receipts.outstanding()
            || self.awaiting_input
            || conn.input_pending()
            || self.attach.lease.as_ref().is_some_and(Lease::active)
        {
            return None;
        }
        let rec = self.record().ok()?;
        if rec.role != Role::Worker || rec.lifecycle != Lifecycle::Running {
            return None;
        }
        match self.d.reg.lease(&self.id) {
            Ok(Some(lease)) if lease.active() => return None,
            Ok(_) => {}
            Err(error) => {
                eprintln!("demid: {}: idle park lease check: {error}", self.id);
                return None;
            }
        }
        match self.d.reg.open_requests(Some(&self.id)) {
            Ok(requests) if requests.is_empty() => {}
            Ok(_) => return None,
            Err(error) => {
                eprintln!("demid: {}: idle park request check: {error}", self.id);
                return None;
            }
        }
        match self.d.reg.has_pending_delivery(&self.id) {
            Ok(false) => Some(codec.idle()),
            Ok(true) => None,
            Err(error) => {
                eprintln!("demid: {}: idle park delivery check: {error}", self.id);
                None
            }
        }
    }
}
