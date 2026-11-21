//! One task per agent (DESIGN §4). It owns the current launch's codec and
//! shim connection, decodes every log record (both directions) into events,
//! folds them into the transcript and registry, and publishes them.
//!
//! All state comes from the shim log. After a daemon restart the actor
//! replays only the current live launch from seq 1; registry writes
//! are idempotent and side actions (stats requests, closing stdin) only
//! happen for records past the persisted `last_seq`.

#[cfg(test)]
mod connected_actor;
mod control;
mod idle_park;
mod launch;
mod lease;
mod log;
#[cfg(test)]
mod refusal_tests;
mod ring;
mod send;
#[cfg(test)]
mod send_tests;
mod stale;
mod stop;

use control::PendingControl;
pub use ring::Ring;

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::admission::LaunchIntent;
use crate::attach::Lease;
use crate::history::Live;
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Driver;
use demi_protocol::agent::{AutoPark, Lifecycle, RunStatus};
use demi_protocol::attach::{AttachResult, AttachStatus, LeaseState};
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlResult, CompactResult, ConfigureResult, ModelsResult,
};
use demi_protocol::daemon::{Disposition, IdParams, Notification, SendMode, StopMode};
use demi_protocol::history::{RemoveResult, RemoveWorkspace, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, Timestamp};
use demi_protocol::interaction::InteractionResponse;
use demi_protocol::meta::Origin;
use demi_protocol::transcript::Transcript;
use demi_shim::ShimRequest;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::daemon::Daemon;
use crate::registry::{AgentRecord, StopIntent};
use crate::shim::{ShimConn, ShimMsg};
use crate::util::{Result, now};

/// How long a park waits for the turn to settle before closing stdin anyway.
const PARK_GRACE: Duration = Duration::from_secs(10);
const KILL_GRACE: Duration = Duration::from_secs(5);
/// A park found under way after a restart closes stdin this soon.
const RESTORED_STOP: Duration = Duration::from_secs(1);
/// How long a lost connection to a live shim is retried.
const RECONNECT: Duration = Duration::from_secs(5);
/// Delay between attempts to reconnect to a live shim.
const RECONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(250);
/// How long an acknowledged shim gets to exit and release the session lock.
const SHIM_EXIT_GRACE: Duration = Duration::from_secs(2);
/// Delay between checks for the shim to release its session lock.
const SHIM_EXIT_POLL_INTERVAL: Duration = Duration::from_millis(5);
/// Interval for checking attach lease state while the actor is running.
const ATTACH_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// Idle state and delivery blockers are rechecked at a low rate while a
/// worker is otherwise idle; the timer itself remains a monotonic deadline.
const AUTO_PARK_RECHECK: Duration = Duration::from_secs(5);
/// Minimum interval between auto-park checks.
const AUTO_PARK_MIN_RECHECK: Duration = Duration::from_millis(10);
/// Mid-run usage/context refreshes (at Pi `turn_end`) are at most this
/// frequent; the settle-time refresh always runs.
const TURN_STATS_EVERY: Duration = Duration::from_secs(10);
const PI_EXITED_BEFORE_REPLY: &str = "Pi exited before replying";
const AGENT_NOT_RUNNING: &str = "the agent is not running";
const AGENT_STOPPING: &str = "the agent is stopping";
const SHIM_CONNECTION_FAILED: &str = "the shim connection failed";
const DELIVERY_ACK_REFUSAL: &str = "harness cannot acknowledge deliveries";
const ATTACH_LEASE_REFUSAL: &str = "attach lease owns the session";
const DIRECTOR_ATTACH_REFUSAL: &str =
    "director has an active attach lease; return it to Demi before replacing its session";

#[derive(Debug)]
pub(crate) enum AttachReleaseError {
    NoActiveLease,
    TooLate,
    /// A harness holds the session lock; `agent` names the agent to attach.
    SessionLocked {
        agent: String,
    },
    ZmxSessionLive {
        session: String,
    },
    LeaseLost,
}

