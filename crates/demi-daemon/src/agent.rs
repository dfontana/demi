//! One task per agent owns its launch's pipes, journal, and codec. The journal
//! sequences input, output, and time marks before the live reducer sees them.
//! Finished journals are query-only; a daemon never resumes old pipes.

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
mod stdio;
mod stop;

use control::PendingControl;
pub use ring::Ring;
use stdio::{PipeEvent, Stdio, WriteTag};

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::admission::{LaunchIntent, Prompt};
use crate::attach::Lease;
use crate::history::Live;
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::{Driver, Idle};
use demi_protocol::agent::{AutoPark, Lifecycle, Role, RunStatus};
use demi_protocol::attach::{AttachResult, AttachStatus, LeaseState};
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlResult, CompactResult, ConfigureResult, ModelsResult,
};
use demi_protocol::daemon::{
    Disposition, IdParams, InterruptResult, Notification, SendMode, StopMode, UnparkResult,
};
use demi_protocol::history::{RemoveResult, RemoveWorkspace, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, Timestamp};
use demi_protocol::interaction::InteractionResponse;
use demi_protocol::meta::{Origin, ProjectResultProvenance};
use demi_protocol::transcript::Transcript;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::daemon::Daemon;
use crate::journal::Dir;
use crate::registry::{AgentRecord, StopIntent};
use crate::util::{Result, now};

/// How long a park waits for the turn to settle before closing stdin anyway.
const PARK_GRACE: Duration = Duration::from_secs(10);
const KILL_GRACE: Duration = Duration::from_secs(5);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(7);
const SHUTDOWN_STDIN_GRACE: Duration = Duration::from_secs(1);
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
const DELIVERY_ACK_REFUSAL: &str = "harness cannot acknowledge deliveries";
const ATTACH_LEASE_REFUSAL: &str = "attach lease owns the session";
const DIRECTOR_ATTACH_REFUSAL: &str =
    "director has an active attach lease; return it to Demi before replacing its session";

#[derive(Debug, thiserror::Error)]
pub(crate) enum AttachBeginError {
    #[error("{0}")]
    NotAdmitted(String),
    #[error("{0}")]
    Unconfirmed(String),
}

type AttachBeginReply = oneshot::Sender<std::result::Result<AttachResult, AttachBeginError>>;

#[derive(Debug, thiserror::Error)]
pub(crate) enum AttachReleaseError {
    #[error("no active attach lease")]
    NoActiveLease,
    #[error("too late to cancel: the turn settled and the handoff is under way")]
    TooLate,
    /// A harness holds the session lock; `agent_id` is its exact full ID.
    #[error(
        "a harness still holds the agent's session lock; if Pi is attached, quit it from `demi repair attach --id {agent_id}`, otherwise the handoff is still finishing: retry in a moment"
    )]
    SessionLocked { agent_id: String },
    #[error("zmx session {session} is live; attach and quit Pi first")]
    ZmxSessionLive { session: String },
    #[error("lease lost")]
    LeaseLost,
    #[error("{0}")]
    ProofUnavailable(String),
}

pub enum Cmd {
    Panel {
        target: crate::panel::Target,
        query: Box<crate::panel::Query>,
    },
    Admitted(LaunchIntent),
    /// Only owner Tree mutations may be wrapped. A skip is sent before any
    /// effect; admitted work uses the mutation's receipt.
    IfEligible {
        command: Box<Cmd>,
        skip: oneshot::Sender<&'static str>,
    },
    /// Result push: completes only at a correlated harness receipt.
    Deliver {
        text: String,
        provenance: Option<ProjectResultProvenance>,
        reply: oneshot::Sender<Result<()>>,
    },
    AttachBegin {
        force: bool,
        reply: AttachBeginReply,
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
        reply: oneshot::Sender<Result<InterruptResult>>,
    },
    /// Replies with the texts cleared from the harness's queue; the turn runs on.
    Dequeue {
        reply: oneshot::Sender<Result<InterruptResult>>,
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
    /// Promptless wake, only after the Tree guard has admitted it.
    Unpark {
        reply: oneshot::Sender<Result<UnparkResult>>,
    },
    /// Retire an idle director before replacing its session.
    RetireDirector {
        reply: oneshot::Sender<Result<()>>,
    },
    Resume {
        repair: bool,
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
            Self::Panel { query, .. } => {
                query.reply.send(crate::panel::refused(
                    demi_protocol::panel::PanelRefusal::Unavailable,
                ));
            }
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
            | Self::Resume { reply, .. } => reply_error(reply, error),
            Self::Unpark { reply } => reply_error(reply, error),
            Self::Compact { reply, .. } => reply_error(reply, error),
            Self::Configure { reply, .. } => reply_error(reply, error),
            Self::Models { reply } => reply_error(reply, error),
            Self::Control { reply, .. } => reply_error(reply, error),
            Self::IfEligible { .. } => unreachable!("unwrapped before lease gate"),
        }
        None
    }
}

