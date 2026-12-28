//! One task per agent owns its launch's pipes, journal, and codec. The journal
//! sequences input, output, and time marks before the live reducer sees them.
//! Finished journals are query-only; a daemon never resumes old pipes.

mod attachments;
#[cfg(test)]
mod connected_actor;
mod control;
mod fresh;
mod idle_park;
mod launch;
mod lease;
mod log;
#[cfg(test)]
mod opening_tests;
mod policy;
mod protection;
#[cfg(test)]
mod refusal_tests;
mod ring;
mod send;
#[cfg(test)]
mod send_tests;
mod stale;
mod stdio;
mod stop;
pub(crate) mod topics;

pub(crate) use attachments::AttachmentSendError;
use control::PendingControl;
pub(crate) use fresh::{FreshError, conversation_session};
#[cfg(test)]
pub(crate) use opening_tests::files::queued as queued_file_opening;
pub use policy::AdmissionRejection;
pub use ring::Ring;
pub use send::SendProbe;
use stdio::{PipeEvent, Stdio, WriteTag};

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::admission::{LaunchIntent, Prompt};
use crate::attach::Lease;
use crate::history::Live;
use demi_adapters::command::HarnessCommand;
use demi_adapters::driver::Driver;
use demi_protocol::agent::{AutoPark, Lifecycle, RunStatus};
use demi_protocol::attach::{AttachResult, AttachStatus, LeaseState};
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlResult, CompactResult, ConfigureResult, ModelsResult,
};
use demi_protocol::conversation::{FreshParams, FreshResult};
use demi_protocol::daemon::{
    Disposition, IdParams, InterruptResult, Notification, ResumeResult, SendMode, StopMode,
    UnparkResult, WriterReview,
};
use demi_protocol::history::{RemoveResult, RemoveWorkspace, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, DeliveryId, Timestamp};
use demi_protocol::interaction::InteractionResponse;
use demi_protocol::meta::{CoordinationNotice, Origin, ProjectResultProvenance};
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

pub enum DeliverySource {
    ProjectResult(ProjectResultProvenance),
    Coordination(CoordinationNotice),
}