impl std::fmt::Display for AttachReleaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoActiveLease => f.write_str("no active attach lease"),
            Self::TooLate => {
                f.write_str("too late to cancel: the turn settled and the handoff is under way")
            }
            Self::SessionLocked { agent } => write!(
                f,
                "a harness still holds the agent's session lock; if Pi is attached, quit it from `demi attach {agent}`, otherwise the handoff is still finishing: retry in a moment"
            ),
            Self::ZmxSessionLive { session } => {
                write!(f, "zmx session {session} is live; attach and quit Pi first")
            }
            Self::LeaseLost => f.write_str("lease lost"),
        }
    }
}

pub enum Cmd {
    Admitted(LaunchIntent),
    /// Result push: completes only at a correlated harness receipt.
    Deliver {
        text: String,
        reply: oneshot::Sender<Result<()>>,
    },
    AttachBegin {
        force: bool,
        reply: oneshot::Sender<Result<AttachResult>>,
    },
    AttachEnd {
        lease_id: String,
        reply: oneshot::Sender<Result<AttachStatus>>,
    },
    Send {
        text: String,
        mode: SendMode,
        origin: Origin,
        reply: oneshot::Sender<Result<Disposition>>,
    },
    /// Replies with the texts cleared from the harness's queue.
    Interrupt {
        reply: oneshot::Sender<Result<Vec<String>>>,
    },
    /// Replies with the texts cleared from the harness's queue; the turn runs on.
    Dequeue {
        reply: oneshot::Sender<Result<Vec<String>>>,
    },
    /// The owner's escape hatch for a stuck lease.
    AttachRelease {
        reply: oneshot::Sender<std::result::Result<AttachStatus, AttachReleaseError>>,
    },
    Respond {
        request_id: demi_protocol::ids::RequestId,
        native_id: String,
        response: InteractionResponse,
        reply: oneshot::Sender<Result<()>>,
    },
    Stop {
        mode: StopMode,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Retire an idle director before replacing its session.
    RetireDirector {
        reply: oneshot::Sender<Result<()>>,
    },
    Resume {
        reply: oneshot::Sender<Result<()>>,
    },
    Transcript {
        before: Option<TranscriptPosition>,
        limit: usize,
        reply: oneshot::Sender<Option<Live>>,
    },
    Remove {
        workspace: RemoveWorkspace,
        reply: oneshot::Sender<Result<RemoveResult>>,
    },
    Commands {
        reply: oneshot::Sender<Result<Vec<AgentCommand>>>,
    },
    Compact {
        instructions: Option<String>,
        reply: oneshot::Sender<Result<CompactResult>>,
    },
    Configure {
        model: Option<String>,
        thinking: Option<String>,
        reply: oneshot::Sender<Result<ConfigureResult>>,
    },
    Models {
        reply: oneshot::Sender<Result<ModelsResult>>,
    },
    Control {
        action: AgentControl,
        reply: oneshot::Sender<Result<AgentControlResult>>,
    },
}

impl Cmd {
    /// Consume only commands answered by the active lease gate. Bypasses
    /// retain their sender and payload for ordinary command handling.
    fn refuse_during_attach(
        self,
        lease: Option<&Lease>,
        attach_closed: bool,
        builtin_commands: impl FnOnce() -> Vec<AgentCommand>,
    ) -> Option<Self> {
        let Some(lease) = lease.filter(|lease| lease.active()) else {
            return Some(self);
        };
        let during_wait = !attach_closed && lease.status.state == LeaseState::Releasing;
        let error = ATTACH_LEASE_REFUSAL;
        match self {
            c @ (Self::Admitted(_)
            | Self::AttachBegin { .. }
            | Self::AttachEnd { .. }
            | Self::AttachRelease { .. }
            | Self::Transcript { .. }) => return Some(c),
            c @ (Self::Respond { .. } | Self::Interrupt { .. }) if during_wait => return Some(c),
            Self::Send { reply, .. } => reply_error(reply, error),
            Self::Commands { reply } => {
                let _ = reply.send(Ok(builtin_commands()));
            }
            Self::Remove { reply, .. } => reply_error(reply, error),
            Self::Interrupt { reply } | Self::Dequeue { reply } => reply_error(reply, error),
            Self::RetireDirector { reply } => reply_error(reply, DIRECTOR_ATTACH_REFUSAL),
            Self::Deliver { reply, .. }
            | Self::Respond { reply, .. }
            | Self::Stop { reply, .. }
            | Self::Resume { reply } => reply_error(reply, error),
            Self::Compact { reply, .. } => reply_error(reply, error),
            Self::Configure { reply, .. } => reply_error(reply, error),
            Self::Models { reply } => reply_error(reply, error),
            Self::Control { reply, .. } => reply_error(reply, error),
        }
        None
    }
}

/// How the actor begins.
pub enum Boot {
    /// A reserved launch; queued actors receive the same intent by command.
    Launch(LaunchIntent),
    /// After a daemon restart. `live`: the last launch's shim still runs.
    Restore { live: bool },
}

#[derive(Clone)]
pub struct Handle {
    pub tx: mpsc::UnboundedSender<Cmd>,
    pub ring: Arc<Mutex<Ring>>,
    notification_busy: Arc<AtomicBool>,
    notification_restored: Arc<AtomicBool>,
    delivery_hold: Arc<AtomicBool>,
}

impl Handle {
    /// The live harness is mid-run or about to start one, so result and
    /// request pushes wait and reach it later as one new turn (DESIGN §5 Push).
    pub(crate) fn holds_deliveries(&self) -> bool {
        self.delivery_hold.load(Ordering::Relaxed)
    }