/// How the actor begins.
pub enum Boot {
    /// A reserved launch; queued actors receive the same intent by command.
    Launch(LaunchIntent),
    /// Process-free. Load registry metadata, not a codec or launch pipes.
    Dormant,
}

#[derive(Clone)]
pub struct Handle {
    pub tx: mpsc::UnboundedSender<Cmd>,
    pub ring: Arc<Mutex<Ring>>,
    notification_busy: Arc<AtomicBool>,
    notification_restored: Arc<AtomicBool>,
    delivery_hold: Arc<AtomicBool>,
    rpc_live: Arc<AtomicBool>,
    done: watch::Receiver<bool>,
}

impl Handle {
    /// The live harness is mid-run or about to start one, so result and
    /// request pushes wait and reach it later as one new turn (DESIGN §5 Push).
    pub(crate) fn holds_deliveries(&self) -> bool {
        self.delivery_hold.load(Ordering::Relaxed)
    }

    pub(crate) fn rpc_live(&self) -> bool {
        self.rpc_live.load(Ordering::Relaxed)
    }

    pub(crate) fn shutdown_done(&self) -> watch::Receiver<bool> {
        self.done.clone()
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
    let (done_tx, done) = watch::channel(false);
    let handle = Handle {
        tx,
        ring,
        notification_busy: actor.notification_busy.clone(),
        notification_restored: actor.notification_restored.clone(),
        delivery_hold: actor.delivery_hold.clone(),
        rpc_live: actor.rpc_live.clone(),
        done,
    };
    tokio::spawn(async move {
        actor.run(rx, boot).await;
        done_tx.send_replace(true);
    });
    handle
}

/// A queue clear in flight: its caller, and whether other agents' messages
/// go back into the queue (dequeue) or to the caller (interrupt).
struct Clearing {
    reply: Option<oneshot::Sender<Result<InterruptResult>>>,
    requeue: bool,
    require_receipt: bool,
}

struct AnswerReceipt {
    request_id: demi_protocol::ids::RequestId,
    reply: oneshot::Sender<Result<()>>,
}

struct Stopping {
    mode: StopMode,
    replies: Vec<oneshot::Sender<Result<()>>>,
    /// Tree Park acknowledges the persisted Parked transition, not just reap.
    tree_park_reply: Option<oneshot::Sender<Result<()>>>,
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

/// In-memory callers waiting for stdin-write or harness receipts.
#[derive(Default)]
struct Receipts {
    delivery: HashMap<String, oneshot::Sender<Result<()>>>,
    /// A completed stdin write is the answer receipt; persist the state only
    /// when that correlated write finishes.
    answers: HashMap<String, AnswerReceipt>,
    /// One entry per interrupt written, awaiting its cleared queue; `None`
    /// for interrupts no client waits on (park, forced attach).
    clearing: VecDeque<Clearing>,
    /// RPC ids awaiting one of the control/prompt replies. Kept out of the
    /// persisted event stream; after a daemon restart no caller is waiting.
    controls: HashMap<String, PendingControl>,
}

impl Receipts {
    fn outstanding(&self) -> bool {
        !self.delivery.is_empty()
            || !self.answers.is_empty()
            || !self.controls.is_empty()
            || !self.clearing.is_empty()
    }

    fn fail_answers(&mut self, reason: &str) {
        for (_, receipt) in self.answers.drain() {
            let _ = receipt.reply.send(Err(reason.into()));
        }
    }

