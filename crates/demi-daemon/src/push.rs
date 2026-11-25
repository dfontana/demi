//! Opt-in director phone alerts. Separate from worker desktop policy: TUI
//! focus and a connected parent do not suppress phone delivery.

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use demi_protocol::acp::{NoticeSeverity, SessionUpdate};
use demi_protocol::agent::{Lifecycle, RunStatus, StopReason};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::AgentId;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::daemon::Daemon;
use crate::registry::AgentRecord;
use crate::util::Result;

const IDLE_SETTLE: Duration = Duration::from_secs(2);
/// curl's own deadlines (whole seconds, as its arguments); the outer
/// kill-and-reap [`CURL_TIMEOUT`] exceeds both.
const CURL_CONNECT_TIMEOUT_SECS: u64 = 5;
const CURL_MAX_TIME_SECS: u64 = 10;
const CURL_TIMEOUT: Duration = Duration::from_secs(CURL_MAX_TIME_SECS + 2);
/// ntfy's normal priority; the only one Demi sends.
const PRIORITY_HEADER: &str = "Priority: 3";
/// The director name in a push body is cut to this many characters.
const NAME_MAX_CHARS: usize = 120;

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
        // Only the name is dynamic, and it goes through stdin, not a header or
        // shell. Do not send transcripts, questions, error details or repo paths.
        let name: String = name
            .chars()
            .filter(|c| !c.is_control())
            .take(NAME_MAX_CHARS)
            .collect();
        let body = format!("{name}: {}", alert.text());
        let mut child = tokio::process::Command::new(program)
            // Must be first: never load ~/.curlrc (which could add actions,
            // authentication, redirects, retries or disable TLS validation).
            .arg("--disable")
            .args(["--silent", "--show-error", "--fail", "--globoff"])
            .args(["--proto", "=http,https"])
            .args([
                "--connect-timeout",
                &CURL_CONNECT_TIMEOUT_SECS.to_string(),
                "--max-time",
                &CURL_MAX_TIME_SECS.to_string(),
            ])
            .args([
                "--request",
                "POST",
                "--header",
                "Content-Type: text/plain; charset=utf-8",
            ])
            .args([
                "--header",
                &format!("Title: {}", alert.title()),
                "--header",
                &format!("Tags: {}", alert.tag()),
            ])
            .args([
                "--header",
                PRIORITY_HEADER,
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
    /// The push's static `Title` header.
    fn title(self) -> &'static str {
        match self {
            Self::Question => "Director needs input",
            Self::Error => "Director error",
            Self::RateLimited => "Director rate limited",
            Self::Idle => "Director settled",
        }
    }

    /// The push's static ntfy emoji-shortcode `Tags` header.
    fn tag(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Error | Self::RateLimited => "warning",
            Self::Idle => "white_check_mark",
        }
    }

    /// The body after the director's name.
    fn text(self) -> &'static str {
        match self {
            Self::Question => "waiting for your answer in Demi.",
            Self::Error => "encountered an error. Check Demi.",
            Self::RateLimited => "stopped after a rate limit. Check Demi.",
            Self::Idle => "finished; no agents have work in progress.",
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
    /// Every actor in this root's tree has finished restoring its event stream.
    tree_restored: bool,
}

/// How far the service has come. Only the order matters: a root record can
/// go live (and take the root baseline) before `start`, and nothing sends
/// before `start`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Not started, nothing baselined.
    #[default]
    NotStarted,
    /// Not started, but a live root record already took the root baseline.
    RootBaselinedEarly,
    /// Started; the root baseline waits until the root's actor is restored.
    Started,
    /// The root's attention (questions, errors) is baselined; aggregate idle
    /// waits until every actor is restored.
    RootBaselined,
    /// Both baselines are taken; every transition may alert.
    IdleBaselined,
}

impl Phase {
    fn started(self) -> bool {
        matches!(
            self,
            Self::Started | Self::RootBaselined | Self::IdleBaselined
        )
    }

    fn root_baselined(self) -> bool {
        matches!(
            self,
            Self::RootBaselinedEarly | Self::RootBaselined | Self::IdleBaselined
        )
    }
}

#[derive(Default)]
struct State {
    phase: Phase,
    runs: HashMap<AgentId, RunAttention>,
    work: u64,
    questions_sent: HashSet<String>,
    errors_sent: HashSet<ErrorKey>,
    idle_sent: Option<IdleKey>,
    historical_idle: Option<IdleKey>,
    idle_since: Option<(IdleKey, Instant)>,
}