pub enum Cmd {
    Panel {
        target: crate::panel::Target,
        query: Box<crate::panel::Query>,
    },
    Admitted {
        intent: LaunchIntent,
        boundary: Option<crate::authority::Permit>,
    },
    AdmittedOpening {
        seq: i64,
        boundary: Option<crate::authority::Permit>,
    },
    /// RPC admission reports a proven rejection separately from the command's
    /// existing receipt, which can fail or be lost even after a mutation.
    Rpc {
        command: Box<Cmd>,
        require_eligible: bool,
        rejected: oneshot::Sender<AdmissionRejection>,
    },
    /// Push: completes only at a correlated harness receipt.
    Deliver {
        text: String,
        result_ids: Vec<DeliveryId>,
        requests: Vec<demi_protocol::interaction::RoutedRequest>,
        source: Option<DeliverySource>,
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
        conversation_generation: Option<u32>,
        /// The socket admitted Human Send with an exact authority fence.
        /// Recheck that target's decision state in mailbox order.
        fenced_human: bool,
        text: String,
        mode: SendMode,
        origin: Origin,
        reply: oneshot::Sender<Result<Disposition>>,
    },
    ReplyHandoff {
        params: demi_protocol::project::HandoffReplyParams,
        reply: oneshot::Sender<Result<Disposition>>,
    },
    BeginAttachments {
        params: demi_protocol::attachment::AttachmentBeginParams,
        reply: oneshot::Sender<Result<demi_protocol::attachment::AttachmentBatch>>,
    },
    SendAttachments {
        params: demi_protocol::attachment::AttachmentSendParams,
        reply: attachments::Reply,
    },
    /// Explicit artifact review. Only running or parked recipients may receive it.
    ArtifactFeedback {
        text: String,
        revision: Option<demi_protocol::artifact::ArtifactPublication>,
        reply: oneshot::Sender<Result<Disposition>>,
    },
    /// Scoped owner text sent to this exact director, not to its lead.
    SendTopic {
        params: demi_protocol::topics::TopicSendParams,
        reply: topics::SendReply,
    },
    SendDirectorTopic {
        params: demi_protocol::topics::DirectorTopicSendParams,
        reply: topics::SendReply,
    },
    /// Replies with the texts cleared from the harness's queue.
    Interrupt {
        conversation_generation: Option<u32>,
        reply: oneshot::Sender<Result<InterruptResult>>,
    },
    /// Replies with the texts cleared from the harness's queue; the turn runs on.
    Dequeue {
        reply: oneshot::Sender<Result<InterruptResult>>,
    },
    /// Confirms only a dormant lightweight lead's durable, unsent batch.
    RecoverHeld {
        params: demi_protocol::project::ProjectRecoverHeldParams,
        reply: oneshot::Sender<std::result::Result<InterruptResult, crate::registry::TxError>>,
    },
    /// The owner's escape hatch for a stuck lease.
    AttachRelease {
        reply: oneshot::Sender<std::result::Result<AttachStatus, AttachReleaseError>>,
    },
    Respond {
        request_id: demi_protocol::ids::RequestId,
        native_id: String,
        response: InteractionResponse,
        outcome: Option<demi_protocol::authority::ConfirmedOutcome>,
        reply: oneshot::Sender<Result<()>>,
    },
    Stop {
        mode: StopMode,
        conversation_generation: Option<u32>,
        reply: oneshot::Sender<Result<()>>,
    },
    /// Promptless wake, only after the Tree guard has admitted it.
    Unpark {
        reply: oneshot::Sender<Result<UnparkResult>>,
    },
    /// Retire an idle director before replacing its session.
    RetireDirector { reply: oneshot::Sender<Result<()>> },
    Fresh {
        params: FreshParams,
        reply: oneshot::Sender<std::result::Result<FreshResult, FreshError>>,
    },
    Resume {
        /// Socket identity, independent of whether this action requests repair.
        owner: bool,
        repair: bool,
        confirm: Option<WriterReview>,
        reply: oneshot::Sender<std::result::Result<ResumeResult, crate::recovery::ResumeError>>,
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
        conversation_generation: Option<u32>,
        reply: oneshot::Sender<Result<CompactResult>>,
    },
    Configure {
        model: Option<String>,
        thinking: Option<String>,
        conversation_generation: Option<u32>,
        reply: oneshot::Sender<Result<ConfigureResult>>,
    },
    Models {
        reply: oneshot::Sender<Result<ModelsResult>>,
    },
    Control {
        action: AgentControl,
        conversation_generation: Option<u32>,
        reply: oneshot::Sender<Result<AgentControlResult>>,
    },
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
    // Separate from commands: even concurrent checks must not keep the
    // mailbox nonempty and defer the owner-input drain they are waiting for.
    pub(crate) probes: mpsc::Sender<ReadinessProbe>,
    pub ring: Arc<Mutex<Ring>>,
    notification_busy: Arc<AtomicBool>,
    notification_restored: Arc<AtomicBool>,
    delivery_hold: Arc<AtomicBool>,
    rpc_live: Arc<AtomicBool>,
    protection: Arc<protection::Boundary>,
    done: watch::Receiver<bool>,
}

pub(crate) struct ReadinessProbe {
    pub launch: u32,
    pub reply: oneshot::Sender<SendProbe>,
}

impl Handle {
    /// The live harness is mid-run or about to start one, so result and
    /// request pushes wait and reach it later as one new turn.
    pub(crate) fn holds_deliveries(&self) -> bool {
        self.delivery_hold.load(Ordering::Relaxed)
    }

    pub(crate) fn protected_work_may_continue(&self) -> bool {
        self.protection.may_continue()
    }