    /// Release the waiters the harness process owned once it has exited.
    fn release_on_exit(&mut self) {
        self.delivery.clear();
        self.fail_answers("agent exited before answer receipt");
        for c in self.clearing.drain(..) {
            let result = if c.require_receipt {
                Err("agent exited before the interrupt's native queue receipt".into())
            } else {
                Ok(InterruptResult::default())
            };
            answer(c.reply, result);
        }
    }
}

/// The lease and its in-memory handoff bookkeeping. The persisted lease and
/// hydration wait survive process-receipt cleanup during the attach handoff.
#[derive(Default)]
struct AttachState {
    lease: Option<Lease>,
    replies: Vec<AttachBeginReply>,
    closed: bool,
    awaiting_hydrate: bool,
}

struct Actor {
    notification_busy: Arc<AtomicBool>,
    /// Published [`RuntimeFacts::holds_deliveries`] for the delivery pump.
    delivery_hold: Arc<AtomicBool>,
    rpc_live: Arc<AtomicBool>,
    notification_restored: Arc<AtomicBool>,
    receipts: Receipts,
    attach: AttachState,
    d: Arc<Daemon>,
    id: AgentId,
    /// The current (or last) launch number; 0 before the first.
    launch: u32,
    codec: Option<Box<dyn Driver>>,
    conn: Option<Stdio>,
    /// Active suffix of durable held_prompts, owned by this live writer only.
    /// The earlier prefix (including after a restart) requires Send or Resume.
    compaction_queued: usize,
    transcript: Transcript,
    cursor: Option<Cursor>,
    last_seq: u64,
    last_at: Option<Timestamp>,
    /// An I/O or persistence failure requires terminating this writer.
    transport_error: Option<String>,
    ring: Arc<Mutex<Ring>>,
    status: RunStatus,
    stopping: Option<Stopping>,
    want_stats: bool,
    /// When session stats were last requested (throttles turn-end refreshes).
    stats_at: Option<Instant>,
    /// The dialog deadline a `tick` was already requested for.
    tick_for: Option<Timestamp>,
    awaiting_input: bool,
    /// Prompt ids whose execution might not yet be reflected in run_status.
    pending_prompts: HashSet<String>,
    checking_idle: bool,
    /// Starts only after a fresh harness idle confirmation; never restored
    /// across daemon restarts.
    idle_since: Option<Instant>,
    removed: bool,
    want_diffstat: bool,
    /// Refreshed from Pi while a launch is live; used to refuse extension
    /// commands which require Pi's own interactive screen.
    commands: Option<Vec<AgentCommand>>,
    /// The excerpt of the owner's latest message in the current run; the
    /// run's settlement takes it (`<agent-result prompted_by="owner">`).
    owner_prompt: Option<String>,
}

/// Observations for one readiness decision, read from the live actor rather
/// than retained between events. No registry checks or writer proof here.
struct RuntimeFacts<'a> {
    status: RunStatus,
    connected: bool,
    driver_present: bool,
    driver_busy: bool,
    native_dialog: bool,
    pipe_pending: bool,
    awaiting_input: bool,
    compacting: bool,
    compaction_queued: bool,
    receipts: &'a Receipts,
    stopping: bool,
    active_lease: bool,
    awaiting_hydrate: bool,
}

impl RuntimeFacts<'_> {
    fn writer_in_transition(&self) -> bool {
        self.stopping || self.active_lease || self.awaiting_hydrate
    }

    fn input_lane_clear(&self) -> bool {
        // The pipe includes staged input that has not yet produced a prompt
        // receipt or invalidated an idle sample in the driver.
        !self.compacting && !self.pipe_pending && !self.awaiting_input
    }

    fn input_or_driver_busy(&self) -> bool {
        !self.input_lane_clear() || self.driver_busy
    }

    /// Neither manual compaction nor retiring a director waits on
    /// unrelated control writes, unlike parking or opening a new turn.
    fn turn_in_flight(&self) -> bool {
        self.compacting || self.awaiting_input || self.driver_busy
    }

    fn manual_compaction_blocked(&self) -> bool {
        self.turn_in_flight()
            || self.compaction_queued
            || self
                .receipts
                .controls
                .values()
                .any(|p| matches!(p, PendingControl::SendPreflight { .. }))
            || self.status.is_mid_turn()
            || self.status == RunStatus::Error
    }

    fn retirement_blocked(&self) -> bool {
        self.turn_in_flight()
            || self.compaction_queued
            || self.status.is_starting_or_mid_turn()
            || self.native_dialog
    }