#[derive(Default)]
struct ServiceState {
    started: bool,
    stopping: bool,
    failure_logged: bool,
    roots: HashMap<AgentId, State>,
    non_roots: HashSet<AgentId>,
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
        // Live activity from any already-restored tree member is never
        // historical, even when it precedes the root's baseline. Replay never
        // advances work.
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

    fn evaluate_attention(&mut self, snapshot: &Snapshot) -> Vec<Alert> {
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
        if let Some(error) = self.error(snapshot)
            && self.errors_sent.insert(self.error_key(snapshot))
        {
            alerts.push(error);
        }
        alerts
    }

    fn evaluate_idle(&mut self, snapshot: &Snapshot, now: Instant) -> Option<Alert> {
        // Questions and errors have independent identities. Neither masks the
        // other, and settlement cannot re-key an error from this active run.
        if !snapshot.idle || self.error(snapshot).is_some() || !snapshot.questions.is_empty() {
            self.idle_since = None;
            return None;
        }
        let key = self.idle_key(snapshot);
        if self.idle_sent.as_ref() == Some(&key) {
            self.idle_since = None;
            return None;
        }
        match &self.idle_since {
            Some((candidate, since)) if candidate == &key => {
                if now.saturating_duration_since(*since) >= IDLE_SETTLE {
                    self.idle_sent = Some(key);
                    self.idle_since = None;
                    Some(Alert::Idle)
                } else {
                    None
                }
            }
            _ => {
                self.idle_since = Some((key, now));
                None
            }
        }
    }

    fn evaluate(&mut self, snapshot: &Snapshot, now: Instant) -> Vec<Alert> {
        let mut alerts = self.evaluate_attention(snapshot);
        if let Some(alert) = self.evaluate_idle(snapshot, now) {
            alerts.push(alert);
        }
        alerts
    }
}

pub(crate) struct PushService {
    state: Mutex<ServiceState>,
    curl: String,
    cancel: tokio::sync::watch::Sender<bool>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Default for PushService {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            curl: "curl".into(),
            cancel: tokio::sync::watch::channel(false).0,
            tasks: Mutex::default(),
        }
    }
}

impl PushService {
    /// Return the parentless director which owns this agent's current tree.
    /// Each peer director has an independent push state and idle boundary.
    fn root_director(daemon: &Daemon, agent: &AgentRecord) -> Result<Option<AgentRecord>> {
        let mut current = agent.clone();
        let mut visited = HashSet::new();
        loop {
            if current.is_root_director() {
                return Ok(Some(current));
            }
            let Some(parent) = current.parent_id.as_ref() else {
                return Ok(None);
            };
            if !visited.insert(parent.clone()) {
                return Ok(None);
            }
            let Some(record) = daemon.reg.agent(parent)? else {
                return Ok(None);
            };
            current = record;
        }
    }

    #[cfg(test)]
    pub(crate) fn testing(curl: String) -> Self {
        Self {
            curl,
            ..Self::default()
        }
    }

    fn stopping(&self) -> bool {
        self.state.lock().unwrap().stopping
    }

    pub fn start(&self, daemon: &Daemon) {
        if daemon.cfg.ntfy.is_none() {
            return;
        }
        let Ok(agents) = daemon.reg.agents() else {
            return;
        };
        let roots: Vec<_> = agents
            .iter()
            .filter(|agent| agent.is_root_director())
            .map(|agent| agent.id.clone())
            .collect();
        {
            let mut state = self.state.lock().unwrap();
            state.started = true;
            for root in &roots {
                let root_state = state.roots.entry(root.clone()).or_default();
                root_state.phase = match root_state.phase {
                    Phase::NotStarted => Phase::Started,
                    Phase::RootBaselinedEarly => Phase::RootBaselined,
                    phase => phase,
                };
            }
        }
        for root in roots {
            self.baseline_when_restored(daemon, &root);
        }
    }

    fn baseline_when_restored(&self, daemon: &Daemon, director: &AgentId) -> bool {
        {
            let mut state = self.state.lock().unwrap();
            if !state.started || state.stopping {
                return false;
            }
            let root_state = state.roots.entry(director.clone()).or_default();
            if root_state.phase == Phase::IdleBaselined {
                return true;
            }
            if root_state.phase == Phase::NotStarted {
                root_state.phase = Phase::Started;
            }
            if !root_state.phase.started() && !root_state.phase.root_baselined() {
                return false;
            }
        }
        let Ok(Some(snapshot)) = self.condition(daemon, director) else {
            return false;
        };
        if !daemon.notification_actor_restored(director) {
            return false;
        }
        let mut state = self.state.lock().unwrap();
        if state.stopping {
            return false;
        }
        let root_state = state.roots.entry(director.clone()).or_default();
        if root_state.phase == Phase::Started {
            root_state.baseline(Some(&snapshot));
            root_state.phase = Phase::RootBaselined;
        }
        if root_state.phase == Phase::RootBaselined && snapshot.tree_restored {
            root_state.finish_idle_baseline(Some(&snapshot));
            root_state.phase = Phase::IdleBaselined;
        }
        true
    }

