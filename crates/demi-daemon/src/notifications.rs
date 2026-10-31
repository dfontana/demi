//! M2 notifications. Desktop delivery is best-effort; UI focus and bridge
//! presence are transient connection-scoped telemetry, never persisted.

use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use demi_protocol::acp::{self, SessionUpdate};
use demi_protocol::agent::{Lifecycle, Role, RunStatus};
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

/// Adapter boundary: tests inject a mock and never contact a desktop service.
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
        for name in [
            "DBUS_SESSION_BUS_ADDRESS",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XDG_RUNTIME_DIR",
        ] {
            command.env_remove(name);
        }
        if let Some(value) = &environment.dbus_session_bus_address {
            command.env("DBUS_SESSION_BUS_ADDRESS", value);
        }
        if let Some(value) = &environment.display {
            command.env("DISPLAY", value);
        }
        if let Some(value) = &environment.wayland_display {
            command.env("WAYLAND_DISPLAY", value);
        }
        if let Some(value) = &environment.xdg_runtime_dir {
            command.env("XDG_RUNTIME_DIR", value);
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
    bridges: HashMap<AgentId, HashSet<u64>>,
    last_alert: HashMap<AgentId, Instant>,
}

struct Inner {
    settings: NotificationSettings,
    state: Mutex<State>,
    notifier: Arc<dyn DesktopNotifier>,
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

    pub fn register_bridge(&self, agent: AgentId) -> BridgeRegistration {
        let mut state = self.inner.state.lock().unwrap();
        let id = next_registration(&mut state);
        state.bridges.entry(agent.clone()).or_default().insert(id);
        BridgeRegistration {
            inner: Arc::downgrade(&self.inner),
            agent,
            id,
        }
    }

    fn bridge_connected(&self, agent: &AgentId) -> bool {
        self.inner
            .state
            .lock()
            .unwrap()
            .bridges
            .get(agent)
            .is_some_and(|registrations| !registrations.is_empty())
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
            AgentEvent::Update(SessionUpdate::Notice(notice))
                if notice.severity == acp::NoticeSeverity::Error =>
            {
                Some(
                    if notice.title.to_ascii_lowercase().contains("rate limit") {
                        Alert::RateLimited
                    } else {
                        Alert::Error
                    },
                )
            }
            AgentEvent::Status {
                status: RunStatus::Idle,
                detail,
            } if previous != RunStatus::Idle
                && previous != RunStatus::Starting
                && detail.as_deref() != Some("interrupted") =>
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
        let Ok(Some(parent)) = daemon.reg.agent(&parent_id) else {
            return true;
        };
        if parent.lifecycle == Lifecycle::Attached && !self.bridge_connected(&parent_id) {
            return true;
        }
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
                    let mut state = inner.state.lock().unwrap();
                    state.unavailable = true;
                    if !state.unavailable_logged {
                        state.unavailable_logged = true;
                        eprintln!("demid: desktop notifications unavailable; skipping future notifications: {error}");
                    }
                }
            });
        if let Err(error) = spawned {
            let mut state = self.inner.state.lock().unwrap();
            state.unavailable = true;
            if !state.unavailable_logged {
                state.unavailable_logged = true;
                eprintln!(
                    "demid: desktop notifications unavailable; skipping future notifications: {error}"
                );
            }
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

pub struct BridgeRegistration {
    inner: Weak<Inner>,
    agent: AgentId,
    id: u64,
}

impl Drop for BridgeRegistration {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            let mut state = inner.state.lock().unwrap();
            if let Some(registrations) = state.bridges.get_mut(&self.agent) {
                registrations.remove(&self.id);
                if registrations.is_empty() {
                    state.bridges.remove(&self.agent);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    struct MockNotifier(mpsc::Sender<(String, String)>);

    impl DesktopNotifier for MockNotifier {
        fn show(&self, _: &DesktopEnvironment, summary: &str, body: &str) -> Result<()> {
            self.0
                .send((summary.to_owned(), body.to_owned()))
                .map_err(|e| e.to_string())
        }
    }

    fn service() -> (NotificationService, mpsc::Receiver<(String, String)>) {
        let (tx, rx) = mpsc::channel();
        let service = NotificationService::with_notifier(
            NotificationSettings::default(),
            Arc::new(MockNotifier(tx)),
        );
        service.capture_first_tui_environment(DesktopEnvironment::default());
        (service, rx)
    }

    #[test]
    fn per_agent_debounce_and_visible_focus_suppress_desktop_alerts() {
        let (service, received) = service();
        let tui = service.register_tui();
        tui.update(TuiPresenceParams {
            visible: true,
            focused_agent_id: Some("focused".into()),
        });
        let now = Instant::now();

        service.send(&AgentId::from("focused"), "focused", Alert::Request, now);
        service.send(&AgentId::from("other"), "other", Alert::Error, now);
        service.send(
            &AgentId::from("other"),
            "other",
            Alert::RateLimited,
            now + Duration::from_millis(500),
        );

        assert_eq!(
            received.recv_timeout(Duration::from_secs(1)).unwrap(),
            ("Agent failed".into(), "other reported an error".into())
        );
        assert!(
            received.recv_timeout(Duration::from_millis(100)).is_err(),
            "second alert was debounced"
        );
    }

    #[test]
    fn focus_suppression_applies_only_while_a_tui_is_visible() {
        let (service, received) = service();
        let tui = service.register_tui();
        tui.update(TuiPresenceParams {
            visible: true,
            focused_agent_id: Some("worker".into()),
        });
        let now = Instant::now();
        service.send(&AgentId::from("worker"), "worker", Alert::Request, now);
        tui.update(TuiPresenceParams {
            visible: false,
            focused_agent_id: Some("worker".into()),
        });
        service.send(
            &AgentId::from("worker"),
            "worker",
            Alert::Request,
            now + Duration::from_secs(3),
        );
        assert_eq!(
            received.recv_timeout(Duration::from_secs(1)).unwrap().0,
            "Agent needs input"
        );
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn bridge_registration_lives_exactly_as_long_as_the_connection() {
        let (service, _) = service();
        let agent = AgentId::from("director");
        assert!(!service.bridge_connected(&agent));
        let bridge = service.register_bridge(agent.clone());
        assert!(service.bridge_connected(&agent));
        drop(bridge);
        assert!(!service.bridge_connected(&agent));
    }
}