    pub(crate) fn recheck_protected_work(&self) {
        self.protection.recheck.notify_one();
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

    #[cfg(test)]
    pub(crate) fn stub_live_writer() -> (Self, mpsc::UnboundedReceiver<Cmd>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                tx,
                probes: mpsc::channel(1).0,
                ring: Arc::default(),
                notification_busy: Arc::default(),
                notification_restored: Arc::default(),
                delivery_hold: Arc::default(),
                rpc_live: Arc::new(AtomicBool::new(true)),
                protection: Arc::default(),
                done: watch::channel(false).1,
            },
            rx,
        )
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
    let (probes, probe_rx) = mpsc::channel(1);
    let handle = Handle {
        tx,
        probes,
        ring,
        notification_busy: actor.notification_busy.clone(),
        notification_restored: actor.notification_restored.clone(),
        delivery_hold: actor.delivery_hold.clone(),
        rpc_live: actor.rpc_live.clone(),
        protection: actor.protection.boundary.clone(),
        done,
    };
    tokio::spawn(async move {
        actor.run(rx, probe_rx, boot).await;
        done_tx.send_replace(true);
    });
    handle
}

/// A queue clear in flight: its caller, and whether other agents' messages
/// go back into the queue (dequeue) or to the caller (interrupt).
struct Clearing {
    reply: Option<oneshot::Sender<Result<InterruptResult>>>,
    requeue: bool,
    guarded_interrupt: bool,
}

struct AnswerReceipt {
    request_id: demi_protocol::ids::RequestId,
    outcome: Option<demi_protocol::authority::ConfirmedOutcome>,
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

struct DeliveryReceipt {
    result_ids: Vec<DeliveryId>,
    reply: oneshot::Sender<Result<()>>,
}

#[cfg(test)]
impl From<oneshot::Sender<Result<()>>> for DeliveryReceipt {
    fn from(reply: oneshot::Sender<Result<()>>) -> Self {
        Self {
            result_ids: Vec::new(),
            reply,
        }
    }
}

/// In-memory callers waiting for stdin-write or harness receipts.
#[derive(Default)]
struct Receipts {
    /// Exact, live-only input correlation. Not a queue or a work receipt.
    reviews: HashMap<String, demi_protocol::artifact::ArtifactPublication>,
    delivery: HashMap<String, DeliveryReceipt>,
    /// A completed stdin write is the answer receipt; persist the state only
    /// when that correlated write finishes.
    answers: HashMap<String, AnswerReceipt>,
    /// One entry per admitted clear, keyed by its harness receipt ID. Park
    /// and forced attach issue clears even when no client waits on them.
    clearing: HashMap<String, Clearing>,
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
        self.reviews.clear();
        self.delivery.clear();
        self.fail_answers("agent exited before answer receipt");
        for (_, c) in self.clearing.drain() {
            let error = if c.requeue {
                "agent exited before the dequeue's native queue receipt"
            } else {
                "agent exited before the interrupt's native queue receipt"
            };
            answer(c.reply, Err(error.into()));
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
    /// Exact opening launch's accepted Human input, up to each prompt's
    /// first possible write. Ordinals stay stable through slash preflights.
    opening_input: Vec<Option<Prompt>>,
    transcript: Transcript,
    cursor: Option<Cursor>,
    last_seq: u64,
    last_at: Option<Timestamp>,
    /// An I/O or persistence failure requires terminating this writer.
    transport_error: Option<String>,
    ring: Arc<Mutex<Ring>>,
    status: RunStatus,
    stopping: Option<Stopping>,
    /// While awaiting EOF shutdown for Fresh, reduce remaining old output
    /// but do not write follow-up RPCs. Some(true) means late work was observed.
    fresh_drain: Option<bool>,
    want_stats: bool,
    /// When session stats were last requested (throttles turn-end refreshes).
    stats_at: Option<Instant>,
    /// The dialog deadline a `tick` was already requested for.
    tick_for: Option<Timestamp>,
    awaiting_input: bool,
    /// Prompt ids whose execution might not yet be reflected in run_status.
    pending_prompts: HashSet<String>,
    launch_coordination: Option<crate::authority::Permit>,
    protection: protection::Work,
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
        !self.pipe_pending && self.turn_input_clear()
    }