    /// Before applying a root record past its own replay cursor, consume only
    /// the preceding historical snapshot. Unrelated replay cannot delay/drop
    /// this root's new questions or transient (nonpersisted) error notices.
    pub fn live_boundary(&self, daemon: &Daemon, agent: &AgentId) {
        if daemon.cfg.ntfy.is_none() {
            return;
        }
        {
            let state = self.state.lock().unwrap();
            if state.stopping
                || state.non_roots.contains(agent)
                || state
                    .roots
                    .get(agent)
                    .is_some_and(|root| root.phase.root_baselined())
            {
                return;
            }
        }
        let Ok(Some(record)) = daemon.reg.agent(agent) else {
            return;
        };
        if !record.is_root_director() {
            let mut state = self.state.lock().unwrap();
            if !state.stopping {
                state.non_roots.insert(agent.clone());
            }
            return;
        }
        let Ok(snapshot) = self.condition(daemon, agent) else {
            return;
        };
        let Some(snapshot) = snapshot else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if state.stopping {
            return;
        }
        let started = state.started;
        let root_state = state.roots.entry(agent.clone()).or_default();
        if root_state.phase.root_baselined() {
            return;
        }
        root_state.baseline(Some(&snapshot));
        root_state.phase = if started {
            Phase::RootBaselined
        } else {
            Phase::RootBaselinedEarly
        };
    }

