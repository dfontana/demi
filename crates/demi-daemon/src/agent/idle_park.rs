use super::*;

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

/// Local eligibility, checked before querying pending delivery work or probing
/// the harness. Those checks and the command queue still gate the idle timer.
struct AutoParkState {
    role: Role,
    lifecycle: Lifecycle,
    status: RunStatus,
    connected: bool,
    stopping: bool,
    harness_busy: bool,
    open_request: bool,
    pending_receipt: bool,
    attach_lease: bool,
}

fn auto_park_eligible(state: AutoParkState) -> bool {
    state.role == Role::Worker
        && state.lifecycle == Lifecycle::Running
        && state.status == RunStatus::Idle
        && state.connected
        && !state.stopping
        && !state.harness_busy
        && !state.open_request
        && !state.pending_receipt
        && !state.attach_lease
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

    #[test]
    fn only_idle_unblocked_workers_can_start_auto_park_checks() {
        let ready = || AutoParkState {
            role: Role::Worker,
            lifecycle: Lifecycle::Running,
            status: RunStatus::Idle,
            connected: true,
            stopping: false,
            harness_busy: false,
            open_request: false,
            pending_receipt: false,
            attach_lease: false,
        };
        assert!(auto_park_eligible(ready()));

        let mut blocked = ready();
        blocked.role = Role::Director;
        assert!(!auto_park_eligible(blocked));
        let mut blocked = ready();
        blocked.lifecycle = Lifecycle::Parked { auto: None };
        assert!(!auto_park_eligible(blocked));
        let mut blocked = ready();
        blocked.status = RunStatus::Thinking;
        assert!(!auto_park_eligible(blocked));
        let mut blocked = ready();
        blocked.connected = false;
        assert!(!auto_park_eligible(blocked));
        let mut blocked = ready();
        blocked.stopping = true;
        assert!(!auto_park_eligible(blocked));
        let mut blocked = ready();
        blocked.harness_busy = true;
        assert!(!auto_park_eligible(blocked));
        let mut blocked = ready();
        blocked.open_request = true;
        assert!(!auto_park_eligible(blocked));
        let mut blocked = ready();
        blocked.pending_receipt = true;
        assert!(!auto_park_eligible(blocked));
        let mut blocked = ready();
        blocked.attach_lease = true;
        assert!(!auto_park_eligible(blocked));
    }
}

#[cfg(test)]
#[path = "../agent_auto_park_tests.rs"]
mod auto_park_tests;

impl Actor {
    /// Start the idle baseline only after the actor, codec, shim receipts,
    /// persisted requests and pending delivery store agree
    /// that this worker is idle. Pi's get_state probe also rules out queued
    /// follow-ups (`pendingMessageCount`); a row labelled idle is insufficient.
    pub(super) async fn auto_park_check(&mut self, commands: &mpsc::UnboundedReceiver<Cmd>) {
        let rec = match self.record() {
            Ok(rec) => rec,
            Err(_) => {
                self.idle_since = None;
                return;
            }
        };
        let Some(codec) = self.codec.as_ref() else {
            self.idle_since = None;
            return;
        };
        let lease_active = match self.d.reg.lease(&self.id) {
            Ok(lease) => {
                self.attach.lease.as_ref().is_some_and(Lease::active)
                    || lease.is_some_and(|lease| lease.active())
            }
            Err(error) => {
                eprintln!("demid: {}: idle park lease check: {error}", self.id);
                self.idle_since = None;
                return;
            }
        };
        let open_request = codec.has_open_requests()
            || match self.d.reg.open_requests(Some(&self.id)) {
                Ok(requests) => !requests.is_empty(),
                Err(error) => {
                    eprintln!("demid: {}: idle park request check: {error}", self.id);
                    self.idle_since = None;
                    return;
                }
            };
        let pending_receipt = !self.receipts.pending.is_empty()
            || self.awaiting_input
            || !self.receipts.delivery_receipts.is_empty()
            || !self.receipts.answer_receipts.is_empty()
            || !self.receipts.pending_controls.is_empty();
        if !auto_park_eligible(AutoParkState {
            role: rec.role,
            lifecycle: rec.lifecycle,
            status: self.status,
            connected: self.conn.is_some(),
            stopping: self.stopping.is_some(),
            harness_busy: codec.is_busy(),
            open_request,
            pending_receipt,
            attach_lease: lease_active,
        }) {
            self.idle_since = None;
            return;
        }
        // Keep these deferred guards in order: blocked actors must not scan
        // delivery stores, and pending deliveries must not trigger idle probes.
        let pending_delivery = match self.d.reg.has_pending_delivery(&self.id) {
            Ok(pending) => pending,
            Err(error) => {
                eprintln!("demid: {}: idle park delivery check: {error}", self.id);
                self.idle_since = None;
                return;
            }
        };
        if pending_delivery {
            self.idle_since = None;
            return;
        }
        let idle = codec.idle();
        if idle != Idle::Confirmed {
            self.idle_since = None;
            if idle == Idle::Unconfirmed && !self.checking_idle {
                self.checking_idle = true;
                if let Err(error) = self.write_cmd(AgentCommand::GetState).await {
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
            self.stop(StopMode::Park, Some(info), None).await;
        }
    }
}
