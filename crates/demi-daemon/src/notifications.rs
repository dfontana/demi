//! Desktop delivery is best-effort to one live feed. Only the receiving
//! terminal decides focus. Recent input is separate, ntfy-only telemetry.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use demi_protocol::acp::{self, SessionUpdate};
use demi_protocol::agent::{Role, RunStatus};
use demi_protocol::daemon::{NotificationSettings, TUI_ALERT_TEXT_BYTES, TuiAlert};
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::AgentId;
use nix::sys::time::TimeValLike;
use nix::time::{ClockId, clock_gettime};

use crate::daemon::Daemon;
use tokio::sync::mpsc;

const DEBOUNCE: Duration = Duration::from_secs(2);

pub(crate) fn monotonic_ms() -> Option<u64> {
    u64::try_from(
        clock_gettime(ClockId::CLOCK_MONOTONIC)
            .ok()?
            .num_milliseconds(),
    )
    .ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alert {
    Request,
    Settled,
    Error,
    RateLimited,
}

impl Alert {
    fn message(self, agent: &str) -> (String, String) {
        match self {
            Alert::Request => (
                "Agent needs input".into(),
                format!("{agent} has an open request"),
            ),
            Alert::Settled => (
                "Agent finished".into(),
                format!("{agent} finished its turn"),
            ),
            Alert::Error => ("Agent failed".into(), format!("{agent} reported an error")),
            Alert::RateLimited => (
                "Agent rate limited".into(),
                format!("{agent} stopped after a rate limit"),
            ),
        }
    }
}

#[derive(Default)]
struct TuiView {
    /// A live forward task owns this token. An idle hello, lagged feed or
    /// replaced subscription cannot keep ntfy attention alive.
    feed: Weak<()>,
    last_input_monotonic_ms: Option<u64>,
}

#[derive(Default)]
struct State {
    next_registration: u64,
    tui: HashMap<u64, TuiView>,
    alerts: BTreeMap<u64, mpsc::Sender<TuiAlert>>,
    last_alert: HashMap<AgentId, Instant>,
}

struct Inner {
    settings: NotificationSettings,
    state: Mutex<State>,
}

/// Daemon-owned notification policy and ephemeral listener telemetry.
#[derive(Clone)]
pub struct NotificationService {
    inner: Arc<Inner>,
}

impl NotificationService {
    pub fn new(settings: NotificationSettings) -> Self {
        Self {
            inner: Arc::new(Inner {
                settings,
                state: Mutex::new(State::default()),
            }),
        }
    }

    /// Bound independent alert pressure to one pending alert per socket.
    /// This feed is not a source of focus or recent-input reports.
    pub(crate) fn register_alerts(&self) -> (AlertRegistration, mpsc::Receiver<TuiAlert>) {
        let mut state = self.inner.state.lock().unwrap();
        let id = next_registration(&mut state);
        let (tx, rx) = mpsc::channel(1);
        state.alerts.insert(id, tx);
        (
            AlertRegistration {
                inner: Arc::downgrade(&self.inner),
                id,
            },
            rx,
        )
    }

    pub fn register_tui(&self) -> TuiRegistration {
        let mut state = self.inner.state.lock().unwrap();
        let id = next_registration(&mut state);
        state.tui.insert(id, TuiView::default());
        TuiRegistration {
            inner: Arc::downgrade(&self.inner),
            id,
        }
    }

    pub(crate) fn has_recent_owner_input(&self, grace: Duration) -> bool {
        !grace.is_zero() && monotonic_ms().is_some_and(|now| self.has_recent_input_at(now, grace))
    }

    fn has_recent_input_at(&self, now: u64, grace: Duration) -> bool {
        self.inner.state.lock().unwrap().tui.values().any(|view| {
            view.feed.strong_count() != 0
                && view
                    .last_input_monotonic_ms
                    .and_then(|last| now.checked_sub(last))
                    .is_some_and(|age| Duration::from_millis(age) < grace)
        })
    }

    /// Observe the normalized event stream; this does not persist results or
    /// change lifecycle state. M2-05's existing settlement/router path stays
    /// the sole owner of result delivery.
    pub fn observe(
        &self,
        daemon: &Daemon,
        agent: &AgentId,
        previous: RunStatus,
        event: &AgentEvent,
    ) {
        let alert = match event {
            AgentEvent::InteractionOpen(_) => Some(Alert::Request),
            AgentEvent::Status {
                status: RunStatus::RateLimited,
                ..
            } => Some(Alert::RateLimited),
            AgentEvent::Status {
                status: RunStatus::Error,
                ..
            } => Some(Alert::Error),
            // Adapters send the rate-limited status before its error notice,
            // which the status's alert already covers.
            AgentEvent::Update(SessionUpdate::Notice(notice))
                if notice.severity == acp::NoticeSeverity::Error
                    && previous != RunStatus::RateLimited =>
            {
                Some(Alert::Error)
            }
            AgentEvent::Status {
                status: RunStatus::Idle,
                detail,
            } if !matches!(previous, RunStatus::Idle | RunStatus::Starting)
                && detail.as_deref() != Some(RunStatus::INTERRUPTED_DETAIL) =>
            {
                Some(Alert::Settled)
            }
            _ => None,
        };
        let Some(alert) = alert else { return };

        if alert == Alert::Settled && !self.no_listening_parent(daemon, agent) {
            return;
        }
        let Ok(Some(record)) = daemon.reg.agent(agent) else {
            return;
        };
        if alert == Alert::Settled && record.role != Role::Worker {
            return;
        }
        self.send(agent, &record.name, alert, Instant::now());
    }

    /// Use the actual result/request routing eligibility, not director
    /// existence or a lifecycle label without a reachable writer.
    fn no_listening_parent(&self, daemon: &Daemon, agent: &AgentId) -> bool {
        let Ok(Some(worker)) = daemon.reg.agent(agent) else {
            return true;
        };
        let Some(parent_id) = worker.parent_id else {
            return true;
        };
        // An attached parent listens only through its live bridge, which the
        // router tracks.
        !daemon
            .reg
            .coordination
            .can_read(&daemon.reg, Some(&parent_id), agent)
            .unwrap_or(false)
            || !crate::delivery::listening_parent(daemon, &parent_id).unwrap_or(false)
    }

    fn send(&self, agent: &AgentId, name: &str, alert: Alert, now: Instant) {
        if !self.inner.settings.desktop {
            return;
        }
        let mut state = self.inner.state.lock().unwrap();
        if state
            .last_alert
            .get(agent)
            .is_some_and(|last| now.saturating_duration_since(*last) < DEBOUNCE)
        {
            return;
        }
        let Some(tx) = state.alerts.values().find(|tx| !tx.is_closed()).cloned() else {
            return;
        };
        let Some(offered_monotonic_ms) = monotonic_ms() else {
            return;
        };
        state.last_alert.insert(agent.clone(), now);
        let name = TuiAlert::plain_text(name, TUI_ALERT_TEXT_BYTES - 32);
        let (title, body) = alert.message(&name);
        // Select exactly one feed (oldest eligible). Full or just disconnected:
        // drop rather than block, retry, or redirect to another owner terminal.
        let _ = tx.try_send(TuiAlert {
            title,
            body,
            offered_monotonic_ms,
        });
    }
}

pub(crate) struct AlertRegistration {
    inner: Weak<Inner>,
    id: u64,
}

impl Drop for AlertRegistration {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            inner.state.lock().unwrap().alerts.remove(&self.id);
        }
    }
}