    fn park_needs_interrupt(&self) -> bool {
        // Even a settled Error or RateLimited status needs an interrupt.
        self.compacting
            || self.native_dialog
            || !matches!(self.status, RunStatus::Idle | RunStatus::Starting)
    }

    fn new_turn_barriers_clear(&self) -> bool {
        !self.input_or_driver_busy()
            && !self.native_dialog
            && !self.receipts.controls.values().any(|p| {
                matches!(
                    p,
                    PendingControl::Prompt { .. }
                        | PendingControl::SendPreflight { .. }
                        | PendingControl::CompactionPrompt(_)
                )
            })
    }

    fn ready_for_new_turn(&self) -> bool {
        self.status.is_settled() && self.new_turn_barriers_clear()
    }

    fn ready_for_post_record_actions(&self) -> bool {
        // Unlike new-turn readiness this requires a driver, but does not
        // wait for its busy flag or for prompt receipts once the pipe drains.
        self.status.is_settled() && !self.pipe_pending && self.driver_present && !self.native_dialog
    }

    fn attach_idle_candidate(&self) -> bool {
        self.connected
            && matches!(self.status, RunStatus::Idle | RunStatus::Starting)
            && self.input_lane_clear()
    }

    fn park_idle_candidate(&self) -> bool {
        self.connected
            && self.driver_present
            && self.status == RunStatus::Idle
            && !self.stopping
            && !self.active_lease
            && !self.compaction_queued
            && !self.input_or_driver_busy()
            && !self.native_dialog
            && !self.receipts.outstanding()
    }

    fn tree_interruptible(&self) -> bool {
        // A native dialog is actionable even outside a model turn. A status
        // left behind by a closed dialog is not evidence of an active turn.
        self.native_dialog
            || (self.status.eligible_for_tree_interrupt()
                && (self.status != RunStatus::WaitingInput || self.driver_busy))
    }

    fn compaction_blocks_live_send(&self) -> bool {
        self.compacting
            || self.compaction_queued
            || self
                .receipts
                .controls
                .values()
                .any(|p| matches!(p, PendingControl::CompactionPrompt(_)))
    }

    fn compaction_drain_barriers_clear(&self) -> bool {
        !self.writer_in_transition()
            && self.receipts.clearing.is_empty()
            && matches!(self.status, RunStatus::Idle | RunStatus::Error)
            && self.new_turn_barriers_clear()
    }

    fn busy_for_notifications(&self, commands_waiting: bool) -> bool {
        commands_waiting
            || self.compaction_queued
            || self.input_or_driver_busy()
            || self.stopping
            || self.receipts.outstanding()
            || self.awaiting_hydrate
    }

    fn holds_deliveries(&self, commands_waiting: bool) -> bool {
        // Batch push while a live writer is active. A parked agent can wake
        // on a push; stale WaitingInput and a settled Error do not hold it.
        self.connected
            && (commands_waiting
                || self.compaction_queued
                || self.stopping
                || self.status.is_working()
                || self.status == RunStatus::Starting
                || !self.new_turn_barriers_clear()
                || !self.receipts.delivery.is_empty())
    }
}

/// Answer a caller who may not be waiting (a park the daemon started
/// itself has no reply); one who went away is ignored.
fn answer<T>(reply: Option<oneshot::Sender<Result<T>>>, result: Result<T>) {
    if let Some(reply) = reply {
        let _ = reply.send(result);
    }
}