    fn turn_input_clear(&self) -> bool {
        !self.driver_busy
            && !self.compacting
            && !self.awaiting_input
            && !self.native_dialog
            && !self.receipts.controls.values().any(|p| {
                matches!(
                    p,
                    PendingControl::Prompt { .. }
                        | PendingControl::AttachmentPrompt(..)
                        | PendingControl::Topic(_)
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
            opening_input: Vec::new(),
            transcript: Transcript::default(),
            cursor: None,
            last_seq: 0,
            last_at: None,
            transport_error: None,
            ring,
            status: RunStatus::Starting,
            stopping: None,
            fresh_drain: None,
            want_stats: false,
            stats_at: None,
            tick_for: None,
            awaiting_input: false,
            pending_prompts: HashSet::new(),
            launch_coordination: None,
            protection: protection::Work::default(),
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
    async fn run(
        mut self,
        mut rx: mpsc::UnboundedReceiver<Cmd>,
        mut probes: mpsc::Receiver<ReadinessProbe>,
        boot: Boot,
    ) {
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
        let protection = self.protection.boundary.clone();
        let mut recheck = false;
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
            self.release_launch_coordination();
            let runtime = self.runtime();
            self.notification_busy.store(
                runtime.busy_for_notifications(!rx.is_empty()),
                Ordering::Relaxed,
            );
            self.delivery_hold
                .store(runtime.holds_deliveries(!rx.is_empty()), Ordering::Relaxed);
            // Protection has its own authority fence. Its registry checks and
            // observation-only idle probes don't extend the delivery hold.
            if rx.is_empty() {
                self.finish_protection(recheck).await;
                recheck = false;
            }
            tokio::select! {
                _ = shutdown.changed() => {},
                _ = protection.recheck.notified() => recheck = true,
                Some(probe) = probes.recv(), if rx.is_empty() => {
                    if !probe.reply.is_closed() {
                        let _ = probe.reply.send(self.send_probe(probe.launch));
                    }
                },
                cmd = rx.recv() => match cmd {
                    Some(c) => {
                        self.begin_protected_activity();
                        self.notification_busy.store(true, Ordering::Relaxed);
                        self.delivery_hold.store(true, Ordering::Relaxed);
                        if !self.d.closing() { self.command(c).await; }
                    },
                    None => break,
                },
                event = next_pipe(&mut self.conn) => {
                    self.begin_protected_activity();
                    self.notification_busy.store(true, Ordering::Relaxed);
                    self.delivery_hold.store(true, Ordering::Relaxed);
                    self.pipe_event(event).await;
                    self.release_staged_barrier_if_done();
                },
                () = sleep_until(deadline.map(instant_of)) => {
                    self.begin_protected_activity();
                    self.tick_for = deadline;
                    self.record_frame(Dir::Tick, Vec::new()).await;
                }
                () = sleep_until(stop_due), if !self.d.closing() => self.stop_timeout().await,
                _ = attach_tick.tick(), if !self.d.closing() && self.attach.lease.as_ref().is_some_and(Lease::active) => self.attach_poll().await,
                _ = auto_park_tick.tick(), if !self.d.closing()
                    && (self.conn.is_some() || self.protection.waiting_for_writer_proof) => {
                    if self.conn.is_some() {
                        self.begin_protected_activity();
                        self.auto_park_check(&rx).await;
                    }
                },
            }
            if self.removed {
                break;
            }
        }
    }

    async fn shutdown(&mut self) {
        if self.conn.is_none() {
            let _gate = self.d.admission.lock().unwrap();
            if let Err(e) = self.d.reg.hold_opening(
                &self.id,
                &Lifecycle::Starting,
                &Lifecycle::Failed {
                    message: "demid stopped before the agent started".into(),
                },
            ) {
                eprintln!(
                    "demid: {}: could not hold unclaimed project opening: {e}",
                    self.id
                );
            }
        }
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

    fn end_review(&mut self) {
        self.d.artifacts.observe_review(
            &self.id,
            &mut self.receipts.reviews,
            demi_adapters::driver::ReviewWitness::Boundary,
        );
    }

    fn stop_writer(&mut self) {
        self.end_review();
        self.receipts.reviews.clear();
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

    async fn run_command(
        &mut self,
        c: Cmd,
        guarded: bool,
        fenced: bool,
        mut rejected: Option<oneshot::Sender<AdmissionRejection>>,
    ) {
        // These live input gates can still prove refusal before submission.
        if !matches!(
            c,
            Cmd::Send { .. }
                | Cmd::ArtifactFeedback {
                    revision: Some(_),
                    ..
                }
        ) {
            drop(rejected.take());
        }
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
            Cmd::Admitted { .. } | Cmd::AdmittedOpening { .. } | Cmd::Rpc { .. } => unreachable!(),
            Cmd::Fresh { params, reply } => {
                let _ = reply.send(self.fresh(&params).await);
            }
            Cmd::Deliver {
                mut text,
                result_ids,
                requests,
                source,
                reply,
            } => {
                if !requests.is_empty() {
                    let requests = match crate::delivery::live_requests(&self.d, &requests) {
                        Ok(requests) => requests,
                        Err(error) => {
                            let _ = reply.send(Err(error));
                            return;
                        }
                    };
                    if !requests.is_empty() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(&demi_protocol::envelope::format_requests(&requests));
                    }
                    if text.is_empty() {
                        let _ = reply.send(Err("all requests in this offer have closed".into()));
                        return;
                    }
                }
                self.deliver(text, source, DeliveryReceipt { result_ids, reply })
                    .await;
            }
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
                ..
            } => {
                self.send(
                    Prompt {
                        text,
                        mode,
                        origin,
                        files: None,
                    },
                    reply,
                    rejected,
                )
                .await
            }
            Cmd::ReplyHandoff { .. } => unreachable!("admitted as a fenced Human Send"),
            Cmd::BeginAttachments { params, reply } => {
                let result = crate::attachments::Hub::job(self.d.clone(), |d| {
                    crate::attachments::Hub::begin(d, params)
                })
                .await;
                let _ = reply.send(result);
            }
            Cmd::SendAttachments { params, reply } => self.send_attachments(params, reply).await,
            Cmd::ArtifactFeedback {
                text,
                revision: Some(target),
                reply,
            } => {
                self.request_revision(text, target, reply, rejected).await;
            }
            Cmd::ArtifactFeedback {
                text,
                revision: None,
                reply,
            } => {
                // This checked viewer submission uses the existing inbound
                // queue, recovery and transfer rules, not owner attribution.
                let prompt = Prompt {
                    files: None,
                    text,
                    mode: SendMode::FollowUp,
                    origin: Origin::Human,
                };
                self.send(prompt, reply, None).await;
            }
            Cmd::SendTopic { params, reply } => self.send_topic(params, reply).await,
            Cmd::SendDirectorTopic { params, reply } => {
                self.send_director_topic(params, reply).await
            }
            Cmd::Interrupt { reply, .. } => {
                if let Err(e) = self.interrupt(Some(reply), guarded).await {
                    eprintln!("demid: {}: interrupt: {e}", self.id);
                }
            }
            Cmd::Dequeue { reply } => self.dequeue(reply).await,
            Cmd::RecoverHeld { params, reply } => {
                let result = if self.conn.is_some() || self.stopping.is_some() {
                    Err(
                        "held recovery is only available before a writer starts or after it stops"
                            .into(),
                    )
                } else {
                    self.d.recover_held(&self.id, params)
                };
                let _ = reply.send(result);
            }
            Cmd::AttachRelease { reply } => {
                let _ = reply.send(self.attach_release().await);
            }
            Cmd::Respond {
                request_id,
                native_id,
                response,
                outcome,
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
                    self.receipts.answers.insert(
                        native_id.clone(),
                        AnswerReceipt {
                            request_id,
                            outcome,
                            reply,
                        },
                    );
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
            Cmd::Stop { mode, reply, .. } => self.stop(mode, None, Some(reply), guarded).await,
            Cmd::Unpark { reply } => {
                let _ = reply.send(self.unpark().await);
            }
            Cmd::RetireDirector { reply } => self.retire_director(reply).await,
            Cmd::Resume {
                owner,
                repair,
                confirm,
                reply,
            } => {
                let _ = reply.send(self.resume(owner, repair, confirm.as_ref()).await);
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
                ..
            } => {
                if let Err(e) = self.compact(instructions, reply).await {
                    eprintln!("demid: {}: compact: {e}", self.id);
                }
            }
            Cmd::Configure {
                model,
                thinking,
                reply,
                ..
            } => self.configure(model, thinking, reply).await,
            Cmd::Models { reply } => self.models(reply).await,
            Cmd::Control { action, reply, .. } => self.control(action, reply).await,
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