fn next_registration(state: &mut State) -> u64 {
    state.next_registration = state.next_registration.wrapping_add(1).max(1);
    state.next_registration
}

pub struct TuiRegistration {
    inner: Weak<Inner>,
    id: u64,
}

impl TuiRegistration {
    pub(crate) fn start_feed(&self) -> Arc<()> {
        let token = Arc::new(());
        if let Some(inner) = self.inner.upgrade()
            && let Some(current) = inner.state.lock().unwrap().tui.get_mut(&self.id)
        {
            current.feed = Arc::downgrade(&token);
            current.last_input_monotonic_ms = None;
        }
        token
    }

    pub(crate) fn report_input(&self, tick: Option<u64>) -> bool {
        self.report_input_at(tick, tick.and_then(|_| monotonic_ms()))
    }

    fn report_input_at(&self, tick: Option<u64>, now: Option<u64>) -> bool {
        if let Some(inner) = self.inner.upgrade()
            && let Some(current) = inner.state.lock().unwrap().tui.get_mut(&self.id)
            && current.feed.strong_count() != 0
        {
            // A future tick or failed clock read must not activate later.
            current.last_input_monotonic_ms =
                tick.filter(|last| now.is_some_and(|now| *last <= now));
            return true;
        }
        false
    }
}

impl Drop for TuiRegistration {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            inner.state.lock().unwrap().tui.remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use demi_protocol::agent::Lifecycle;