impl Actor {
    fn runtime(&self) -> RuntimeFacts<'_> {
        let codec = self.codec.as_deref();
        RuntimeFacts {
            status: self.status,
            connected: self.conn.is_some(),
            driver_present: codec.is_some(),
            driver_busy: codec.is_some_and(Driver::is_busy),
            native_dialog: codec.is_some_and(Driver::has_open_requests),
            pipe_pending: self.conn.as_ref().is_some_and(Stdio::input_pending),
            awaiting_input: self.awaiting_input,
            compacting: self.status == RunStatus::Compacting
                || codec.is_some_and(Driver::is_compacting)
                || self
                    .receipts
                    .controls
                    .values()
                    .any(|p| matches!(p, PendingControl::Compact(_))),
            compaction_queued: self.compaction_queued != 0,
            receipts: &self.receipts,
            stopping: self.stopping.is_some(),
            active_lease: self.attach.lease.as_ref().is_some_and(Lease::active),
            awaiting_hydrate: self.attach.awaiting_hydrate,
        }
    }

    /// An actor before its first launch or restore.
    fn new(d: Arc<Daemon>, id: AgentId, ring: Arc<Mutex<Ring>>) -> Self {
        Self {
            notification_busy: Arc::new(AtomicBool::new(true)),
            delivery_hold: Arc::new(AtomicBool::new(true)),
            rpc_live: Arc::new(AtomicBool::new(false)),
            notification_restored: Arc::new(AtomicBool::new(false)),
            receipts: Receipts::default(),
            attach: AttachState::default(),
            d,
            id,
            launch: 0,
            codec: None,
            conn: None,
            compaction_queued: 0,
            transcript: Transcript::default(),
            cursor: None,
            last_seq: 0,
            last_at: None,
            transport_error: None,
            ring,
            status: RunStatus::Starting,
            stopping: None,
            want_stats: false,
            stats_at: None,
            tick_for: None,
            awaiting_input: false,
            pending_prompts: HashSet::new(),
            checking_idle: false,
            idle_since: None,
            removed: false,
            want_diffstat: false,
            commands: None,
            owner_prompt: None,
        }
    }
}

fn reply_error<T>(reply: oneshot::Sender<Result<T>>, error: impl Into<String>) {
    // The caller may have gone away; refusal must still consume the sender.
    let _ = reply.send(Err(error.into()));
}