    pub(crate) fn notification_busy(&self) -> bool {
        self.notification_busy.load(Ordering::Relaxed)
    }

    pub(crate) fn notification_restored(&self) -> bool {
        self.notification_restored.load(Ordering::Relaxed)
    }
}

pub fn start(d: Arc<Daemon>, id: AgentId, boot: Boot) -> Handle {
    let (tx, rx) = mpsc::unbounded_channel();
    let ring = Arc::new(Mutex::new(Ring::default()));
    let actor = Actor::new(d, id, ring.clone());
    actor
        .notification_restored
        .store(matches!(&boot, Boot::Launch(_)), Ordering::Relaxed);
    let handle = Handle {
        tx,
        ring,
        notification_busy: actor.notification_busy.clone(),
        notification_restored: actor.notification_restored.clone(),
        delivery_hold: actor.delivery_hold.clone(),
    };
    tokio::spawn(actor.run(rx, boot));
    handle
}

/// A queue clear in flight: its caller, and whether other agents' messages
/// go back into the queue (dequeue) or to the caller (interrupt).
struct Clearing {
    reply: Option<oneshot::Sender<Result<Vec<String>>>>,
    requeue: bool,
}

struct AnswerReceipt {
    request_id: demi_protocol::ids::RequestId,
    reply: oneshot::Sender<Result<()>>,
}

struct Stopping {
    mode: StopMode,
    replies: Vec<oneshot::Sender<Result<()>>>,
    deadline: Instant,
    /// stdin closed (park) or SIGTERM sent (kill).
    escalated: bool,
    /// Rate-limit stops keep their normalized terminal reason across exit
    /// and daemon restart; ordinary parks/kills use the mode's default.
    terminal_lifecycle: Option<Lifecycle>,
}

impl Stopping {
    fn terminal_lifecycle(&self) -> Lifecycle {
        self.terminal_lifecycle.clone().unwrap_or_else(|| {
            StopIntent {
                mode: self.mode,
                auto_park: None,
            }
            .terminal_lifecycle()
        })
    }
}

/// In-memory callers waiting for shim or harness receipts. These have
/// different completion boundaries: process exit, connection loss and control
/// failure must not be collapsed into one blanket reset.
#[derive(Default)]
struct Receipts {
    delivery: HashMap<String, oneshot::Sender<Result<()>>>,
    /// A successful shim write is the answer receipt; persist the state only
    /// when that correlated write is accepted.
    answers: HashMap<String, AnswerReceipt>,
    /// One entry per shim request awaiting its reply, in order: the native
    /// id for an answer's write, so a refused write un-answers it.
    pending: VecDeque<Option<String>>,
    /// One entry per interrupt written, awaiting its cleared queue; `None`
    /// for interrupts no client waits on (park, forced attach).
    clearing: VecDeque<Clearing>,
    /// RPC ids awaiting one of the control/prompt replies. Kept out of the
    /// persisted event stream; after a daemon restart no caller is waiting.
    controls: HashMap<String, PendingControl>,
}

impl Receipts {
    /// Any shim reply, delivery, answer or control still awaits its receipt.
    fn outstanding(&self) -> bool {
        !self.pending.is_empty()
            || !self.delivery.is_empty()
            || !self.answers.is_empty()
            || !self.controls.is_empty()
    }