    #[test]
    fn recent_owner_input_is_bounded_and_connection_scoped() {
        let service = NotificationService::new(NotificationSettings::default());
        let grace = Duration::from_secs(90);
        let recent = |now| service.has_recent_input_at(now, grace);
        let subscription_only = service.register_tui();
        let _passive_feed = subscription_only.start_feed();
        let first = service.register_tui();
        let second = service.register_tui();
        assert!(
            !first.report_input_at(Some(100), Some(100)),
            "a command-only connection can't report input"
        );
        let _first_feed = first.start_feed();
        let second_feed = second.start_feed();
        assert!(!recent(100), "hello and subscription are not input");
        assert!(first.report_input_at(Some(100), Some(80_000)));
        assert!(recent(90_099));
        assert!(
            !recent(90_100),
            "strict boundary, not age since RPC receipt"
        );
        assert!(!recent(90_101));
        assert!(!service.has_recent_input_at(100, Duration::ZERO));

        second.report_input_at(Some(50_000), Some(80_000));
        assert!(recent(90_101), "a second view may still be active");
        drop(first);
        assert!(recent(90_101));
        second.report_input_at(None, None);
        assert!(
            !recent(90_102),
            "terminal handoff clears even when the feed is up"
        );
        second.report_input_at(Some(100_000), Some(90_102));
        assert!(
            !recent(100_000),
            "invalid future ticks cannot activate later"
        );
        second.report_input_at(Some(90_103), None);
        assert!(!recent(90_103), "no shared clock is no attention");
        second.report_input_at(Some(90_104), Some(90_104));
        assert!(recent(90_104));
        drop(second_feed);
        assert!(
            !recent(90_104),
            "loss or lag ends attention before socket close"
        );
        assert!(!second.report_input_at(Some(90_104), Some(90_104)));
        let _second_replacement = second.start_feed();
        assert!(
            !recent(90_104),
            "subscription alone cannot restore attention"
        );
        second.report_input_at(Some(90_104), Some(90_104));
        drop(second);
        assert!(
            !recent(90_104),
            "disconnect removes the last report immediately"
        );

        let replacement = service.register_tui();
        assert!(!recent(90_105));
        let _replacement_feed = replacement.start_feed();
        replacement.report_input_at(Some(90_104), Some(150_000));
        assert!(
            recent(180_103),
            "replacement may restore only the original tick"
        );
        assert!(!recent(180_104));
        drop(subscription_only);
    }