async fn next_pipe(conn: &mut Option<Stdio>) -> PipeEvent {
    match conn {
        Some(c) => c.next().await,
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
        let mut shutdown = self.d.shutdown_signal();
        let booted = match boot {
            Boot::Launch(intent) => {
                self.execute_launch(intent, launch::LaunchPrompts::All)
                    .await
            }
            Boot::Dormant => self.load_dormant(),
        };
        if let Err(error) = booted {
            self.fail(error);
        }
        // A lease still releasing after a restart keeps waiting for idle.
        if let Ok(lease) = self.d.reg.lease(&self.id) {
            self.attach.lease = lease;
        }
        let mut attach_tick = tokio::time::interval(ATTACH_POLL_INTERVAL);
        attach_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let auto_park_recheck = self
            .d
            .cfg
            .idle_park_after()
            .min(self.d.cfg.recheck(AUTO_PARK_RECHECK));
        let auto_park_recheck = auto_park_recheck.max(AUTO_PARK_MIN_RECHECK);
        let mut auto_park_tick = tokio::time::interval(auto_park_recheck);
        auto_park_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if self.d.closing() {
                self.shutdown().await;
                break;
            }
            self.pump_staged_input();
            // Already-received Stop/Dequeue/Attach must beat a dispatch.
            if rx.is_empty() {
                self.pump_compaction_queue().await;
            }
            if !self.notification_restored.swap(true, Ordering::Relaxed) {
                self.d.push.check(&self.d, std::time::Instant::now());
            }
            let deadline = self
                .codec
                .as_ref()
                .and_then(|c| c.next_deadline())
                .filter(|d| self.rpc_live.load(Ordering::Relaxed) && self.tick_for != Some(*d));
            let stop_due = self.stopping.as_ref().map(|s| s.deadline);
            // Push must not confuse a prompt awaiting its receipt (or a
            // queued command) with an idle director/tree.
            let runtime = self.runtime();
            self.notification_busy.store(
                runtime.busy_for_notifications(!rx.is_empty()),
                Ordering::Relaxed,
            );
            self.delivery_hold
                .store(runtime.holds_deliveries(!rx.is_empty()), Ordering::Relaxed);
            tokio::select! {
                _ = shutdown.changed() => {},
                cmd = rx.recv() => match cmd {
                    Some(c) => {
                        self.notification_busy.store(true, Ordering::Relaxed);
                        self.delivery_hold.store(true, Ordering::Relaxed);
                        if !self.d.closing() { self.command(c).await; }
                    },
                    None => break,
                },
                event = next_pipe(&mut self.conn) => {
                    self.notification_busy.store(true, Ordering::Relaxed);
                    self.delivery_hold.store(true, Ordering::Relaxed);
                    self.pipe_event(event).await;
                    self.release_staged_barrier_if_done();
                },
                () = sleep_until(deadline.map(instant_of)) => {
                    self.tick_for = deadline;
                    self.record_frame(Dir::Tick, Vec::new()).await;
                }
                () = sleep_until(stop_due), if !self.d.closing() => self.stop_timeout().await,
                _ = attach_tick.tick(), if !self.d.closing() && self.attach.lease.as_ref().is_some_and(Lease::active) => self.attach_poll().await,
                _ = auto_park_tick.tick(), if !self.d.closing() && self.conn.is_some() => self.auto_park_check(&rx).await,
            }
            if self.removed {
                break;
            }
        }
    }

    async fn shutdown(&mut self) {
        self.rpc_live.store(false, Ordering::Relaxed);
        self.abort_input("daemon is shutting down");
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        let mut release_at = Some(Instant::now() + SHUTDOWN_STDIN_GRACE);
        while self.conn.is_some() {
            tokio::select! {
                () = sleep_until(Some(deadline)) => break,
                () = sleep_until(release_at) => {
                    self.stop_writer();
                    release_at = None;
                }
                event = next_pipe(&mut self.conn) => self.pipe_event(event).await,
            }
        }
        self.stop_writer();
        self.save_stderr_tail();
        self.conn = None;
    }

    fn stop_writer(&mut self) {
        self.d.panels.revoke(&self.id, self.launch);
        self.rpc_live.store(false, Ordering::Relaxed);
        if let Some(conn) = self.conn.as_mut() {
            conn.stop();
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
        if self.d.closing() {
            return;
        }
        if self.conn.is_some() {
            self.fail_transport(e);
            return;
        }
        eprintln!("demid: {}: {e}", self.id);
        // No harness runs, so no turn is starting (as after an exit).
        if let Err(e) = self.set_run_status(RunStatus::Idle) {
            eprintln!("demid: {}: {e}", self.id);
        }
        self.set_lifecycle(Lifecycle::Failed { message: e });
    }

    // ---- commands -------------------------------------------------------

    fn tree_ineligibility(&self, command: &Cmd) -> Option<&'static str> {
        if !matches!(
            command,
            Cmd::Resume { repair: false, .. }
                | Cmd::Interrupt { .. }
                | Cmd::Compact { .. }
                | Cmd::Stop {
                    mode: StopMode::Park,
                    ..
                }
                | Cmd::Unpark { .. }
        ) {
            return Some("not a guarded Tree operation");
        }
        let runtime = self.runtime();
        if self.d.closing() || runtime.writer_in_transition() {
            return Some("agent is stopping or changing writers");
        }
        let Ok(record) = self.record() else {
            return Some("agent is no longer registered");
        };
        if matches!(command, Cmd::Resume { .. }) {
            return (self.conn.is_some() || !record.lifecycle.eligible_for_bulk_resume())
                .then_some("agent is no longer interrupted or rate-limited with no live writer");
        }
        if matches!(command, Cmd::Unpark { .. }) {
            return self.tree_unpark_ineligibility(&record);
        }
        if record.lifecycle != Lifecycle::Running
            || self.conn.is_none()
            || !self.rpc_live.load(Ordering::Relaxed)
        {
            return Some("agent has no live headless writer");
        }
        if runtime.compacting {
            return Some("agent is compacting");
        }
        match command {
            Cmd::Interrupt { .. } => (!runtime.tree_interruptible())
                .then_some("agent has no active turn or native input"),
            Cmd::Compact { .. } => (runtime.status != RunStatus::Idle
                || runtime.compaction_queued
                || !runtime.new_turn_barriers_clear())
            .then_some("agent is not live and idle with input barriers clear"),
            Cmd::Stop {
                mode: StopMode::Park,
                ..
            } => {
                if record.role != Role::Worker {
                    Some("directors never park")
                } else if crate::panel::fenced(&self.d, &self.id).unwrap_or(true) {
                    Some("panel job in progress or outcome unknown")
                } else if !self.pending_prompts.is_empty() {
                    Some("agent has pending input")
                } else {
                    match self.auto_park_idle() {
                        Some(Idle::Confirmed) => None,
                        Some(_) => Some("harness has not confirmed idle; wait for it to settle"),
                        None => {
                            Some("agent is not settled idle with input and delivery barriers clear")
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
    }

    async fn command(&mut self, c: Cmd) {
        let (c, guarded) = match c {
            Cmd::IfEligible { command, skip } => {
                if let Some(reason) = self.tree_ineligibility(&command) {
                    let _ = skip.send(reason);
                    return;
                }
                (*command, true)
            }
            c => (c, false),
        };
        if let Cmd::Admitted(intent) = c {
            if let Err(e) = self
                .execute_launch(intent, launch::LaunchPrompts::All)
                .await
            {
                self.fail(e);
            }
            return;
        }
        // Control work (including future result-delivery commands) breaks
        // continuous idleness. A passive transcript page does not.
        if !matches!(&c, Cmd::Transcript { .. } | Cmd::Panel { .. }) {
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
        // Serialize possible effects and competing writer lifecycle/control.
        // Kill remains available, but only a positive writer proof releases an
        // unknown effect. Reading a snapshot is not an interrupt or a send.
        let fenced = crate::panel::fenced(&self.d, &self.id).unwrap_or(true);
        let c = if fenced {
            match c {
                Cmd::Send { reply, .. } => {
                    return reply_error(reply, "panel job in progress or outcome unknown");
                }
                Cmd::Interrupt { reply } | Cmd::Dequeue { reply } => {
                    return reply_error(reply, "panel job in progress or outcome unknown");
                }
                c @ Cmd::Resume { repair: true, .. }
                    if self.conn.is_none()
                        && crate::panel::repairable(&self.d, &self.id, self.launch) =>
                {
                    c
                }
                Cmd::Unpark { reply } => {
                    return reply_error(reply, "panel job in progress or outcome unknown");
                }
                Cmd::Deliver { reply, .. }
                | Cmd::RetireDirector { reply }
                | Cmd::Resume { reply, .. }
                | Cmd::Respond { reply, .. } => {
                    return reply_error(reply, "panel job in progress or outcome unknown");
                }
                Cmd::Configure { reply, .. } => {
                    return reply_error(reply, "panel job in progress or outcome unknown");
                }
                Cmd::Compact { reply, .. } => {
                    return reply_error(reply, "panel job in progress or outcome unknown");
                }
                Cmd::Control { reply, .. } => {
                    return reply_error(reply, "panel job in progress or outcome unknown");
                }
                Cmd::AttachBegin { reply, .. } => {
                    let _ = reply.send(Err(AttachBeginError::NotAdmitted(
                        "panel job in progress or outcome unknown; settle or stop its writer"
                            .into(),
                    )));
                    return;
                }
                c => c,
            }
        } else {
            c
        };
        match c {
            Cmd::Panel { target, query } => {
                let live = self.conn.is_some()
                    && self.stopping.is_none()
                    && !self.d.closing()
                    && self.rpc_live.load(Ordering::Relaxed);
                // Panel gestures are not chat turns. Pending chat input and
                // streaming do not occupy the panel lane.
                let panel_available = !fenced && !self.attach.awaiting_hydrate;
                crate::panel::dispatch(&self.d, target, *query, self.launch, live, panel_available);
            }
            Cmd::Admitted(_) | Cmd::IfEligible { .. } => unreachable!(),
            Cmd::Deliver {
                text,
                provenance,
                reply,
            } => self.deliver(text, provenance, reply).await,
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
            } => self.send(Prompt { text, mode, origin }, reply).await,
            Cmd::Interrupt { reply } => {
                if let Err(e) = self.interrupt(Some(reply), guarded).await {
                    eprintln!("demid: {}: interrupt: {e}", self.id);
                }
            }
            Cmd::Dequeue { reply } => self.dequeue(reply).await,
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
                    self.receipts
                        .answers
                        .insert(native_id.clone(), AnswerReceipt { request_id, reply });
                    let result = self
                        .write_tagged(
                            HarnessCommand::Respond {
                                native_id: native_id.clone(),
                                response,
                            },
                            Some(WriteTag::Answer(native_id.clone())),
                        )
                        .await;
                    if let Err(error) = result {
                        self.write_receipt(WriteTag::Answer(native_id), Err(error));
                    }
                }
            }
            Cmd::Stop { mode, reply } => self.stop(mode, None, Some(reply), guarded).await,
            Cmd::Unpark { reply } => {
                let result = if guarded {
                    self.unpark().await
                } else {
                    Err("unpark requires Tree eligibility".into())
                };
                let _ = reply.send(result);
            }
            Cmd::RetireDirector { reply } => self.retire_director(reply).await,
            Cmd::Resume { repair, reply } => {
                let _ = reply.send(self.resume(repair).await);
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
                    Err("the agent has a live harness; stop it before removal".into())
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