    fn fail_answers(&mut self, reason: &str) {
        for (_, receipt) in self.answers.drain() {
            let _ = receipt.reply.send(Err(reason.into()));
        }
    }

    /// Release the waiters the harness process owned once it has exited.
    /// Shim reply tags and controls stay live until their separate
    /// caller-owned cleanup (a normal exit still writes AckExit after this).
    fn release_on_exit(&mut self) {
        self.delivery.clear();
        self.fail_answers("agent exited before answer receipt");
        for r in self.clearing.drain(..).filter_map(|c| c.reply) {
            let _ = r.send(Ok(Vec::new()));
        }
    }
}

/// The lease and its in-memory handoff bookkeeping. The persisted lease and
/// hydration wait survive process-receipt cleanup during the attach handoff.
#[derive(Default)]
struct AttachState {
    lease: Option<Lease>,
    replies: Vec<oneshot::Sender<Result<AttachResult>>>,
    closed: bool,
    awaiting_hydrate: bool,
}

struct Actor {
    notification_busy: Arc<AtomicBool>,
    /// Published [`Actor::holds_deliveries`] for the delivery pump.
    delivery_hold: Arc<AtomicBool>,
    notification_restored: Arc<AtomicBool>,
    receipts: Receipts,
    attach: AttachState,
    d: Arc<Daemon>,
    id: AgentId,
    /// The current (or last) launch number; 0 before the first.
    launch: u32,
    codec: Option<Box<dyn Driver>>,
    conn: Option<ShimConn>,
    transcript: Transcript,
    cursor: Option<Cursor>,
    last_seq: u64,
    last_at: Option<Timestamp>,
    /// Records up to here were handled by an earlier daemon.
    replay_until: u64,
    ring: Arc<Mutex<Ring>>,
    status: RunStatus,
    stopping: Option<Stopping>,
    want_stats: bool,
    /// When session stats were last requested (throttles turn-end refreshes).
    stats_at: Option<Instant>,
    /// The dialog deadline a `tick` was already requested for.
    tick_for: Option<Timestamp>,
    awaiting_input: bool,
    checking_idle: bool,
    /// Ask the restored harness for its model/thinking once replay catches up.
    probe_state: bool,
    /// Starts only after a fresh harness idle confirmation; never restored
    /// across daemon restarts.
    idle_since: Option<Instant>,
    removed: bool,
    want_diffstat: bool,
    /// Demi's note for the agent after a stale update kept unsaved edits in
    /// a separate commit; prepended to the next plain prompt.
    stale_note: Option<String>,
    /// Refreshed from Pi while a launch is live; used to refuse extension
    /// commands which require Pi's own interactive screen.
    commands: Option<Vec<AgentCommand>>,
    /// The excerpt of the owner's latest message in the current run; the
    /// run's settlement takes it (`<agent-result prompted_by="owner">`).
    owner_prompt: Option<String>,
}

/// Answer a caller who may not be waiting (a park the daemon started
/// itself has no reply); one who went away is ignored.
fn answer<T>(reply: Option<oneshot::Sender<Result<T>>>, result: Result<T>) {
    if let Some(reply) = reply {
        let _ = reply.send(result);
    }
}

impl Actor {
    /// An actor before its first launch or restore.
    fn new(d: Arc<Daemon>, id: AgentId, ring: Arc<Mutex<Ring>>) -> Self {
        Self {
            notification_busy: Arc::new(AtomicBool::new(true)),
            delivery_hold: Arc::new(AtomicBool::new(true)),
            notification_restored: Arc::new(AtomicBool::new(false)),
            receipts: Receipts::default(),
            attach: AttachState::default(),
            d,
            id,
            launch: 0,
            codec: None,
            conn: None,
            transcript: Transcript::default(),
            cursor: None,
            last_seq: 0,
            last_at: None,
            replay_until: 0,
            ring,
            status: RunStatus::Starting,
            stopping: None,
            want_stats: false,
            stats_at: None,
            tick_for: None,
            awaiting_input: false,
            checking_idle: false,
            probe_state: false,
            idle_since: None,
            removed: false,
            want_diffstat: false,
            stale_note: None,
            commands: None,
            owner_prompt: None,
        }
    }
}

fn reply_error<T>(reply: oneshot::Sender<Result<T>>, error: impl Into<String>) {
    // The caller may have gone away; refusal must still consume the sender.
    let _ = reply.send(Err(error.into()));
}

async fn next_msg(conn: &mut Option<ShimConn>) -> ShimMsg {
    match conn {
        Some(c) => c.recv().await,
        None => std::future::pending().await,
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

fn instant_of(t: Timestamp) -> Instant {
    Instant::now() + Duration::from_millis(t.0.saturating_sub(now().0))
}

impl Actor {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Cmd>, boot: Boot) {
        match boot {
            Boot::Launch(intent) => {
                if let Err(e) = self.execute_launch(intent).await {
                    self.fail(e);
                }
            }
            Boot::Restore { live } => {
                if let Err(e) = self.restore(live).await {
                    self.fail(e);
                }
            }
        }
        // A lease still releasing after a restart keeps waiting for idle.
        if let Ok(lease) = self.d.reg.lease(&self.id) {
            self.attach.lease = lease;
        }
        let mut attach_tick = tokio::time::interval(ATTACH_POLL_INTERVAL);
        attach_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let auto_park_recheck = self.d.cfg.idle_park_after().min(AUTO_PARK_RECHECK);
        let auto_park_recheck = auto_park_recheck.max(AUTO_PARK_MIN_RECHECK);
        let mut auto_park_tick = tokio::time::interval(auto_park_recheck);
        auto_park_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            // Until the replay of a live launch has caught up, the codec's
            // state is partial: commands wait, and so do dialog timers.
            let caught_up = self.caught_up();
            if caught_up && !self.notification_restored.swap(true, Ordering::Relaxed) {
                self.d.push.check(&self.d, std::time::Instant::now());
            }
            if caught_up
                && std::mem::take(&mut self.probe_state)
                && self.conn.is_some()
                && let Err(error) = self.write_cmd(HarnessCommand::GetState).await
            {
                eprintln!("demid: {}: state probe: {error}", self.id);
            }
            let deadline = self
                .codec
                .as_ref()
                .and_then(|c| c.next_deadline())
                .filter(|d| caught_up && self.conn.is_some() && self.tick_for != Some(*d));
            let stop_due = self.stopping.as_ref().map(|s| s.deadline);
            // Push must not confuse a prompt awaiting its receipt (or a
            // queued command) with an idle director/tree.
            self.notification_busy.store(
                self.busy_for_notifications(!rx.is_empty()),
                Ordering::Relaxed,
            );
            self.delivery_hold.store(
                self.holds_deliveries(caught_up, !rx.is_empty()),
                Ordering::Relaxed,
            );
            tokio::select! {
                cmd = rx.recv(), if caught_up => match cmd {
                    Some(c) => {
                        self.notification_busy.store(true, Ordering::Relaxed);
                        self.delivery_hold.store(true, Ordering::Relaxed);
                        self.command(c).await;
                    },
                    None => break,
                },
                msg = next_msg(&mut self.conn) => {
                    self.notification_busy.store(true, Ordering::Relaxed);
                    self.delivery_hold.store(true, Ordering::Relaxed);
                    self.shim_msg(msg).await;
                },
                () = sleep_until(deadline.map(instant_of)) => {
                    // Expiry must have a place in the log, so a replay
                    // expires the dialog at the same point: ask for a tick.
                    self.tick_for = deadline;
                    self.req(ShimRequest::Tick, None).await;
                }
                () = sleep_until(stop_due) => self.stop_timeout().await,
                _ = attach_tick.tick(), if caught_up && self.attach.lease.as_ref().is_some_and(Lease::active) => self.attach_poll().await,
                _ = auto_park_tick.tick(), if caught_up => self.auto_park_check(&rx).await,
            }
            if self.removed {
                break;
            }
        }
    }

    fn caught_up(&self) -> bool {
        self.conn.is_none() || self.last_seq >= self.replay_until
    }

    /// Sends a shim request; `tag` marks an answer's write.
    async fn req(&mut self, request: ShimRequest, tag: Option<String>) -> bool {
        let Some(c) = self.conn.as_mut() else {
            return false;
        };
        match c.request(request).await {
            Ok(()) => {
                self.receipts.pending.push_back(tag);
                true
            }
            Err(e) => {
                eprintln!("demid: {}: {e}", self.id);
                false
            }
        }
    }

    /// Persists (or clears) why the agent is being stopped, so a restarted
    /// daemon finishes the job and labels the exit right.
    fn persist_stop(&self, mode: Option<StopMode>) {
        if let Err(e) = self.d.reg.set_stop_intent(&self.id, mode) {
            eprintln!("demid: {}: {e}", self.id);
        }
    }

    fn persist_auto_park(&self, info: &AutoPark) -> Result<()> {
        self.d.reg.set_auto_park_intent(&self.id, info)
    }

    fn rollback_answer(&self, request_id: &demi_protocol::ids::RequestId) {
        if let Err(e) = self.d.reg.finish_request_answer(request_id, false) {
            eprintln!("demid: {}: answer rollback: {e}", self.id);
        }
    }

    /// Run a blocking jj call off the actor's task.
    fn jj<T, F>(&self, f: F) -> impl Future<Output = Result<T>> + use<T, F>
    where
        T: Send + 'static,
        F: FnOnce(&crate::workspace::Jj) -> T + Send + 'static,
    {
        let jj = self.d.cfg.jj.clone();
        let task = tokio::task::spawn_blocking(move || f(&jj));
        async { task.await.map_err(crate::util::ctx("jj")) }
    }

    fn record(&self) -> Result<AgentRecord> {
        self.d
            .reg
            .agent(&self.id)?
            .ok_or_else(|| format!("unknown agent {}", self.id))
    }

    fn set_lifecycle(&self, l: Lifecycle) {
        if let Err(e) = self.d.reg.set_lifecycle(&self.id, &l) {
            eprintln!("demid: {}: {e}", self.id);
        }
        self.d.publish_row(&self.id);
        if !matches!(
            l,
            Lifecycle::Queued | Lifecycle::Starting | Lifecycle::Running | Lifecycle::Attached
        ) {
            self.d.drain_queue();
        }
    }

    /// Update local state before attempting persistence. Error handling and
    /// row publication stay with each caller, in their original order.
    fn set_run_status(&mut self, status: RunStatus) -> Result<()> {
        self.status = status;
        self.d.reg.set_status(&self.id, status)
    }

    fn fail(&mut self, e: String) {
        eprintln!("demid: {}: {e}", self.id);
        // No harness runs, so no turn is starting (as after an exit).
        if let Err(e) = self.set_run_status(RunStatus::Idle) {
            eprintln!("demid: {}: {e}", self.id);
        }
        self.set_lifecycle(Lifecycle::Failed { message: e });
    }

    // ---- commands -------------------------------------------------------

    async fn command(&mut self, c: Cmd) {
        if let Cmd::Admitted(intent) = c {
            if let Err(e) = self.execute_launch(intent).await {
                self.fail(e);
            }
            return;
        }
        // Control work (including future result-delivery commands) breaks
        // continuous idleness. A passive transcript page does not.
        if !matches!(&c, Cmd::Transcript { .. }) {
            self.idle_since = None;
        }
        // While a default attach waits, dialogs stay answerable and an
        // interrupt ends the wait early, like `force`.
        let Some(c) =
            c.refuse_during_attach(self.attach.lease.as_ref(), self.attach.closed, || {
                self.d.cfg.harness.builtin_commands()
            })
        else {
            return;
        };
        match c {
            Cmd::Admitted(_) => unreachable!(),
            Cmd::Deliver { text, reply } => self.deliver(text, reply).await,
            Cmd::AttachBegin { force, reply } => self.attach_begin(force, reply).await,
            Cmd::AttachEnd { lease_id, reply } => {
                // Detach is NOT release; observe the interactive exit now
                // rather than answering from the last watch tick.
                let ours = |a: &AttachState| {
                    a.lease
                        .as_ref()
                        .filter(|l| l.status.lease_id == lease_id)
                        .map(|l| l.status.clone())
                };
                if ours(&self.attach).is_some_and(|s| s.state == LeaseState::Attached) {
                    self.attach_poll().await;
                }
                let _ =
                    reply.send(ours(&self.attach).ok_or("stale or unknown attach lease".into()));
            }
            Cmd::Send {
                text,
                mode,
                origin,
                reply,
            } => self.send(text, mode, origin, reply).await,
            Cmd::Interrupt { reply } => {
                if let Err(e) = self.interrupt(Some(reply)).await {
                    eprintln!("demid: {}: interrupt: {e}", self.id);
                }
            }
            Cmd::Dequeue { reply } => {
                let _ = self
                    .clear_queue(HarnessCommand::Dequeue, true, Some(reply))
                    .await;
            }
            Cmd::AttachRelease { reply } => {
                let _ = reply.send(self.attach_release().await);
            }
            Cmd::Respond {
                request_id,
                native_id,
                response,
                reply,
            } => {
                let claimed = match self.d.reg.claim_request_answer(&request_id) {
                    Ok(claimed) => claimed,
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        return;
                    }
                };
                if !claimed {
                    let _ = reply.send(Err("already answered".into()));
                } else {
                    let r = self
                        .write_tagged(
                            HarnessCommand::Respond {
                                native_id: native_id.clone(),
                                response,
                            },
                            Some(native_id.clone()),
                        )
                        .await;
                    match r {
                        Ok(()) => {
                            self.receipts
                                .answers
                                .insert(native_id, AnswerReceipt { request_id, reply });
                        }
                        Err(e) => {
                            self.rollback_answer(&request_id);
                            let _ = reply.send(Err(e));
                        }
                    }
                }
            }
            Cmd::Stop { mode, reply } => self.stop(mode, None, Some(reply)).await,
            Cmd::RetireDirector { reply } => self.retire_director(reply).await,
            Cmd::Resume { reply } => {
                let _ = reply.send(self.resume().await);
            }
            Cmd::Transcript {
                before,
                limit,
                reply,
            } => {
                let _ = reply.send(self.conn.as_ref().map(|_| Live {
                    launch: self.launch,
                    cursor: self.cursor,
                    page: crate::history::select(
                        self.transcript.entries(),
                        self.launch,
                        before,
                        limit + 1,
                    ),
                }));
            }
            Cmd::Commands { reply } => {
                if self.conn.is_none() {
                    // A stopped agent's last discovered list (the one a send
                    // would validate against), else the harness built-ins.
                    let commands = self
                        .commands
                        .clone()
                        .unwrap_or_else(|| self.d.cfg.harness.builtin_commands());
                    let _ = reply.send(Ok(commands));
                } else if let Err(e) = self
                    .write_control(HarnessCommand::GetCommands, PendingControl::Commands(reply))
                    .await
                {
                    eprintln!("demid: {}: command discovery: {e}", self.id);
                }
            }
            Cmd::Compact {
                instructions,
                reply,
            } => {
                if let Err(e) = self.compact(instructions, reply).await {
                    eprintln!("demid: {}: compact: {e}", self.id);
                }
            }
            Cmd::Configure {
                model,
                thinking,
                reply,
            } => self.configure(model, thinking, reply).await,
            Cmd::Models { reply } => self.models(reply).await,
            Cmd::Control { action, reply } => self.control(action, reply).await,
            Cmd::Remove { workspace, reply } => {
                let result = if self.conn.is_some() {
                    Err("the agent has a live shim; stop it before removal".into())
                } else {
                    self.d.remove(&self.id, workspace).await
                };
                self.removed = result.is_ok();
                if self.removed {
                    let id = IdParams {
                        id: self.id.clone(),
                    };
                    let _ = self.d.bus.send(Notification::RowRemoved(id));
                }
                let _ = reply.send(result);
            }
        }
    }
}