    pub fn run_started(&self, daemon: &Daemon, agent: &AgentId, generation: u64) {
        if daemon.cfg.ntfy.is_none() || self.stopping() {
            return;
        }
        let Ok(Some(record)) = daemon.reg.agent(agent) else {
            return;
        };
        let Ok(Some(director)) = Self::root_director(daemon, &record) else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if state.stopping {
            return;
        }
        let root_state = state.roots.entry(director.id.clone()).or_default();
        root_state.work = root_state.work.wrapping_add(1);
        root_state.idle_since = None;
        if record.id == director.id {
            let run = root_state.runs.entry(agent.clone()).or_default();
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
        if !record.is_root_director() {
            return;
        }
        let Ok(Some(result)) = daemon.reg.result(agent, false) else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        if state.stopping {
            return;
        }
        let root_state = state.roots.entry(agent.clone()).or_default();
        let run = root_state.runs.entry(agent.clone()).or_default();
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
        if daemon.cfg.ntfy.is_none() || self.stopping() {
            return;
        }
        let working = matches!(event, AgentEvent::Status { status, .. } if status.is_working());
        let error = match event {
            AgentEvent::Status {
                status: RunStatus::Error,
                ..
            } => Some(Alert::Error),
            AgentEvent::Status {
                status: RunStatus::RateLimited,
                ..
            } => Some(Alert::RateLimited),
            // A rate-limited status precedes its error notice and latches
            // below, so the notice cannot downgrade it to an error.
            AgentEvent::Update(SessionUpdate::Notice(notice))
                if notice.severity == NoticeSeverity::Error =>
            {
                Some(Alert::Error)
            }
            _ => None,
        };
        if !working && error.is_none() {
            return;
        }
        let Ok(Some(record)) = daemon.reg.agent(agent) else {
            return;
        };
        let Ok(Some(director)) = Self::root_director(daemon, &record) else {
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
        if state.stopping {
            return;
        }
        let root_state = state.roots.entry(director.id.clone()).or_default();
        if working {
            root_state.work = root_state.work.wrapping_add(1);
            root_state.idle_since = None;
        }
        if record.id != director.id {
            return;
        }
        let run = root_state.runs.entry(agent.clone()).or_default();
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

    fn condition(&self, daemon: &Daemon, director_id: &AgentId) -> Result<Option<Snapshot>> {
        let agents = daemon.reg.agents()?;
        let Some(director) = agents
            .iter()
            .find(|a| a.id == *director_id && a.is_root_director())
        else {
            return Ok(None);
        };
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
        // Only this director and its currently linked descendants form the
        // aggregate tree. Human-parented workers and retired, detached rows
        // are separate trees and must not delay this director's idle notice.
        let mut tree_ids = HashSet::from([director.id.clone()]);
        let mut parents = vec![director.id.clone()];
        while let Some(parent) = parents.pop() {
            for child in agents
                .iter()
                .filter(|agent| agent.parent_id.as_ref() == Some(&parent))
            {
                if tree_ids.insert(child.id.clone()) {
                    parents.push(child.id.clone());
                }
            }
        }

        // Queued and starting rows represent explicit admitted/pending work;
        // attached rows are still being driven by the owner. Parked/stopped/
        // exited/failed rows are terminal, not work by themselves. A running
        // process is work unless both its public status and private actor
        // telemetry confirm quiet (the accepted-prompt -> agent_start gap).
        let mut meaningful_busy = false;
        let mut passive_busy = false;
        let mut tree_restored = true;
        for agent in agents.iter().filter(|agent| tree_ids.contains(&agent.id)) {
            tree_restored &= daemon.notification_actor_restored(&agent.id);
            meaningful_busy |= !daemon.reg.open_requests(Some(&agent.id))?.is_empty()
                || matches!(
                    agent.lifecycle,
                    Lifecycle::Queued | Lifecycle::Starting | Lifecycle::Attached
                )
                || (agent.lifecycle == Lifecycle::Running
                    && (agent.run_status != RunStatus::Idle
                        || agent.stop_intent.is_some()
                        || !daemon.reg.row(agent)?.queued.is_empty()))
                || daemon.reg.has_pending_delivery(&agent.id)?;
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
            tree_restored,
        }))
    }

    /// Recheck after a row changes. Each root retains its own attention and
    /// idle state; a descendant can advance only its current root's idle.
    /// This lets the last delegate's settlement start the existing debounce
    /// without waiting for another director turn.
    pub fn row_changed(
        self: &std::sync::Arc<Self>,
        daemon: &Daemon,
        agent: &AgentId,
        now: Instant,
    ) {
        if daemon.cfg.ntfy.is_none() || self.stopping() {
            return;
        }
        let Ok(Some(record)) = daemon.reg.agent(agent) else {
            return;
        };
        let Ok(Some(director)) = Self::root_director(daemon, &record) else {
            return;
        };
        if record.is_root_director() {
            self.check_inner(daemon, &director.id, now, true);
        } else {
            self.check_idle(daemon, &director.id, now);
        }
    }

    /// Called after reconciliation for a silent baseline, on director attention
    /// events/lifecycle changes, and every two seconds for aggregate idle.
    /// Polling never retries a failed transition or sends idle spam.
    pub fn check(self: &std::sync::Arc<Self>, daemon: &Daemon, now: Instant) {
        if daemon.cfg.ntfy.is_none() || self.stopping() {
            return;
        }
        let Ok(agents) = daemon.reg.agents() else {
            return;
        };
        let roots: Vec<_> = agents
            .iter()
            .filter(|agent| agent.is_root_director())
            .map(|agent| agent.id.clone())
            .collect();
        for root in roots {
            self.check_inner(daemon, &root, now, true);
        }
    }

    fn check_idle(self: &std::sync::Arc<Self>, daemon: &Daemon, director: &AgentId, now: Instant) {
        self.check_inner(daemon, director, now, false);
    }

    fn check_inner(
        self: &std::sync::Arc<Self>,
        daemon: &Daemon,
        director: &AgentId,
        now: Instant,
        attention: bool,
    ) {
        let Some(config) = daemon.cfg.ntfy.clone() else {
            return;
        };
        if self.stopping() || !self.baseline_when_restored(daemon, director) {
            return;
        }
        let (snapshot, alerts) = {
            // Keep this root's run identity and registry snapshot in one
            // decision; another director cannot re-key its errors or idle.
            let mut service = self.state.lock().unwrap();
            if service.stopping {
                return;
            }
            let root_state = service.roots.entry(director.clone()).or_default();
            let Ok(Some(mut snapshot)) = self.condition(daemon, director) else {
                root_state.idle_since = None;
                return;
            };
            snapshot.idle &= root_state.phase == Phase::IdleBaselined && snapshot.tree_restored;
            let alerts = if attention {
                root_state.evaluate(&snapshot, now)
            } else {
                root_state
                    .evaluate_idle(&snapshot, now)
                    .into_iter()
                    .collect()
            };
            (snapshot, alerts)
        };
        for alert in alerts {
            let mut tasks = self.tasks.lock().unwrap();
            if self.stopping() {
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
                {
                    let mut state = service.state.lock().unwrap();
                    if !state.stopping && !state.failure_logged {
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
            self.state.lock().unwrap().stopping = true;
            self.cancel.send_replace(true);
            std::mem::take(&mut *tasks)
        };
        for task in tasks {
            let _ = task.await;
        }
    }
}

#[cfg(test)]
#[path = "push_tests.rs"]
mod tests;
