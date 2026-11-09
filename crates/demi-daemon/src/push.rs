//! Opt-in director phone alerts. Separate from worker desktop policy: TUI
//! focus and a connected parent do not suppress phone delivery.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use demi_protocol::acp::{NoticeSeverity, SessionUpdate};
use demi_protocol::agent::{Lifecycle, Role, RunStatus, StopReason};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::AgentId;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::daemon::Daemon;
use crate::util::Result;

const IDLE_SETTLE: Duration = Duration::from_secs(2);
const CURL_TIMEOUT: Duration = Duration::from_secs(12);

/// Presence of a complete `[notify.ntfy]` section opts in. The validated URL
/// is never exposed in the daemon protocol, error logs or notification text.
#[derive(Clone)]
pub struct Ntfy {
    endpoint: String,
}

impl std::fmt::Debug for Ntfy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ntfy { endpoint: <redacted> }")
    }
}

impl<'de> Deserialize<'de> for Ntfy {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            server_url: String,
            topic: String,
        }
        let raw = Raw::deserialize(deserializer)?;
        Self::parse(&raw.server_url, &raw.topic).map_err(serde::de::Error::custom)
    }
}

impl Ntfy {
    fn parse(server: &str, topic: &str) -> Result<Self> {
        if server
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
        {
            return Err(
                "notify.ntfy.server_url: expected an HTTP(S) base URL without whitespace".into(),
            );
        }
        let mut url = url::Url::parse(server)
            .map_err(|_| "notify.ntfy.server_url: expected an absolute HTTP(S) base URL")?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("notify.ntfy.server_url: use HTTP(S), a host, and optional path prefix; no credentials, query or fragment".into());
        }
        if topic.is_empty()
            || topic.len() > 64
            || !topic
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        {
            return Err(
                "notify.ntfy.topic: use 1–64 ASCII letters, digits, underscores or dashes".into(),
            );
        }
        url.path_segments_mut()
            .map_err(|_| "notify.ntfy.server_url: invalid base URL")?
            .pop_if_empty()
            .push(topic);
        Ok(Self {
            endpoint: url.into(),
        })
    }

    #[cfg(test)]
    async fn publish(
        &self,
        program: &str,
        alert: Alert,
        name: &str,
        timeout: Duration,
    ) -> Result<()> {
        let (_keep_alive, cancel) = tokio::sync::watch::channel(false);
        self.publish_cancellable(program, alert, name, timeout, cancel)
            .await
    }

    async fn publish_cancellable(
        &self,
        program: &str,
        alert: Alert,
        name: &str,
        timeout: Duration,
        mut cancel: tokio::sync::watch::Receiver<bool>,
    ) -> Result<()> {
        if *cancel.borrow() {
            return Err("ntfy push cancelled for daemon shutdown".into());
        }
        let (title, tag, text) = alert.message();
        // Only the name is dynamic, and it goes through stdin, not a header or
        // shell. Do not send transcripts, questions, error details or repo paths.
        let name: String = name.chars().filter(|c| !c.is_control()).take(120).collect();
        let body = format!("{name}: {text}");
        let mut child = tokio::process::Command::new(program)
            // Must be first: never load ~/.curlrc (which could add actions,
            // authentication, redirects, retries or disable TLS validation).
            .arg("--disable")
            .args(["--silent", "--show-error", "--fail", "--globoff"])
            .args([
                "--proto",
                "=http,https",
                "--connect-timeout",
                "5",
                "--max-time",
                "10",
            ])
            .args([
                "--request",
                "POST",
                "--header",
                "Content-Type: text/plain; charset=utf-8",
            ])
            .args([
                "--header",
                &format!("Title: {title}"),
                "--header",
                &format!("Tags: {tag}"),
            ])
            .args([
                "--header",
                "Priority: 3",
                // Discard response bodies separately; stdout carries only the
                // fixed write-out code. --fail alone accepts redirects (3xx).
                "--output",
                "/dev/null",
                "--write-out",
                "%{http_code}",
                "--data-binary",
                "@-",
                "--url",
                &self.endpoint,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "cannot start curl for ntfy push".to_owned())?;
        let delivery = tokio::time::timeout(timeout, async {
            let mut stdin = child.stdin.take().ok_or("curl stdin unavailable")?;
            stdin
                .write_all(body.as_bytes())
                .await
                .map_err(|_| "cannot write ntfy push body")?;
            drop(stdin);
            let stdout = child.stdout.take().ok_or("curl stdout unavailable")?;
            let mut code = Vec::with_capacity(4);
            stdout
                .take(4)
                .read_to_end(&mut code)
                .await
                .map_err(|_| "cannot read ntfy curl HTTP status")?;
            let status = child
                .wait()
                .await
                .map_err(|_| "cannot wait for ntfy curl")?;
            if !status.success() {
                Err("ntfy curl failed (HTTP or transport error)")
            } else if matches!(code.as_slice(), [b'2', tens, units] if tens.is_ascii_digit() && units.is_ascii_digit())
            {
                Ok(())
            } else {
                Err("ntfy curl failed (expected HTTP 2xx)")
            }
        });
        let sent = tokio::select! {
            sent = delivery => Some(sent),
            _ = cancel.wait_for(|stopping| *stopping) => None,
        };
        match sent {
            Some(Ok(result)) => result.map_err(str::to_owned),
            Some(Err(_)) => {
                // Reap as well as kill, including a misbehaving fake curl.
                let _ = child.kill().await;
                Err("ntfy curl timed out".into())
            }
            None => {
                let _ = child.kill().await;
                Err("ntfy push cancelled for daemon shutdown".into())
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alert {
    Question,
    Error,
    RateLimited,
    Idle,
}

impl Alert {
    fn message(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Question => (
                "Director needs input",
                "question",
                "waiting for your answer in Demi.",
            ),
            Self::Error => (
                "Director error",
                "warning",
                "encountered an error. Check Demi.",
            ),
            Self::RateLimited => (
                "Director rate limited",
                "warning",
                "stopped after a rate limit. Check Demi.",
            ),
            Self::Idle => (
                "Director settled",
                "white_check_mark",
                "finished; no agents have work in progress.",
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IdleKey {
    director: AgentId,
    turn: u32,
    work: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ErrorKey {
    director: AgentId,
    launch: u32,
    run: u64,
    // Historical results with no observed run-start retain their own turn
    // identity rather than borrowing the current run's key.
    settled_turn: Option<u32>,
}

#[derive(Default)]
struct RunAttention {
    run: u64,
    error: Option<(Alert, ErrorKey)>,
    completed: Option<(u32, ErrorKey)>,
}

struct Snapshot {
    director: AgentId,
    name: String,
    launch: u32,
    turn: u32,
    error: Option<Alert>,
    persisted_error: bool,
    questions: Vec<String>,
    // Excludes passive stats/control receipts; those can delay eligibility,
    // but must not re-arm a previously sent settlement.
    meaningful_busy: bool,
    idle: bool,
}

#[derive(Default)]
struct State {
    runs: HashMap<AgentId, RunAttention>,
    work: u64,
    questions_sent: HashSet<String>,
    errors_sent: HashSet<ErrorKey>,
    idle_sent: Option<IdleKey>,
    historical_idle: Option<IdleKey>,
    idle_since: Option<(IdleKey, Instant)>,
    failure_logged: bool,
}

impl State {
    fn error(&self, snapshot: &Snapshot) -> Option<Alert> {
        let latched = self
            .runs
            .get(&snapshot.director)
            .and_then(|run| run.error.as_ref());
        if snapshot.error.is_some() && latched.is_some_and(|(_, key)| key.launch != snapshot.launch)
        {
            return snapshot.error;
        }
        let latched = latched.map(|(alert, _)| *alert);
        if snapshot.error == Some(Alert::RateLimited) || latched == Some(Alert::RateLimited) {
            Some(Alert::RateLimited)
        } else {
            latched
                .or(snapshot.error)
                .or(snapshot.persisted_error.then_some(Alert::Error))
        }
    }

    fn error_key(&self, snapshot: &Snapshot) -> ErrorKey {
        let run = self.runs.get(&snapshot.director);
        if let Some((_, key)) = run.and_then(|run| run.error.as_ref())
            && (snapshot.error.is_none() || key.launch == snapshot.launch)
        {
            return key.clone();
        }
        if snapshot.error.is_some() {
            return ErrorKey {
                director: snapshot.director.clone(),
                launch: snapshot.launch,
                run: run.map_or(0, |run| run.run),
                settled_turn: None,
            };
        }
        if let Some((turn, key)) = run.and_then(|run| run.completed.as_ref())
            && *turn == snapshot.turn
        {
            return key.clone();
        }
        ErrorKey {
            director: snapshot.director.clone(),
            launch: 0,
            run: 0,
            settled_turn: Some(snapshot.turn),
        }
    }

    fn idle_key(&self, snapshot: &Snapshot) -> IdleKey {
        IdleKey {
            director: snapshot.director.clone(),
            turn: snapshot.turn,
            work: self.work,
        }
    }

    fn baseline(&mut self, snapshot: Option<&Snapshot>) {
        let Some(snapshot) = snapshot else {
            return;
        };
        self.questions_sent
            .extend(snapshot.questions.iter().cloned());
        if self.error(snapshot).is_some() {
            self.errors_sent.insert(self.error_key(snapshot));
        }
        // Live activity from any already-restored actor is never historical,
        // even when it precedes the root's baseline. Replay never advances work.
        let historical = IdleKey {
            director: snapshot.director.clone(),
            turn: snapshot.turn,
            work: 0,
        };
        self.historical_idle = Some(historical.clone());
        if !snapshot.meaningful_busy {
            self.idle_sent = Some(historical);
        }
    }

    fn finish_idle_baseline(&mut self, snapshot: Option<&Snapshot>) {
        let Some(snapshot) = snapshot else {
            return;
        };
        let key = self.idle_key(snapshot);
        if self.historical_idle.as_ref() == Some(&key) {
            // Only aggregate idle waits for every actor. If fresh work/result
            // arrived meanwhile, its different ticket must not be consumed.
            self.idle_sent = (!snapshot.meaningful_busy).then_some(key);
        }
    }

    fn evaluate(&mut self, snapshot: &Snapshot, now: Instant) -> Vec<Alert> {
        let mut alerts = Vec::new();
        let new_question = snapshot
            .questions
            .iter()
            .any(|id| !self.questions_sent.contains(id));
        self.questions_sent
            .extend(snapshot.questions.iter().cloned());
        if new_question {
            alerts.push(Alert::Question);
        }
        let error = self.error(snapshot);
        if let Some(error) = error
            && self.errors_sent.insert(self.error_key(snapshot))
        {
            alerts.push(error);
        }
        // Questions and errors have independent identities. Neither masks the
        // other, and settlement cannot re-key an error from this active run.
        if !snapshot.idle || error.is_some() || !snapshot.questions.is_empty() {
            self.idle_since = None;
            return alerts;
        }
        let key = self.idle_key(snapshot);
        if self.idle_sent.as_ref() == Some(&key) {
            self.idle_since = None;
            return alerts;
        }
        match &self.idle_since {
            Some((candidate, since)) if candidate == &key => {
                if now.saturating_duration_since(*since) >= IDLE_SETTLE {
                    self.idle_sent = Some(key);
                    self.idle_since = None;
                    alerts.push(Alert::Idle);
                }
            }
            _ => self.idle_since = Some((key, now)),
        }
        alerts
    }
}

pub(crate) struct PushService {
    state: Mutex<State>,
    curl: String,
    started: AtomicBool,
    ready: AtomicBool, // root attention baseline; independent of other actors
    idle_ready: AtomicBool,
    stopping: AtomicBool,
    cancel: tokio::sync::watch::Sender<bool>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Default for PushService {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            curl: "curl".into(),
            started: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            idle_ready: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            cancel: tokio::sync::watch::channel(false).0,
            tasks: Mutex::default(),
        }
    }
}

impl PushService {
    #[cfg(test)]
    pub(crate) fn testing(curl: String) -> Self {
        Self {
            curl,
            ..Self::default()
        }
    }

    pub fn start(&self, daemon: &Daemon, _now: Instant) {
        if daemon.cfg.ntfy.is_some() {
            self.started.store(true, Ordering::Relaxed);
            self.baseline_when_restored(daemon);
        }
    }

    fn baseline_when_restored(&self, daemon: &Daemon) -> bool {
        if !self.started.load(Ordering::Relaxed) {
            return false;
        }
        let Ok(snapshot) = self.condition(daemon) else {
            return false;
        };
        if snapshot
            .as_ref()
            .is_some_and(|root| !daemon.notification_actor_restored(&root.director))
        {
            return false;
        }
        let mut state = self.state.lock().unwrap();
        if !self.ready.load(Ordering::Relaxed) {
            state.baseline(snapshot.as_ref());
            self.ready.store(true, Ordering::Relaxed);
        }
        if !self.idle_ready.load(Ordering::Relaxed) && daemon.notifications_restored() {
            state.finish_idle_baseline(snapshot.as_ref());
            self.idle_ready.store(true, Ordering::Relaxed);
        }
        true
    }

    /// Before applying a root record past its own replay cursor, consume only
    /// the preceding historical snapshot. Unrelated replay cannot delay/drop
    /// this root's new questions or transient (nonpersisted) error notices.
    pub fn live_boundary(&self, daemon: &Daemon, agent: &AgentId) {
        if daemon.cfg.ntfy.is_none()
            || self.ready.load(Ordering::Relaxed)
            || self.stopping.load(Ordering::Relaxed)
        {
            return;
        }
        let Ok(Some(record)) = daemon.reg.agent(agent) else {
            return;
        };
        if record.role != Role::Director || record.parent_id.is_some() {
            return;
        }
        let Ok(snapshot) = self.condition(daemon) else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if !self.ready.load(Ordering::Relaxed) {
            state.baseline(snapshot.as_ref());
            self.ready.store(true, Ordering::Relaxed);
        }
    }

    pub fn run_started(&self, daemon: &Daemon, agent: &AgentId, generation: u64) {
        if daemon.cfg.ntfy.is_none() || self.stopping.load(Ordering::Relaxed) {
            return;
        }
        let Ok(Some(record)) = daemon.reg.agent(agent) else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        state.work = state.work.wrapping_add(1);
        state.idle_since = None;
        if record.role == Role::Director && record.parent_id.is_none() {
            let run = state.runs.entry(agent.clone()).or_default();
            run.run = generation;
            run.error = None;
        }
    }

    pub fn settled(&self, daemon: &Daemon, agent: &AgentId, launch: u32) {
        if daemon.cfg.ntfy.is_none() {
            return;
        }
        let Ok(Some(record)) = daemon.reg.agent(agent) else {
            return;
        };
        if record.role != Role::Director || record.parent_id.is_some() {
            return;
        }
        let Ok(Some(result)) = daemon.reg.result(agent, false) else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        let run = state.runs.entry(agent.clone()).or_default();
        run.completed = Some((
            result.turn,
            ErrorKey {
                director: agent.clone(),
                launch,
                run: run.run,
                settled_turn: None,
            },
        ));
    }

    /// Called only for live normalized events, never historical replay.
    pub fn observe(&self, daemon: &Daemon, agent: &AgentId, event: &AgentEvent) {
        if daemon.cfg.ntfy.is_none() || self.stopping.load(Ordering::Relaxed) {
            return;
        }
        let working = matches!(
            event,
            AgentEvent::Status {
                status: RunStatus::Thinking
                    | RunStatus::Tool
                    | RunStatus::Compacting
                    | RunStatus::Retrying,
                ..
            }
        );
        let error = match event {
            AgentEvent::Status {
                status: RunStatus::Error,
                ..
            } => Some(Alert::Error),
            AgentEvent::Status {
                status: RunStatus::RateLimited,
                ..
            } => Some(Alert::RateLimited),
            AgentEvent::Update(SessionUpdate::Notice(notice))
                if notice.severity == NoticeSeverity::Error =>
            {
                Some(
                    if notice.title.to_ascii_lowercase().contains("rate limit") {
                        Alert::RateLimited
                    } else {
                        Alert::Error
                    },
                )
            }
            _ => None,
        };
        if !working && error.is_none() {
            return;
        }
        let Ok(Some(record)) = daemon.reg.agent(agent) else {
            return;
        };
        let launch = if error.is_some() {
            daemon
                .reg
                .latest_launch(agent)
                .ok()
                .flatten()
                .map_or(0, |launch| launch.n)
        } else {
            0
        };
        let mut state = self.state.lock().unwrap();
        if working {
            state.work = state.work.wrapping_add(1);
            state.idle_since = None;
        }
        if record.role != Role::Director || record.parent_id.is_some() {
            return;
        }
        let run = state.runs.entry(agent.clone()).or_default();
        // Work status includes manual compaction, not just an agent run.
        // Only the driver's explicit run-start generation may reset identity.
        if let Some(error) = error
            && !run
                .error
                .as_ref()
                .is_some_and(|(alert, key)| *alert == Alert::RateLimited && key.launch == launch)
        {
            run.error = Some((
                error,
                ErrorKey {
                    director: agent.clone(),
                    launch,
                    run: run.run,
                    settled_turn: None,
                },
            ));
        }
    }

    fn condition(&self, daemon: &Daemon) -> Result<Option<Snapshot>> {
        let agents = daemon.reg.agents()?;
        let mut directors = agents
            .iter()
            .filter(|a| a.role == Role::Director && a.parent_id.is_none());
        let Some(director) = directors.next() else {
            return Ok(None);
        };
        if directors.next().is_some() {
            return Ok(None);
        }
        let result = daemon.reg.result(&director.id, false)?;
        let turn = result.as_ref().map_or(0, |r| r.turn);
        let requests = daemon.reg.open_requests(Some(&director.id))?;
        let error = if matches!(
            director.lifecycle,
            Lifecycle::Stopped(StopReason::RateLimited { .. })
        ) || director.run_status == RunStatus::RateLimited
        {
            Some(Alert::RateLimited)
        } else if matches!(
            director.lifecycle,
            Lifecycle::Failed { .. } | Lifecycle::Interrupted { .. }
        ) || director.run_status == RunStatus::Error
        {
            Some(Alert::Error)
        } else {
            None
        };
        // Running is a process lifecycle, not a busy status. Inspect the whole
        // tree, but distinguish meaningful work from passive statistics I/O.
        let mut meaningful_busy = !daemon.reg.open_requests(None)?.is_empty();
        let mut passive_busy = false;
        for agent in &agents {
            meaningful_busy |= matches!(
                agent.lifecycle,
                Lifecycle::Queued | Lifecycle::Starting | Lifecycle::Attached
            ) || (agent.lifecycle == Lifecycle::Running
                && (agent.run_status != RunStatus::Idle
                    || agent.stop_intent.is_some()
                    || !daemon.reg.row(agent)?.queued.is_empty()))
                || crate::daemon::RegistryPendingDeliveries.has_pending(&daemon.reg, &agent.id)?;
            passive_busy |= agent.lifecycle == Lifecycle::Running
                && daemon
                    .existing_handle(&agent.id)
                    .is_some_and(|h| h.notification_busy());
        }
        let idle = director.lifecycle == Lifecycle::Running
            && director.run_status == RunStatus::Idle
            && result
                .as_ref()
                .is_some_and(|r| r.status == TurnStatus::Done)
            && !meaningful_busy
            && !passive_busy;
        Ok(Some(Snapshot {
            director: director.id.clone(),
            name: director.name.clone(),
            turn,
            launch: daemon
                .reg
                .latest_launch(&director.id)?
                .map_or(0, |launch| launch.n),
            error,
            persisted_error: director.run_status == RunStatus::Idle
                && result
                    .as_ref()
                    .is_some_and(|result| result.status == TurnStatus::Error),
            questions: requests.into_iter().map(|r| r.id.0).collect(),
            meaningful_busy,
            idle,
        }))
    }

    /// Called after reconciliation for a silent baseline, on director attention
    /// events/lifecycle changes, and every two seconds for aggregate idle.
    /// Polling never retries a failed transition or sends idle spam.
    pub fn check(self: &std::sync::Arc<Self>, daemon: &Daemon, now: Instant) {
        let Some(config) = daemon.cfg.ntfy.clone() else {
            return;
        };
        if !self.baseline_when_restored(daemon) {
            return;
        }
        let (snapshot, alerts) = {
            // Keep run identity and its registry snapshot in one decision;
            // concurrent row/poll checks must not re-key an old error.
            let mut state = self.state.lock().unwrap();
            let Ok(Some(mut snapshot)) = self.condition(daemon) else {
                state.idle_since = None;
                return;
            };
            snapshot.idle &=
                self.idle_ready.load(Ordering::Relaxed) && daemon.notifications_restored();
            let alerts = state.evaluate(&snapshot, now);
            (snapshot, alerts)
        };
        for alert in alerts {
            let mut tasks = self.tasks.lock().unwrap();
            if self.stopping.load(Ordering::Relaxed) {
                return;
            }
            tasks.retain(|task| !task.is_finished());
            let cancel = self.cancel.subscribe();
            let config = config.clone();
            let name = snapshot.name.clone();
            let service = self.clone();
            tasks.push(tokio::spawn(async move {
                if let Err(error) = config
                    .publish_cancellable(&service.curl, alert, &name, CURL_TIMEOUT, cancel)
                    .await
                    && !service.stopping.load(Ordering::Relaxed)
                {
                    let mut state = service.state.lock().unwrap();
                    if !state.failure_logged {
                        state.failure_logged = true;
                        eprintln!(
                            "demid: ntfy push failed (later transitions still attempted): {error}"
                        );
                    }
                }
            }));
        }
    }

    /// Normal daemon shutdown cancels, kills and reaps every in-flight curl
    /// before server.rs calls process::exit. Hard OS kills remain outside it.
    pub async fn shutdown(&self) {
        let tasks = {
            let mut tasks = self.tasks.lock().unwrap();
            self.stopping.store(true, Ordering::Relaxed);
            self.started.store(false, Ordering::Relaxed);
            self.ready.store(false, Ordering::Relaxed);
            self.idle_ready.store(false, Ordering::Relaxed);
            self.cancel.send_replace(true);
            std::mem::take(&mut *tasks)
        };
        for task in tasks {
            let _ = task.await;
        }
    }
}

// Needed for RegistryPendingDeliveries::has_pending, without alternative stores.
use crate::daemon::PendingDeliveryGuard;

#[cfg(test)]
#[path = "push_tests.rs"]
mod tests;
