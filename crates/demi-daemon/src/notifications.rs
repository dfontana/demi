//! M2 notifications. Desktop delivery is best-effort; UI focus and bridge
//! presence are transient connection-scoped telemetry, never persisted. A
//! visible TUI suppresses only alerts for the agent it currently focuses.

use std::collections::HashMap;
use std::process::Command;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use demi_protocol::acp::{self, SessionUpdate};
use demi_protocol::agent::{Role, RunStatus};
use demi_protocol::daemon::{DesktopEnvironment, NotificationSettings, TuiPresenceParams};
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::AgentId;

use crate::daemon::Daemon;
use crate::util::Result;

const DEBOUNCE: Duration = Duration::from_secs(2);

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

/// Adapter boundary between notification policy and the helper process.
pub trait DesktopNotifier: Send + Sync + 'static {
    fn show(&self, environment: &DesktopEnvironment, summary: &str, body: &str) -> Result<()>;
}

struct ProcessNotifier {
    command: Vec<String>,
}

impl DesktopNotifier for ProcessNotifier {
    fn show(&self, environment: &DesktopEnvironment, summary: &str, body: &str) -> Result<()> {
        let Some((program, args)) = self.command.split_first() else {
            return Err("desktop notification helper command is empty".into());
        };
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .args(args)
            .arg(summary)
            .arg(body);
        // Never inherit a different session from the daemon. A macOS
        // notification works without these variables; notify-rust selects its
        // native backend itself, without Demi platform detection.
        for (name, value) in [
            (
                "DBUS_SESSION_BUS_ADDRESS",
                &environment.dbus_session_bus_address,
            ),
            ("DISPLAY", &environment.display),
            ("WAYLAND_DISPLAY", &environment.wayland_display),
            ("XDG_RUNTIME_DIR", &environment.xdg_runtime_dir),
        ] {
            if let Some(value) = value {
                command.env(name, value);
            }
        }
        let output = command
            .output()
            .map_err(|e| format!("start desktop notification helper: {e}"))?;
        if output.status.success() {
            Ok(())
        } else {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            Err(if detail.is_empty() {
                format!("desktop notification helper exited {}", output.status)
            } else {
                detail
            })
        }
    }
}

#[derive(Default)]
struct State {
    next_registration: u64,
    desktop_environment: Option<DesktopEnvironment>,
    missing_context_logged: bool,
    unavailable: bool,
    unavailable_logged: bool,
    tui: HashMap<u64, TuiPresenceParams>,
    last_alert: HashMap<AgentId, Instant>,
}

struct Inner {
    settings: NotificationSettings,
    state: Mutex<State>,
    notifier: Arc<dyn DesktopNotifier>,
}

impl Inner {
    fn mark_unavailable(&self, error: impl std::fmt::Display) {
        let mut state = self.state.lock().unwrap();
        state.unavailable = true;
        if !state.unavailable_logged {
            state.unavailable_logged = true;
            eprintln!(
                "demid: desktop notifications unavailable; skipping future notifications: {error}"
            );
        }
    }
}

/// Daemon-owned notification policy and ephemeral listener telemetry.
#[derive(Clone)]
pub struct NotificationService {
    inner: Arc<Inner>,
}

impl NotificationService {
    pub fn new(settings: NotificationSettings, command: Vec<String>) -> Self {
        Self::with_notifier(settings, Arc::new(ProcessNotifier { command }))
    }