    #[test]
    fn desktop_debounce_and_live_target_selection_are_independent_of_recent_input() {
        let service = NotificationService::new(NotificationSettings::default());
        let first = AgentId::from("project-a");
        let second = AgentId::from("project-b");
        let third = AgentId::from("project-c");
        let tui = service.register_tui();
        let _feed = tui.start_feed();
        assert!(tui.report_input_at(Some(100), Some(100)));
        let now = Instant::now();

        service.send(&second, "Project B", Alert::Request, now);
        let (oldest, mut rx) = service.register_alerts();
        let (_other, mut other_rx) = service.register_alerts();
        assert!(rx.try_recv().is_err(), "no replay from before registration");

        service.send(&second, "Project B", Alert::Request, now);
        service.send(&third, "Project C", Alert::Request, now); // queue full
        let alert = rx.try_recv().unwrap();
        assert_eq!(alert.title, "Agent needs input");
        assert_eq!(alert.body, "Project B has an open request");
        assert!(rx.try_recv().is_err());
        assert!(
            other_rx.try_recv().is_err(),
            "never redirect a blocked send"
        );

        let later = now + Duration::from_secs(1);
        service.send(&second, "Project B", Alert::Error, later);
        assert!(rx.try_recv().is_err(), "same-agent debounce");
        drop(oldest);
        assert!(rx.is_closed(), "the old feed cannot receive new alerts");
        service.send(&second, "Project B", Alert::Error, later);
        assert!(other_rx.try_recv().is_err(), "no debounce reset on handoff");
        service.send(&first, "Pro\x1bject A\x07", Alert::Request, later);
        assert_eq!(
            other_rx.try_recv().unwrap().body,
            "Project A has an open request"
        );
        service.send(&second, "Project B", Alert::Error, now + DEBOUNCE);
        assert_eq!(other_rx.try_recv().unwrap().title, "Agent failed");
        assert!(service.has_recent_input_at(100, Duration::from_secs(90)));
    }

    #[test]
    fn desktop_disabled_suppresses_even_a_registered_terminal() {
        let service = NotificationService::new(NotificationSettings {
            desktop: false,
            bell: true,
        });
        let (_guard, mut rx) = service.register_alerts();
        service.send(
            &AgentId::from("worker"),
            "Worker",
            Alert::Error,
            Instant::now(),
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn bridge_registration_lives_exactly_as_long_as_the_connection() {
        let (_temp, d) = crate::daemon::test_support::scratch_daemon();
        let agent = AgentId::from("director");
        let parent = crate::daemon::test_support::director_record(agent.clone());
        d.reg.insert_agent(&parent).unwrap();
        let mut worker = crate::daemon::test_support::record(AgentId::from("worker"));
        worker.parent_id = Some(agent.clone());
        worker.spec.parent_id = worker.parent_id.clone();
        d.reg.insert_agent(&worker).unwrap();
        d.reg.set_lifecycle(&agent, &Lifecycle::Attached).unwrap();
        let mut lease = crate::attach::Lease::new(&d.cfg, &parent, false);
        lease.status.state = demi_protocol::attach::LeaseState::Attached;
        d.reg.save_lease(&agent, &lease).unwrap();

        assert!(d.notifications.no_listening_parent(&d, &worker.id));
        let (first, _first_rx, _) = crate::delivery::bridge(d.clone(), agent.clone());
        let (second, _second_rx, _) = crate::delivery::bridge(d.clone(), agent.clone());
        assert!(!d.notifications.no_listening_parent(&d, &worker.id));
        assert!(crate::delivery::listening_parent(&d, &agent).unwrap());

        // The older connection's drop cannot remove the router's newer
        // generation.
        drop(first);
        assert!(!d.notifications.no_listening_parent(&d, &worker.id));
        assert!(crate::delivery::listening_parent(&d, &agent).unwrap());

        drop(second);
        assert!(d.notifications.no_listening_parent(&d, &worker.id));
        assert!(!crate::delivery::listening_parent(&d, &agent).unwrap());

        let (older, _older_rx, _) = crate::delivery::bridge(d.clone(), agent.clone());
        let (newer, _newer_rx, _) = crate::delivery::bridge(d.clone(), agent.clone());
        assert!(crate::delivery::listening_parent(&d, &agent).unwrap());
        drop(newer);
        assert!(
            !crate::delivery::listening_parent(&d, &agent).unwrap(),
            "dropping the current generation must not restore the older router"
        );
        assert!(
            d.notifications.no_listening_parent(&d, &worker.id),
            "notification eligibility still follows router listener policy"
        );
        drop(older);
    }
}