    pub(crate) fn with_notifier(
        settings: NotificationSettings,
        notifier: Arc<dyn DesktopNotifier>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                settings,
                state: Mutex::new(State::default()),
                notifier,
            }),
        }
    }

    /// Captures only the first TUI's environment. Empty is meaningful: on
    /// macOS notify-rust needs no desktop-session variables.
    pub fn capture_first_tui_environment(&self, environment: DesktopEnvironment) {
        let mut state = self.inner.state.lock().unwrap();
        state.desktop_environment.get_or_insert(environment);
    }

    pub fn register_tui(&self) -> TuiRegistration {
        let mut state = self.inner.state.lock().unwrap();
        let id = next_registration(&mut state);
        state.tui.insert(
            id,
            TuiPresenceParams {
                visible: false,
                focused_agent_id: None,
            },
        );
        TuiRegistration {
            inner: Arc::downgrade(&self.inner),
            id,
        }
    }

    fn focused(&self, agent: &AgentId) -> bool {
        self.inner
            .state
            .lock()
            .unwrap()
            .tui
            .values()
            .any(|presence| presence.visible && presence.focused_agent_id.as_ref() == Some(agent))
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
        !crate::delivery::listening_parent(daemon, &parent_id).unwrap_or(false)
    }

    fn send(&self, agent: &AgentId, name: &str, alert: Alert, now: Instant) {
        if !self.inner.settings.desktop || self.focused(agent) {
            return;
        }
        let environment = {
            let mut state = self.inner.state.lock().unwrap();
            if state.unavailable {
                return;
            }
            if state
                .last_alert
                .get(agent)
                .is_some_and(|last| now.saturating_duration_since(*last) < DEBOUNCE)
            {
                return;
            }
            let Some(environment) = state.desktop_environment.clone() else {
                if !state.missing_context_logged {
                    state.missing_context_logged = true;
                    eprintln!(
                        "demid: desktop notification skipped: no TUI session context received yet"
                    );
                }
                return;
            };
            state.last_alert.insert(agent.clone(), now);
            environment
        };
        let (summary, body) = alert.message(name);
        let inner = self.inner.clone();
        let notifier = inner.notifier.clone();
        let spawned = std::thread::Builder::new()
            .name("demi-notification".into())
            .spawn(move || {
                if let Err(error) = notifier.show(&environment, &summary, &body) {
                    inner.mark_unavailable(error);
                }
            });
        if let Err(error) = spawned {
            self.inner.mark_unavailable(error);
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
    pub fn update(&self, presence: TuiPresenceParams) {
        if let Some(inner) = self.inner.upgrade()
            && let Some(current) = inner.state.lock().unwrap().tui.get_mut(&self.id)
        {
            *current = presence;
        }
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
    use std::sync::mpsc;

    struct RecordingNotifier(mpsc::Sender<(String, String)>);

    impl DesktopNotifier for RecordingNotifier {
        fn show(&self, _: &DesktopEnvironment, summary: &str, body: &str) -> Result<()> {
            self.0
                .send((summary.to_owned(), body.to_owned()))
                .map_err(|error| error.to_string())
        }
    }

    #[test]
    fn desktop_focus_and_debounce_are_scoped_to_the_relevant_agent() {
        let (tx, rx) = mpsc::channel();
        let service = NotificationService::with_notifier(
            NotificationSettings::default(),
            Arc::new(RecordingNotifier(tx)),
        );
        service.capture_first_tui_environment(DesktopEnvironment::default());
        let first = AgentId::from("project-a");
        let second = AgentId::from("project-b");
        let tui = service.register_tui();
        tui.update(TuiPresenceParams {
            visible: true,
            focused_agent_id: Some(first.clone()),
        });
        let now = Instant::now();

        service.send(&first, "Project A", Alert::Request, now);
        service.send(&second, "Project B", Alert::Request, now);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            (
                "Agent needs input".into(),
                "Project B has an open request".into()
            ),
            "a visible TUI focused on one root must not suppress another root"
        );
        service.send(
            &second,
            "Project B",
            Alert::Error,
            now + Duration::from_secs(1),
        );
        service.send(
            &first,
            "Project A",
            Alert::Request,
            now + Duration::from_secs(1),
        );
        assert!(
            rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "same-agent debounce and focus suppression should prevent duplicates"
        );

        tui.update(TuiPresenceParams {
            visible: false,
            focused_agent_id: None,
        });
        service.send(
            &first,
            "Project A",
            Alert::Request,
            now + Duration::from_secs(3),
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            (
                "Agent needs input".into(),
                "Project A has an open request".into()
            )
        );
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
