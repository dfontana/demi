//! One task per agent (DESIGN §4). It owns the current launch's codec and
//! shim connection, decodes every log record (both directions) into events,
//! folds them into the transcript and registry, and publishes them.
//!
//! All state comes from the shim log. After a daemon restart the actor
//! replays only the current live launch from seq 1; registry writes
//! are idempotent and side actions (stats requests, closing stdin) only
//! happen for records past the persisted `last_seq`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::admission::{LaunchIntent, Prompt};
use crate::attach::{self, Lease};
use crate::history::Live;
use demi_adapters::command::AgentCommand;
use demi_adapters::driver::{ControlResponse, Driver, Idle, Output, PromptDisposition};
use demi_protocol::agent::{AutoPark, Lifecycle, Role, RunStatus, StopReason, WorkspaceReq};
use demi_protocol::attach::{AttachResult, AttachStatus, ExitReceipt, LeaseState};
use demi_protocol::control::{
    AgentCommand as CommandInfo, AgentControl, AgentControlResult, CommandAction, CommandSource,
    CompactResult, ConfigureResult, ModelInfo, ModelsResult,
};
use demi_protocol::daemon::{Disposition, IdParams, Notification, SendMode, StopMode};
use demi_protocol::event::{AgentEvent, EventEnvelope};
use demi_protocol::history::{RemoveResult, RemoveWorkspace, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, Timestamp, WorkspaceId};
use demi_protocol::interaction::InteractionResponse;
use demi_protocol::meta::Origin;
use demi_protocol::transcript::Transcript;
use demi_shim::ShimRequest;
use nix::sys::signal::Signal;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::daemon::{Daemon, RESUME_MESSAGE};
use crate::registry::{AgentRecord, Reported, WorkspaceRecord, WorkspaceState};
use crate::shim::{self, Dir, Record, ShimConn, ShimMsg};
use crate::util::{Result, canonicalize_or_keep, ctx, now};
use crate::workspace;

/// Published events kept in memory per agent for `events.subscribe{since}`.
const RING: usize = 10_000;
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

fn delivery_response_id(
    response_ids: &[String],
    send_id: impl FnOnce() -> Option<String>,
) -> Option<String> {
    if let [response_id] = response_ids {
        Some(response_id.clone())
    } else {
        send_id()
    }
}

#[derive(Debug)]
pub(crate) enum AttachReleaseError {
    NoActiveLease,
    TooLate,
    SessionLocked(String),
    ZmxSessionLive(String),
    Other(String),
}

impl AttachReleaseError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::NoActiveLease => "no active attach lease".into(),
            Self::TooLate => {
                "too late to cancel: the turn settled and the handoff is under way".into()
            }
            Self::SessionLocked(message) | Self::ZmxSessionLive(message) | Self::Other(message) => {
                message
            }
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
        reply: oneshot::Sender<Result<Vec<CommandInfo>>>,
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

#[cfg(test)]
#[path = "agent_push_tests.rs"]
mod push_tests;

impl Cmd {
    /// Consume only commands answered by the active lease gate. Bypasses
    /// retain their sender and payload for ordinary command handling.
    fn refuse_during_attach(
        self,
        lease: Option<&Lease>,
        attach_closed: bool,
        builtin_commands: impl FnOnce() -> Vec<CommandInfo>,
    ) -> Option<Self> {
        let Some(lease) = lease.filter(|lease| lease.active()) else {
            return Some(self);
        };
        let during_wait = !attach_closed && lease.status.state == LeaseState::Releasing;
        let error = "attach lease owns the session";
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
            Self::RetireDirector { reply } => reply_error(
                reply,
                "director has an active attach lease; return it to Demi before replacing its session",
            ),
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

/// The agent's latest published events: every one after `from` is here.
#[derive(Default)]
pub struct Ring {
    from: Option<Cursor>,
    events: VecDeque<EventEnvelope>,
}

impl Ring {
    fn starting_after(from: Option<Cursor>) -> Ring {
        Ring {
            from,
            events: VecDeque::new(),
        }
    }

    fn push(&mut self, e: EventEnvelope) {
        if self.events.len() == RING
            && let Some(old) = self.events.pop_front()
        {
            self.from = Some(old.cursor);
        }
        self.events.push_back(e);
    }

    /// Events after `c`, or `None` when the ring doesn't reach back that
    /// far (the subscriber then replays from the logs).
    pub fn after(&self, c: Cursor) -> Option<Vec<EventEnvelope>> {
        self.from.filter(|from| c >= *from)?;
        Some(
            self.events
                .iter()
                .filter(|e| e.cursor > c)
                .cloned()
                .collect(),
        )
    }
}

#[cfg(test)]
mod delivery_response_id_tests {
    use super::*;

    #[test]
    fn singleton_encoded_id_is_preferred_over_legacy_driver_id() {
        let encoded = ["prompt-response".to_owned()];
        let selected = delivery_response_id(&encoded, || Some("legacy-response".into()));
        assert_eq!(selected.as_deref(), Some("prompt-response"));
    }

    #[test]
    fn absent_or_ambiguous_encoded_ids_fall_back_to_legacy_driver() {
        let cases = [vec![], vec!["first".to_owned(), "second".to_owned()]];
        for encoded in &cases {
            let selected = delivery_response_id(encoded, || Some("legacy-response".into()));
            assert_eq!(selected.as_deref(), Some("legacy-response"));
        }
    }

    #[test]
    fn absent_or_ambiguous_ids_keep_the_legacy_refusal_when_unacknowledgeable() {
        let cases = [vec![], vec!["first".to_owned(), "second".to_owned()]];
        for encoded in &cases {
            let result = delivery_response_id(encoded, || None).ok_or(DELIVERY_ACK_REFUSAL);
            assert_eq!(result, Err("harness cannot acknowledge deliveries"));
        }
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
#[path = "agent_auto_park_tests.rs"]
mod auto_park_tests;

#[cfg(test)]
#[path = "agent_emission_tests.rs"]
mod emission_tests;

#[cfg(test)]
mod ring_tests {
    use super::*;

    fn cursor(seq: u64) -> Cursor {
        Cursor {
            launch: 1,
            seq,
            idx: 0,
        }
    }

    #[test]
    fn an_evicted_cursor_requires_log_replay_but_the_boundary_is_covered() {
        let mut ring = Ring::starting_after(Some(cursor(0)));
        for seq in 1..=RING as u64 + 2 {
            ring.push(EventEnvelope {
                agent_id: "a".into(),
                cursor: cursor(seq),
                at: Timestamp(seq),
                event: AgentEvent::Raw(serde_json::Value::Null),
            });
        }
        assert!(ring.after(cursor(1)).is_none(), "never silently truncate");
        let events = ring.after(cursor(2)).unwrap();
        assert_eq!(events.len(), RING);
        assert_eq!(events[0].cursor, cursor(3));
        assert!(ring.after(cursor(RING as u64 + 2)).unwrap().is_empty());
        assert!(Ring::default().after(cursor(0)).is_none());
    }
}

#[derive(Clone)]
pub struct Handle {
    pub tx: mpsc::UnboundedSender<Cmd>,
    pub ring: Arc<Mutex<Ring>>,
    notification_busy: Arc<AtomicBool>,
    notification_restored: Arc<AtomicBool>,
}

impl Handle {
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
    let notification_busy = Arc::new(AtomicBool::new(true));
    let notification_restored = Arc::new(AtomicBool::new(matches!(&boot, Boot::Launch(_))));
    let actor = Actor {
        notification_busy: notification_busy.clone(),
        notification_restored: notification_restored.clone(),
        notification_prompts: HashSet::new(),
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
        ring: ring.clone(),
        status: RunStatus::Starting,
        stopping: None,
        answer_receipts: HashMap::new(),
        want_stats: false,
        stats_at: None,
        pending: VecDeque::new(),
        tick_for: None,
        lease: None,
        attach_replies: Vec::new(),
        attach_closed: false,
        awaiting_input: false,
        awaiting_hydrate: false,
        checking_idle: false,
        probe_state: false,
        idle_since: None,
        removed: false,
        want_diffstat: false,
        stale_note: None,
        clearing: VecDeque::new(),
        delivery_receipts: HashMap::new(),
        pending_controls: HashMap::new(),
        commands: None,
    };
    tokio::spawn(actor.run(rx, boot));
    Handle {
        tx,
        ring,
        notification_busy,
        notification_restored,
    }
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
        self.terminal_lifecycle.clone().unwrap_or(match self.mode {
            StopMode::Park => Lifecycle::Parked { auto: None },
            StopMode::Kill => Lifecycle::Stopped(StopReason::User),
        })
    }
}

/// Live records may trigger side actions; replay only rebuilds state.
/// Synthetic launch closes are published without live-record side actions.
#[derive(Clone, Copy)]
enum EmitMode {
    Live,
    Replay,
    SyntheticClose,
}

struct Actor {
    notification_busy: Arc<AtomicBool>,
    notification_restored: Arc<AtomicBool>,
    // A started receipt may precede agent_start while the public row is Idle
    // (Q46). Keep only notification intent until a run event/settlement, or a
    // handled/refused receipt; never change admission or public run status.
    notification_prompts: HashSet<String>,
    delivery_receipts: HashMap<String, oneshot::Sender<Result<()>>>,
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
    /// A successful shim write is the answer receipt; persist the state only
    /// when that correlated write is accepted.
    answer_receipts: HashMap<String, AnswerReceipt>,
    want_stats: bool,
    /// When session stats were last requested (throttles turn-end refreshes).
    stats_at: Option<Instant>,
    /// One entry per shim request awaiting its reply, in order: the native
    /// id for an answer's write, so a refused write un-answers it.
    pending: VecDeque<Option<String>>,
    /// The dialog deadline a `tick` was already requested for.
    tick_for: Option<Timestamp>,
    lease: Option<Lease>,
    attach_replies: Vec<oneshot::Sender<Result<AttachResult>>>,
    attach_closed: bool,
    awaiting_input: bool,
    awaiting_hydrate: bool,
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
    /// One entry per interrupt written, awaiting its cleared queue; `None`
    /// for interrupts no client waits on (park, forced attach).
    clearing: VecDeque<Clearing>,
    /// RPC ids awaiting one of the control/prompt replies. Kept out of the
    /// persisted event stream; after a daemon restart no caller is waiting.
    pending_controls: HashMap<String, PendingControl>,
    /// Refreshed from Pi while a launch is live; used to refuse extension
    /// commands which require Pi's own interactive screen.
    commands: Option<Vec<CommandInfo>>,
}

#[allow(clippy::large_enum_variant)]
enum PendingControl {
    Prompt {
        reply: Option<oneshot::Sender<Result<Disposition>>>,
        disposition: Disposition,
    },
    Commands(oneshot::Sender<Result<Vec<CommandInfo>>>),
    SendPreflight {
        text: String,
        mode: SendMode,
        origin: Origin,
        disposition: Disposition,
        reply: oneshot::Sender<Result<Disposition>>,
    },
    Compact(oneshot::Sender<Result<CompactResult>>),
    Models {
        reply: oneshot::Sender<Result<ModelsResult>>,
        models: Option<Vec<ModelInfo>>,
        thinking_levels: Option<Vec<String>>,
    },
    Configure {
        reply: oneshot::Sender<Result<ConfigureResult>>,
        thinking: Option<String>,
    },
    Control {
        reply: oneshot::Sender<Result<AgentControlResult>>,
        action: AgentControl,
    },
}

fn reply_error<T>(reply: oneshot::Sender<Result<T>>, error: impl Into<String>) {
    // The caller may have gone away; refusal must still consume the sender.
    let _ = reply.send(Err(error.into()));
}

fn fail_control(pending: PendingControl, error: String) {
    match pending {
        PendingControl::Prompt { reply, .. } => {
            if let Some(reply) = reply {
                reply_error(reply, error);
            }
        }
        PendingControl::Commands(reply) => reply_error(reply, error),
        PendingControl::SendPreflight { reply, .. } => reply_error(reply, error),
        PendingControl::Compact(reply) => reply_error(reply, error),
        PendingControl::Models { reply, .. } => reply_error(reply, error),
        PendingControl::Configure { reply, .. } => reply_error(reply, error),
        PendingControl::Control { reply, .. } => reply_error(reply, error),
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::*;
    use demi_protocol::acp::{CreateElicitationResponse, ElicitationAction};
    use demi_protocol::ids::RequestId;
    use tokio::sync::oneshot::error::TryRecvError;

    const LEASE_ERROR: &str = "attach lease owns the session";
    const DIRECTOR_ERROR: &str =
        "director has an active attach lease; return it to Demi before replacing its session";

    fn lease(state: LeaseState) -> Lease {
        Lease {
            status: AttachStatus {
                lease_id: "lease".into(),
                state,
                zmx_session: "test-zmx".into(),
                started_at: Timestamp(0),
                notice: None,
            },
            exit: "unused".into(),
            force: false,
            since: None,
        }
    }

    fn leases() -> Vec<Option<Lease>> {
        vec![
            None,
            Some(lease(LeaseState::Releasing)),
            Some(lease(LeaseState::Attached)),
            Some(lease(LeaseState::Resuming)),
            Some(lease(LeaseState::Completed)),
            Some(lease(LeaseState::Failed)),
        ]
    }

    fn no_commands() -> Vec<CommandInfo> {
        panic!("builtin commands must only be requested for Commands under an active lease")
    }

    fn assert_error<T>(rx: &mut oneshot::Receiver<Result<T>>, expected: &str) {
        match rx.try_recv() {
            Ok(Err(error)) => assert_eq!(error, expected),
            _ => panic!("expected a refusal reply, not success or a dropped sender"),
        }
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    }

    fn assert_preserved<T>(command: Option<Cmd>, rx: &mut oneshot::Receiver<T>) {
        let command = command.expect("command must bypass refusal");
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        drop(command);
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
    }

    fn check_pending<T>(build: impl Fn(oneshot::Sender<Result<T>>) -> PendingControl) {
        let (tx, mut rx) = oneshot::channel();
        fail_control(build(tx), "owned control failure".to_owned());
        assert_error(&mut rx, "owned control failure");
        let (tx, rx) = oneshot::channel();
        drop(rx);
        fail_control(build(tx), "caller gone".into());
    }

    macro_rules! pending_test {
        ($name:ident, $reply:ident, $pending:expr) => {
            #[test]
            fn $name() {
                check_pending(|$reply| $pending);
            }
        };
    }

    pending_test!(
        pending_prompt,
        reply,
        PendingControl::Prompt {
            reply: Some(reply),
            disposition: Disposition::Sent,
        }
    );
    pending_test!(pending_commands, reply, PendingControl::Commands(reply));
    pending_test!(
        pending_send_preflight,
        reply,
        PendingControl::SendPreflight {
            text: "prompt".into(),
            mode: SendMode::FollowUp,
            origin: Origin::Demi,
            disposition: Disposition::Queued,
            reply,
        }
    );
    pending_test!(pending_compact, reply, PendingControl::Compact(reply));
    pending_test!(
        pending_models,
        reply,
        PendingControl::Models {
            reply,
            models: Some(Vec::new()),
            thinking_levels: Some(vec!["high".into()]),
        }
    );
    pending_test!(
        pending_configure,
        reply,
        PendingControl::Configure {
            reply,
            thinking: Some("high".into()),
        }
    );
    pending_test!(
        pending_control,
        reply,
        PendingControl::Control {
            reply,
            action: AgentControl::GetSessionName,
        }
    );

    #[test]
    fn pending_prompt_without_reply_is_valid() {
        fail_control(
            PendingControl::Prompt {
                reply: None,
                disposition: Disposition::Sent,
            },
            "no caller".into(),
        );
    }

    fn check_cmd<T>(
        build: impl Fn(oneshot::Sender<Result<T>>) -> Cmd,
        allowed_during_wait: bool,
        expected: &str,
    ) {
        for lease in leases() {
            for closed in [false, true] {
                let active = lease.as_ref().is_some_and(Lease::active);
                let waiting = !closed
                    && lease
                        .as_ref()
                        .is_some_and(|l| l.status.state == LeaseState::Releasing);
                let (tx, mut rx) = oneshot::channel();
                let result = build(tx).refuse_during_attach(lease.as_ref(), closed, no_commands);
                if active && !(waiting && allowed_during_wait) {
                    assert!(result.is_none());
                    assert_error(&mut rx, expected);
                    let (tx, rx) = oneshot::channel();
                    drop(rx);
                    assert!(
                        build(tx)
                            .refuse_during_attach(lease.as_ref(), closed, no_commands)
                            .is_none()
                    );
                } else {
                    assert_preserved(result, &mut rx);
                }
            }
        }
    }

    macro_rules! cmd_test {
        ($name:ident, $reply:ident, $command:expr) => {
            #[test]
            fn $name() {
                check_cmd(|$reply| $command, false, LEASE_ERROR);
            }
        };
    }

    cmd_test!(
        cmd_deliver,
        reply,
        Cmd::Deliver {
            text: "result".into(),
            reply
        }
    );
    cmd_test!(
        cmd_send,
        reply,
        Cmd::Send {
            text: "message".into(),
            mode: SendMode::Steer,
            origin: Origin::Demi,
            reply,
        }
    );
    cmd_test!(cmd_dequeue, reply, Cmd::Dequeue { reply });
    cmd_test!(
        cmd_stop_park,
        reply,
        Cmd::Stop {
            mode: StopMode::Park,
            reply
        }
    );
    cmd_test!(
        cmd_stop_kill,
        reply,
        Cmd::Stop {
            mode: StopMode::Kill,
            reply
        }
    );
    cmd_test!(cmd_resume, reply, Cmd::Resume { reply });
    cmd_test!(
        cmd_remove,
        reply,
        Cmd::Remove {
            workspace: RemoveWorkspace::Forget,
            reply
        }
    );
    cmd_test!(
        cmd_compact,
        reply,
        Cmd::Compact {
            instructions: Some("summary".into()),
            reply
        }
    );
    cmd_test!(
        cmd_configure,
        reply,
        Cmd::Configure {
            model: Some("provider/model".into()),
            thinking: Some("high".into()),
            reply,
        }
    );
    cmd_test!(cmd_models, reply, Cmd::Models { reply });
    cmd_test!(
        cmd_control,
        reply,
        Cmd::Control {
            action: AgentControl::SessionStats,
            reply
        }
    );

    #[test]
    fn cmd_retire_director_has_distinct_refusal() {
        check_cmd(|reply| Cmd::RetireDirector { reply }, false, DIRECTOR_ERROR);
    }

    #[test]
    fn cmd_interrupt_can_end_release_wait_only_before_close() {
        check_cmd(|reply| Cmd::Interrupt { reply }, true, LEASE_ERROR);
    }

    fn respond(reply: oneshot::Sender<Result<()>>) -> Cmd {
        Cmd::Respond {
            request_id: RequestId("request".into()),
            native_id: "native".into(),
            response: InteractionResponse::Elicitation(CreateElicitationResponse::new(
                ElicitationAction::Cancel,
            )),
            reply,
        }
    }

    #[test]
    fn cmd_respond_can_answer_release_wait_only_before_close() {
        check_cmd(respond, true, LEASE_ERROR);
        let (tx, mut rx) = oneshot::channel();
        let command = respond(tx).refuse_during_attach(
            Some(&lease(LeaseState::Releasing)),
            false,
            no_commands,
        );
        let Some(Cmd::Respond {
            request_id,
            native_id,
            response,
            reply,
        }) = command
        else {
            panic!("response must be passed through intact");
        };
        assert_eq!(request_id.0, "request");
        assert_eq!(native_id, "native");
        assert_eq!(
            response,
            InteractionResponse::Elicitation(CreateElicitationResponse::new(
                ElicitationAction::Cancel,
            ))
        );
        reply.send(Ok(())).unwrap();
        assert!(matches!(rx.try_recv(), Ok(Ok(()))));
    }

    #[test]
    fn cmd_commands_returns_builtins_only_while_lease_active() {
        let builtins = vec![CommandInfo {
            name: "model".into(),
            description: None,
            source: CommandSource::Builtin,
            action: CommandAction::Model,
        }];
        for lease in leases() {
            for closed in [false, true] {
                let active = lease.as_ref().is_some_and(Lease::active);
                let (tx, mut rx) = oneshot::channel();
                let command = Cmd::Commands { reply: tx }.refuse_during_attach(
                    lease.as_ref(),
                    closed,
                    || {
                        assert!(active);
                        builtins.clone()
                    },
                );
                if active {
                    assert!(command.is_none());
                    assert_eq!(rx.try_recv().unwrap().unwrap(), builtins);
                    assert!(matches!(rx.try_recv(), Err(TryRecvError::Closed)));
                    let (tx, rx) = oneshot::channel();
                    drop(rx);
                    assert!(
                        Cmd::Commands { reply: tx }
                            .refuse_during_attach(lease.as_ref(), closed, || builtins.clone(),)
                            .is_none()
                    );
                } else {
                    assert_preserved(command, &mut rx);
                }
            }
        }
    }

    fn check_bypass<T>(build: impl Fn(oneshot::Sender<T>) -> Cmd) {
        for lease in leases() {
            for closed in [false, true] {
                let (tx, mut rx) = oneshot::channel();
                let command = build(tx).refuse_during_attach(lease.as_ref(), closed, no_commands);
                assert_preserved(command, &mut rx);
            }
        }
    }

    #[test]
    fn cmd_attach_begin_bypasses_refusal() {
        check_bypass(|reply| Cmd::AttachBegin { force: true, reply });
    }

    #[test]
    fn cmd_attach_end_bypasses_refusal() {
        check_bypass(|reply| Cmd::AttachEnd {
            lease_id: "lease".into(),
            reply,
        });
    }

    #[test]
    fn cmd_attach_release_bypasses_refusal() {
        check_bypass(|reply| Cmd::AttachRelease { reply });
    }

    #[test]
    fn cmd_transcript_bypasses_refusal() {
        check_bypass(|reply| Cmd::Transcript {
            before: None,
            limit: 10,
            reply,
        });
    }

    #[test]
    fn cmd_admitted_remains_outside_refusal() {
        for lease in leases() {
            let command = Cmd::Admitted(LaunchIntent {
                prepare: true,
                prompt: None,
                followups: Vec::new(),
            })
            .refuse_during_attach(lease.as_ref(), true, no_commands);
            assert!(matches!(
                command,
                Some(Cmd::Admitted(LaunchIntent { prepare: true, .. }))
            ));
        }
    }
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
fn resets_idle_baseline(event: &AgentEvent) -> bool {
    match event {
        AgentEvent::Status { status, .. } => *status != RunStatus::Idle,
        AgentEvent::Usage(_) => false,
        _ => true,
    }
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
            self.lease = lease;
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
                && let Err(error) = self.write_cmd(AgentCommand::GetState).await
            {
                eprintln!("demid: {}: state probe: {error}", self.id);
            }
            let deadline = self
                .codec
                .as_ref()
                .and_then(|c| c.next_deadline())
                .filter(|d| caught_up && self.conn.is_some() && self.tick_for != Some(*d));
            let stop_due = self.stopping.as_ref().map(|s| s.deadline);
            // Push must not confuse the prompt receipt -> agent_start gap
            // (or a queued command) with an idle director/tree. This is only
            // telemetry; it never changes lifecycle, admission or the codec.
            self.notification_busy.store(
                !caught_up
                    || !rx.is_empty()
                    || self.stopping.is_some()
                    || !self.pending.is_empty()
                    || self.awaiting_input
                    || self.awaiting_hydrate
                    || !self.delivery_receipts.is_empty()
                    || !self.answer_receipts.is_empty()
                    || !self.pending_controls.is_empty()
                    || !self.notification_prompts.is_empty()
                    || (self.codec.is_some() && self.conn.is_none())
                    || self.codec.as_ref().is_some_and(|codec| codec.is_busy()),
                Ordering::Relaxed,
            );
            tokio::select! {
                cmd = rx.recv(), if caught_up => match cmd {
                    Some(c) => {
                        self.notification_busy.store(true, Ordering::Relaxed);
                        self.command(c).await;
                    },
                    None => break,
                },
                msg = next_msg(&mut self.conn) => {
                    self.notification_busy.store(true, Ordering::Relaxed);
                    self.shim_msg(msg).await;
                },
                () = sleep_until(deadline.map(instant_of)) => {
                    // Expiry must have a place in the log, so a replay
                    // expires the dialog at the same point: ask for a tick.
                    self.tick_for = deadline;
                    self.req(ShimRequest::Tick, None).await;
                }
                () = sleep_until(stop_due) => self.stop_timeout().await,
                _ = attach_tick.tick(), if caught_up && self.lease.as_ref().is_some_and(Lease::active) => self.attach_poll().await,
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

    /// Start the idle baseline only after the actor, codec, shim receipts,
    /// persisted requests and pending delivery store agree
    /// that this worker is idle. Pi's get_state probe also rules out queued
    /// follow-ups (`pendingMessageCount`); a row labelled idle is insufficient.
    async fn auto_park_check(&mut self, commands: &mpsc::UnboundedReceiver<Cmd>) {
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
                self.lease.as_ref().is_some_and(Lease::active)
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
        let pending_receipt = !self.pending.is_empty()
            || self.awaiting_input
            || !self.delivery_receipts.is_empty()
            || !self.answer_receipts.is_empty()
            || !self.pending_controls.is_empty();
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
            let (reply, _reply_rx) = oneshot::channel();
            self.stop(StopMode::Park, Some(info), reply).await;
        }
    }

    /// Sends a shim request; `tag` marks an answer's write.
    async fn req(&mut self, request: ShimRequest, tag: Option<String>) -> bool {
        let Some(c) = self.conn.as_mut() else {
            return false;
        };
        match c.request(request).await {
            Ok(()) => {
                self.pending.push_back(tag);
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

    fn fail(&mut self, e: String) {
        eprintln!("demid: {}: {e}", self.id);
        // No harness runs, so no turn is starting (as after an exit).
        self.status = RunStatus::Idle;
        if let Err(e) = self.d.reg.set_status(&self.id, RunStatus::Idle) {
            eprintln!("demid: {}: {e}", self.id);
        }
        self.set_lifecycle(Lifecycle::Failed { message: e });
    }

    // ---- launching ------------------------------------------------------

    async fn prepare_workspace(&mut self) -> Result<()> {
        let rec = self.record()?;
        match &rec.spec.workspace {
            Some(WorkspaceReq::Isolated { base }) => {
                self.create_workspace(&rec, base.clone()).await?
            }
            Some(WorkspaceReq::Join { workspace_id }) => {
                let ws = self
                    .d
                    .reg
                    .workspace(workspace_id)?
                    .ok_or_else(|| format!("unknown workspace {workspace_id}"))?;
                if !ws.state.is_active() {
                    return Err(format!("workspace is {}", ws.state));
                }
                // A cwd inside the workspace keeps its place (a subdirectory);
                // any other cwd starts at the workspace root.
                let cwd = crate::util::relative_within(&rec.cwd, &ws.path)
                    .filter(|rel| !rel.as_os_str().is_empty())
                    .map_or_else(|| ws.path.clone(), |rel| ws.path.join(rel));
                self.d.reg.set_cwd(&self.id, &cwd, Some(workspace_id))?;
            }
            Some(WorkspaceReq::Shared) | None => {}
        }
        Ok(())
    }

    async fn execute_launch(&mut self, intent: LaunchIntent) -> Result<()> {
        // A queued stop can cancel a reservation before this command arrives.
        if self.record()?.lifecycle != Lifecycle::Starting {
            return Ok(());
        }
        if intent.prepare {
            self.prepare_workspace().await?;
        }
        self.refresh_stale_workspace().await?;
        self.launch().await?;
        self.d
            .reg
            .set_last_status_before_interrupt(&self.id, None)?;
        let followups = intent.followups;
        if let Some(Prompt { text, mode, origin }) = intent.prompt {
            // Delayed admission must do the same dynamic slash preflight as
            // an immediate send; attach-only commands never become model text.
            // No prompt has been submitted yet on this fresh launch. A refused
            // preflight must not strand its row in Starting forever.
            if text.trim_start().starts_with('/') {
                self.status = RunStatus::Idle;
                self.d.reg.set_status(&self.id, RunStatus::Idle)?;
                self.d.publish_row(&self.id);
            }
            let (reply, _) = oneshot::channel();
            self.send_running(text, mode, origin, Disposition::Sent, reply)
                .await;
        } else {
            self.status = RunStatus::Idle;
            self.d.reg.set_status(&self.id, RunStatus::Idle)?;
            self.d.publish_row(&self.id);
        }
        // Messages sent while queued (or held by a queued stop) follow in
        // order, with their senders' modes, as if they had arrived just
        // after the launch prompt.
        for Prompt { text, mode, origin } in followups {
            let (reply, _) = oneshot::channel();
            self.send_running(text, mode, origin, Disposition::Sent, reply)
                .await;
        }
        Ok(())
    }

    async fn relaunch(&mut self, prompt: Option<Prompt>) -> Result<bool> {
        let rec = self.record()?;
        let repo = self.d.writer_repo(&rec).await?;
        let mut intent = LaunchIntent {
            prepare: self.d.reg.latest_launch(&self.id)?.is_none() && rec.workspace_id.is_none(),
            prompt,
            followups: Vec::new(),
        };
        let admitted = self.d.submit(&self.id, repo.as_deref(), &mut intent)?;
        if admitted && let Err(e) = self.execute_launch(intent).await {
            self.fail(e.clone());
            return Err(e);
        }
        Ok(admitted)
    }

    /// Intent first: the workspace row and the agent's new cwd are written
    /// before `jj workspace add` runs.
    async fn create_workspace(&mut self, rec: &AgentRecord, base: Option<String>) -> Result<()> {
        let jj = self.d.cfg.jj.clone();
        let cwd = rec.cwd.clone();
        let source = tokio::task::spawn_blocking(move || jj.repo_root(&cwd))
            .await
            .map_err(ctx("jj"))?
            .map_err(|e| e.to_string())?;

        // A nested dispatch is identified by the Demi-provided parent id and
        // the actual jj workspace containing its cwd. Never infer it from a
        // path alone: ordinary dispatches in the owner's checkout stay normal.
        let nested = if let Some(parent_id) = &rec.spec.parent_id
            && let Some(parent) = self.d.reg.agent(parent_id)?
            && let Some(workspace_id) = &parent.workspace_id
        {
            self.d
                .reg
                .workspace(workspace_id)?
                .filter(|ws| canonicalize_or_keep(&source) == canonicalize_or_keep(&ws.path))
        } else {
            None
        };
        let repo = nested
            .as_ref()
            .map_or_else(|| source.clone(), |parent| parent.repo_root.clone());
        let command_workspace = nested
            .as_ref()
            .map_or_else(|| source.clone(), |parent| parent.path.clone());
        let freeze_parent = nested.as_ref().filter(|_| base.is_none());
        let initial_base = if freeze_parent.is_some() {
            workspace::PARENT_REVSET
        } else {
            base.as_deref().unwrap_or(workspace::DEFAULT_BASE)
        };
        let ws_id = WorkspaceId(self.id.0.to_lowercase());
        // Held until `workspace add` finishes: two dispatches whose names
        // slug alike must not both pick the same free name (jj would merge
        // the concurrent adds into one workspace).
        let _repo_lock = self.d.repo_lock(&repo).await;
        let (jj, names_repo) = (self.d.cfg.jj.clone(), repo.clone());
        let mut existing = tokio::task::spawn_blocking(move || jj.workspace_names(&names_repo))
            .await
            .map_err(ctx("jj"))?
            .map_err(|e| format!("workspace: {e}"))?;
        existing.extend(self.d.reg.workspace_jj_names()?);
        let mut plan = workspace::plan(
            &self.d.cfg.paths.workspaces(),
            &repo,
            &ws_id.0,
            workspace::jj_name(&rec.name, &self.id.0, &existing),
            Some(initial_base),
        );
        self.d.reg.insert_workspace(&WorkspaceRecord {
            id: ws_id.clone(),
            repo_root: repo,
            path: plan.path.clone(),
            jj_name: plan.name.clone(),
            base: plan.base.clone(),
            base_commit: None,
            colocated: None,
            owned: false,
            state: WorkspaceState::Creating,
        })?;
        self.d.reg.set_cwd(&self.id, &plan.path, Some(&ws_id))?;

        if let Some(parent) = freeze_parent {
            let parent_path = parent.path.clone();
            let jj = self.d.cfg.jj.clone();
            let frozen = tokio::task::spawn_blocking(move || jj.freeze_parent(&parent_path))
                .await
                .map_err(ctx("jj"))?;
            if let Err(e) = &frozen
                && e.is_stale()
            {
                self.d.mark_workspace_stale(&parent.id);
            }
            let frozen = frozen.map_err(|e| e.to_string());
            match frozen {
                Ok(base_commit) => {
                    plan.base = base_commit.clone();
                    self.d.reg.set_workspace_base(&ws_id, &base_commit)?;
                }
                Err(e) => {
                    self.d
                        .reg
                        .set_workspace_state(&ws_id, WorkspaceState::Failed)?;
                    return Err(format!("workspace: snapshot parent: {e}"));
                }
            }
        }

        let jj = self.d.cfg.jj.clone();
        let created =
            tokio::task::spawn_blocking(move || jj.create_from(&plan, &command_workspace))
                .await
                .map_err(ctx("jj"))?;
        match created {
            Ok(c) => self
                .d
                .reg
                .set_workspace_created(&ws_id, &c.base_commit, c.colocated),
            Err(e) => {
                self.d
                    .reg
                    .set_workspace_state(&ws_id, WorkspaceState::Failed)?;
                Err(format!("workspace: {e}"))
            }
        }
    }

    fn launch_driver(&self, launch: u32, cwd: PathBuf) -> Box<dyn Driver> {
        let cfg = &self.d.cfg;
        let mut driver = cfg.harness.driver(self.id.clone(), launch, cwd);
        driver.set_rate_limit_patterns(&cfg.rate_limit.patterns);
        driver
    }

    /// Starts launch n+1 under a new shim and begins reading its log.
    async fn launch(&mut self) -> Result<()> {
        let rec = self.record()?;
        if let Some(workspace_id) = &rec.workspace_id {
            let workspace = self
                .d
                .reg
                .workspace(workspace_id)?
                .ok_or_else(|| format!("unknown workspace {workspace_id}"))?;
            if !workspace.state.is_active() {
                return Err(format!("agent workspace is {}", workspace.state));
            }
        }
        self.fail_controls(PI_EXITED_BEFORE_REPLY);
        let cfg = &self.d.cfg;
        let agent_dir = cfg.paths.agent_dir(&self.id);
        crate::util::private_dirs(&agent_dir)?;

        let n = self.launch + 1;
        let argv = attach::argv(cfg, &rec, true)?;
        let places = crate::cache::places(&self.d, &rec)?;
        let env = attach::env(cfg, &rec, true, &places);
        let unset = attach::unset(cfg, &places, &env);
        let env: Vec<_> = env.into_iter().collect();
        let manifest = json!({
            "argv": argv,
            "env": env.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            "cwd": rec.cwd,
        });
        std::fs::write(
            agent_dir.join(demi_shim::paths::launch_json(n)),
            format!("{manifest}\n"),
        )
        .map_err(ctx("launch manifest"))?;

        if shim::alive(&agent_dir) {
            return Err(
                "another writer (a shim or attached Pi) still holds the agent's session lock"
                    .into(),
            );
        }
        // Persist intent before any external launch. Failed attempts still
        // consume their launch number.
        self.d.reg.insert_launch(&self.id, n)?;
        self.launch = n;
        self.idle_since = None;
        self.codec = None;
        self.conn = None;
        self.commands = None;
        self.pending.clear();
        self.transcript = Transcript::default();
        *self.ring.lock().unwrap() = Ring::starting_after(Some(Cursor {
            launch: n,
            seq: 0,
            idx: 0,
        }));
        let sock = cfg.paths.shim_sock(&self.id);
        self.d.reg.set_launch_shim(&self.id, n, &sock, 0, 0)?;
        let (shim_cmd, id, cwd) = (cfg.shim.clone(), self.id.0.clone(), rec.cwd.clone());
        let dir = agent_dir.clone();
        let ready = tokio::task::spawn_blocking(move || {
            shim::spawn(&shim::Launch {
                shim: &shim_cmd,
                agent_dir: &dir,
                id: &id,
                n,
                cwd: &cwd,
                argv: &argv,
                env: &env,
                unset: &unset,
            })
        })
        .await
        .map_err(ctx("shim"))?;
        let ready = match ready {
            Ok(r) => r,
            Err(e) => {
                let _ = self
                    .d
                    .reg
                    .set_launch_exit(&self.id, n, &json!({"error": e}));
                return Err(e);
            }
        };
        let connected = async {
            self.d.reg.set_launch_shim(
                &self.id,
                n,
                &ready.sock,
                ready.shim_pid,
                ready.child_pid,
            )?;
            let mut conn = ShimConn::connect(&ready.sock).await?;
            conn.request(ShimRequest::Read { from: 1 }).await?;
            Ok::<_, String>(conn)
        }
        .await;
        let conn = match connected {
            Ok(c) => c,
            Err(e) => {
                // Don't leave a harness running that nobody reads.
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(ready.shim_pid),
                    nix::sys::signal::Signal::SIGKILL,
                );
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(ready.child_pid),
                    nix::sys::signal::Signal::SIGTERM,
                );
                let _ = self
                    .d
                    .reg
                    .set_launch_exit(&self.id, n, &json!({"error": e}));
                return Err(e);
            }
        };
        self.codec = Some(self.launch_driver(n, rec.cwd));
        self.conn = Some(conn);
        self.pending.push_back(None);
        self.last_seq = 0;
        self.replay_until = 0;
        self.status = RunStatus::Starting;
        self.d.reg.set_status(&self.id, RunStatus::Starting)?;
        self.set_lifecycle(Lifecycle::Running);
        // Learn the harness's actual model/thinking (its defaults when the
        // launch chose none). Until it answers, the row shows the selection.
        self.d.reg.clear_live(&self.id);
        if let Err(error) = self.write_cmd(AgentCommand::GetState).await {
            eprintln!("demid: {}: state probe: {error}", self.id);
        }
        if self
            .d
            .reg
            .lease(&self.id)?
            .is_some_and(|l| l.status.state == LeaseState::Resuming)
        {
            self.hydrate().await?;
        }
        Ok(())
    }

    /// Finished history is query-only. Restore just the latest live codec;
    /// a dormant actor created for a command needs only the launch number.
    async fn restore(&mut self, live: bool) -> Result<()> {
        let rec = self.record()?;
        self.status = rec.run_status;
        let Some(l) = self.d.reg.latest_launch(&self.id)? else {
            return Ok(());
        };
        self.launch = l.n;
        if !live {
            return Ok(());
        }
        self.codec = Some(self.launch_driver(l.n, rec.cwd));
        let sock = l
            .shim_sock
            .unwrap_or_else(|| self.d.cfg.paths.shim_sock(&self.id));
        let mut conn = ShimConn::connect(&sock).await?;
        conn.request(ShimRequest::Read { from: 1 }).await?;
        self.conn = Some(conn);
        self.pending.push_back(None);
        self.replay_until = l.last_seq;
        // Replayed records are not published again; the logs serve them.
        *self.ring.lock().unwrap() = Ring::starting_after(Some(Cursor {
            launch: l.n,
            seq: l.last_seq,
            idx: u32::MAX,
        }));
        let terminal_lifecycle = match &rec.lifecycle {
            Lifecycle::Stopped(StopReason::RateLimited { .. }) => Some(rec.lifecycle.clone()),
            _ => rec
                .stop_intent
                .as_ref()
                .and_then(|intent| intent.auto_park.clone())
                .map(|auto| Lifecycle::Parked { auto: Some(auto) }),
        };
        if let Some(mode) = rec
            .stop_intent
            .map(|intent| intent.mode)
            .or_else(|| terminal_lifecycle.as_ref().map(|_| StopMode::Park))
        {
            self.stopping = Some(Stopping {
                mode,
                replies: Vec::new(),
                deadline: Instant::now() + RESTORED_STOP,
                escalated: mode == StopMode::Kill,
                terminal_lifecycle,
            });
        }
        // Replay the logged hydration at its original boundary; never fetch
        // a new snapshot during restore (it can erase an in-flight prefix).
        // A state probe is safe once replay catches up: it refreshes the
        // row's model/thinking from the still-running harness.
        self.probe_state = self.stopping.is_none();
        Ok(())
    }

    // ---- attach lease ---------------------------------------------------

    fn save_attach(&self) -> Result<()> {
        if let Some(l) = &self.lease {
            self.d.reg.save_lease(&self.id, l)?;
        }
        self.d.publish_row(&self.id);
        Ok(())
    }

    async fn attach_begin(&mut self, force: bool, reply: oneshot::Sender<Result<AttachResult>>) {
        // A create may have completed after its client timed out or demid died.
        // Recover that exact lease/name instead of creating another TUI.
        if let Some(l) = &self.lease
            && l.status.state == LeaseState::Failed
            && self.conn.is_none()
            && attach::exists(&self.d.cfg, &l.status.zmx_session).await == Ok(true)
        {
            if let Some(l) = &mut self.lease {
                l.status.state = LeaseState::Attached;
            }
            let _ = self.save_attach();
            self.set_lifecycle(Lifecycle::Attached);
        }
        if let Some(l) = &self.lease {
            if l.status.state == LeaseState::Attached {
                let _ = reply.send(self.record().map(|r| l.result(&self.d.cfg, &r)));
                return;
            }
            if l.active() {
                let name = self.record().map_or_else(|_| self.id.0.clone(), |r| r.name);
                let _ = reply.send(Err(if l.status.state == LeaseState::Releasing {
                    format!(
                        "an attach to {name} is already waiting for its turn to settle; \
                         run `demi attach --release {name}` to cancel it"
                    )
                } else {
                    format!("{name} is returning from an attach; run `demi attach {name}` again in a moment")
                }));
                return;
            }
        }
        if self.stopping.is_some() {
            let _ = reply.send(Err("agent is stopping".into()));
            return;
        }
        let rec = match self.record() {
            Ok(r) => r,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        // Refuse every failed agent (send/resume refuse only a failed
        // workspace and otherwise relaunch): a failed attach would turn it
        // into a parked one and erase why it failed.
        if let Lifecycle::Failed { message } = &rec.lifecycle {
            let (name, reason) = (&rec.name, message.lines().next().unwrap_or(""));
            let workspace = match rec
                .workspace_id
                .as_ref()
                .map(|w| self.d.reg.workspace(w))
                .transpose()
            {
                Ok(workspace) => workspace
                    .flatten()
                    .map(|w| w.state)
                    .filter(|state| !state.is_active()),
                Err(e) => {
                    let _ = reply.send(Err(e));
                    return;
                }
            };
            let _ = reply.send(Err(match workspace {
                // send/resume refuse this too: there is nothing to relaunch.
                Some(state) => format!(
                    "{name} failed: {reason}; its workspace is {state}, so `demi remove {name}` and dispatch it again"
                ),
                None => format!(
                    "{name} failed: {reason}; `demi send` or `demi resume` relaunches it, then attach"
                ),
            }));
            return;
        }
        let reserved = self.conn.is_none();
        if reserved
            && matches!(
                rec.lifecycle,
                Lifecycle::Parked { .. } | Lifecycle::Stopped(_)
            )
        {
            match self.d.reg.latest_launch(&self.id) {
                Ok(None) => {
                    // A cancelled queued dispatch has never prepared its
                    // workspace. Attaching now would run in the source cwd.
                    let _ = reply.send(Err(format!(
                        "{} has never launched; run `demi resume {}` before attaching",
                        rec.name, rec.name
                    )));
                    return;
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                    return;
                }
                Ok(Some(_)) => {}
            }
        }
        if reserved {
            let admission = match self.d.writer_repo(&rec).await {
                Ok(repo) => self.d.reserve_attach(&self.id, repo.as_deref()),
                Err(e) => Err(e),
            };
            if let Err(e) = admission {
                let _ = reply.send(Err(e));
                return;
            }
        }
        let dir = self.d.cfg.paths.agent_dir(&self.id);
        if let Err(e) = crate::util::private_dirs(&dir)
            .and_then(|()| attach::argv(&self.d.cfg, &rec, false).map(|_| ()))
        {
            if reserved {
                self.set_lifecycle(rec.lifecycle.clone());
            }
            let _ = reply.send(Err(e));
            return;
        }
        // Intent is committed before interrupt, stdin close, or zmx spawn.
        self.lease = match Lease::new(&self.d.cfg, &rec, force) {
            Ok(lease) => Some(lease),
            Err(e) => {
                if reserved {
                    self.set_lifecycle(rec.lifecycle);
                }
                let _ = reply.send(Err(e));
                return;
            }
        };
        if let Err(e) = self.save_attach() {
            self.lease = None;
            if reserved {
                self.set_lifecycle(rec.lifecycle);
            }
            let _ = reply.send(Err(e));
            return;
        }
        self.attach_replies.push(reply);
        self.attach_closed = false;
        self.checking_idle = false;
        if force
            && self.conn.is_some()
            && let Err(e) = self.interrupt(None).await
        {
            self.attach_failed(e);
        }
        self.attach_poll().await;
    }

    /// A fresh RPC return with no prompt is idle, whether or not hydration
    /// worked. Do not race a send already queued behind hydration.
    fn idle_after_hydrate(&mut self) {
        if self.status == RunStatus::Starting
            && !self.awaiting_input
            && !self.codec.as_ref().is_some_and(|c| c.is_busy())
        {
            self.status = RunStatus::Idle;
            let _ = self.d.reg.set_status(&self.id, RunStatus::Idle);
        }
    }

    fn attach_failed(&mut self, message: String) {
        let no_writer_lifecycle = match self.record() {
            Ok(record) if record.role == Role::Worker => Lifecycle::Parked { auto: None },
            Ok(_) | Err(_) => Lifecycle::Stopped(StopReason::User),
        };
        if let Some(l) = &mut self.lease {
            l.status.state = LeaseState::Failed;
            l.status.notice = Some(message.clone());
        }
        if let Err(e) = self.save_attach() {
            eprintln!("demid: lease persistence failed: {e}");
        }
        self.set_lifecycle(if self.conn.is_some() {
            Lifecycle::Running
        } else {
            no_writer_lifecycle
        });
        for r in self.attach_replies.drain(..) {
            let _ = r.send(Err(message.clone()));
        }
    }

    async fn attach_poll(&mut self) {
        let Some(mut l) = self.lease.clone() else {
            return;
        };
        match l.status.state {
            LeaseState::Releasing => {
                if self.conn.is_some() {
                    let candidate = matches!(self.status, RunStatus::Idle | RunStatus::Starting)
                        && !self.awaiting_input;
                    if candidate && !self.attach_closed {
                        let idle = self.codec.as_ref().map(|c| c.idle());
                        if idle == Some(Idle::Confirmed) {
                            self.attach_closed = true;
                            self.close_stdin().await;
                        } else if !self.checking_idle && idle != Some(Idle::AwaitingReceipts) {
                            self.checking_idle = true;
                            if let Err(e) = self.write_cmd(AgentCommand::GetState).await {
                                self.attach_failed(e);
                            }
                        }
                    }
                    return;
                }
                if shim::alive(&self.d.cfg.paths.agent_dir(&self.id)) {
                    return;
                }
                let rec = match self.record() {
                    Ok(r) => r,
                    Err(e) => {
                        self.attach_failed(e);
                        return;
                    }
                };
                // The RPC writer is gone, so its saved tail is final.
                l.since = self.d.cfg.harness.entry_tail(&rec.session_ref);
                // Claim the attached phase before external creation. Reconcile checks
                // this exact unique name if demid dies anywhere inside zmx create.
                l.status.state = LeaseState::Attached;
                self.lease = Some(l.clone());
                if let Err(e) = self.save_attach() {
                    self.attach_failed(e);
                    return;
                }
                self.set_lifecycle(Lifecycle::Attached);
                let created = match crate::cache::places(&self.d, &rec) {
                    Ok(places) => attach::create(&self.d.cfg, &rec, &l, &places).await,
                    Err(e) => Err(e),
                };
                if let Err(e) = created {
                    match attach::exists(&self.d.cfg, &l.status.zmx_session).await {
                        Ok(false) => {
                            self.attach_failed(e);
                            return;
                        }
                        Ok(true) => {
                            l.status.notice = Some(e);
                            self.lease = Some(l.clone());
                            let _ = self.save_attach();
                        }
                        Err(probe) => {
                            // Unknown is NOT dead: retain lease; never start another writer.
                            l.status.notice = Some(format!("{e}; {probe}; lease retained"));
                            self.lease = Some(l);
                            let _ = self.save_attach();
                            for r in self.attach_replies.drain(..) {
                                let _ =
                                    r.send(Err("zmx state unknown; attach lease retained".into()));
                            }
                            return;
                        }
                    }
                }
                for r in self.attach_replies.drain(..) {
                    let _ = r.send(Ok(l.result(&self.d.cfg, &rec)));
                }
            }
            LeaseState::Attached => {
                match attach::exists(&self.d.cfg, &l.status.zmx_session).await {
                    Ok(true) => {
                        self.set_lifecycle(Lifecycle::Attached);
                        return;
                    }
                    Err(e) => {
                        if l.status.notice.as_ref() != Some(&e) {
                            l.status.notice = Some(e);
                            self.lease = Some(l);
                            let _ = self.save_attach();
                        }
                        return;
                    }
                    Ok(false) => {}
                }
                // The helper holds shim.lock while the interactive harness runs.
                if shim::alive(&self.d.cfg.paths.agent_dir(&self.id)) {
                    return;
                }
                l.status.state = LeaseState::Resuming;
                // Demi continues the session it launched, even if the owner
                // switched sessions in Pi (DESIGN §8).
                l.status.notice = (!l.exit.is_file())
                    .then(|| "the interactive harness left no exit receipt".to_owned());
                self.lease = Some(l);
                if let Err(e) = self.save_attach() {
                    self.attach_failed(e);
                    return;
                }
                // No task, no resume message, no replay. Only reconnect idle RPC.
                if let Err(e) = self.launch().await {
                    self.attach_failed(e);
                }
                // The logged hydration response completes the lease, not
                // merely the shim readiness line.
            }
            LeaseState::Resuming => {
                // A daemon restart during return never initiates work. The existing
                // RPC shim (if any) is reconciled, otherwise leave the agent parked.
                if self.conn.is_some() {
                    if !self.awaiting_hydrate
                        && let Err(e) = self.hydrate().await
                    {
                        self.attach_failed(e);
                    }
                } else {
                    self.attach_failed(
                        "daemon restarted during RPC return; parked without resuming work".into(),
                    );
                }
            }
            _ => {}
        }
    }

    /// Ends an active lease and parks workers (stopping directors), unless a
    /// harness holds the session lock or the zmx session is still live.
    async fn attach_release(&mut self) -> std::result::Result<AttachStatus, AttachReleaseError> {
        let Some(l) = self.lease.clone().filter(Lease::active) else {
            return Err(AttachReleaseError::NoActiveLease);
        };
        // A wait that has not closed stdin is only intent: cancelling it
        // leaves the RPC harness running under Demi, its turn untouched.
        if l.status.state == LeaseState::Releasing && self.conn.is_some() {
            if self.attach_closed {
                return Err(AttachReleaseError::TooLate);
            }
            self.attach_failed("attach cancelled by the owner before the turn settled".into());
            return self
                .lease
                .as_ref()
                .map(|l| l.status.clone())
                .ok_or_else(|| AttachReleaseError::Other("lease lost".into()));
        }
        if self.conn.is_some() || shim::alive(&self.d.cfg.paths.agent_dir(&self.id)) {
            let name = self.record().map_or_else(|_| self.id.0.clone(), |r| r.name);
            return Err(AttachReleaseError::SessionLocked(format!(
                "a harness still holds the agent's session lock; if Pi is attached, quit it from `demi attach {name}`, otherwise the handoff is still finishing: retry in a moment"
            )));
        }
        // The lock is what guards the session; a zmx probe error alone
        // doesn't keep the lease.
        if attach::exists(&self.d.cfg, &l.status.zmx_session).await == Ok(true) {
            return Err(AttachReleaseError::ZmxSessionLive(format!(
                "zmx session {} is live; attach and quit Pi first",
                l.status.zmx_session
            )));
        }
        self.awaiting_hydrate = false;
        let notice = match self.record() {
            Ok(record) if record.role == Role::Worker => "released by the owner; parked",
            Ok(_) | Err(_) => "released by the owner; director stopped",
        };
        self.attach_failed(notice.into());
        self.lease
            .as_ref()
            .map(|l| l.status.clone())
            .ok_or_else(|| AttachReleaseError::Other("lease lost".into()))
    }

    /// Append what followed the lease's tail; a session with nothing saved
    /// before the attach is read whole.
    async fn hydrate(&mut self) -> Result<()> {
        let since = self.d.reg.lease(&self.id)?.and_then(|l| l.since);
        self.awaiting_hydrate = true;
        self.write_cmd(AgentCommand::Hydrate { since }).await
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
        let Some(c) = c.refuse_during_attach(self.lease.as_ref(), self.attach_closed, || {
            self.d.cfg.harness.builtin_commands()
        }) else {
            return;
        };
        match c {
            Cmd::Admitted(_) => unreachable!(),
            Cmd::Deliver { text, reply } => self.deliver(text, reply).await,
            Cmd::AttachBegin { force, reply } => self.attach_begin(force, reply).await,
            Cmd::AttachEnd { lease_id, reply } => {
                // Detach is NOT release; observe the interactive exit now
                // rather than answering from the last watch tick.
                let ours = self
                    .lease
                    .as_ref()
                    .is_some_and(|l| l.status.lease_id == lease_id);
                if ours
                    && self
                        .lease
                        .as_ref()
                        .is_some_and(|l| l.status.state == LeaseState::Attached)
                {
                    self.attach_poll().await;
                }
                let r = match &self.lease {
                    Some(l) if ours => Ok(l.status.clone()),
                    _ => Err("stale or unknown attach lease".into()),
                };
                let _ = reply.send(r);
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
            Cmd::Dequeue { reply } => match self.write_cmd(AgentCommand::Dequeue).await {
                Ok(()) => self.clearing.push_back(Clearing {
                    reply: Some(reply),
                    requeue: true,
                }),
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            },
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
                            AgentCommand::Respond {
                                native_id: native_id.clone(),
                                response,
                            },
                            Some(native_id.clone()),
                        )
                        .await;
                    match r {
                        Ok(()) => {
                            self.answer_receipts
                                .insert(native_id, AnswerReceipt { request_id, reply });
                        }
                        Err(e) => {
                            if let Err(rollback) =
                                self.d.reg.finish_request_answer(&request_id, false)
                            {
                                eprintln!("demid: {}: answer rollback: {rollback}", self.id);
                            }
                            let _ = reply.send(Err(e));
                        }
                    }
                }
            }
            Cmd::Stop { mode, reply } => self.stop(mode, None, reply).await,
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
                    .write_control(AgentCommand::GetCommands, PendingControl::Commands(reply))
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

    /// Cancel dialogs, clear the queue and abort; `reply` gets the cleared
    /// texts once the harness reports them (or none if it exits first).
    async fn interrupt(
        &mut self,
        reply: Option<oneshot::Sender<Result<Vec<String>>>>,
    ) -> Result<()> {
        match self.write_cmd(AgentCommand::Interrupt).await {
            Ok(()) => {
                self.clearing.push_back(Clearing {
                    reply,
                    requeue: false,
                });
                Ok(())
            }
            Err(e) => {
                if let Some(r) = reply {
                    let _ = r.send(Err(e.clone()));
                }
                Err(e)
            }
        }
    }

    async fn deliver(&mut self, text: String, reply: oneshot::Sender<Result<()>>) {
        let ready = async {
            if self.stopping.is_some() {
                return Err(AGENT_STOPPING.into());
            }
            if self.conn.is_none() {
                if !matches!(self.record()?.lifecycle, Lifecycle::Parked { .. }) {
                    return Err("parent is not running or parked".into());
                }
                // The delivery row remains pending while its parent's idle
                // relaunch queues; do not store/replay a second prompt intent.
                if !self.relaunch(None).await? {
                    return Err("parent relaunch queued for capacity".into());
                }
            } else if self.settled() {
                self.refresh_stale_workspace().await?;
            }
            let text = self.with_stale_note(text);
            let codec = self.codec.as_mut().ok_or(AGENT_NOT_RUNNING)?;
            let encoded = codec.encode(&AgentCommand::Send {
                text,
                mode: SendMode::FollowUp,
                origin: Origin::Demi,
            })?;
            if encoded.lines.len() != 1 {
                return Err("delivery requires one correlated send".into());
            }
            let line = encoded.lines.into_iter().next().unwrap();
            let id = delivery_response_id(&encoded.response_ids, || codec.send_id(&line))
                .ok_or(DELIVERY_ACK_REFUSAL)?;
            Ok((id, line))
        }
        .await;
        match ready {
            Ok((id, line)) => {
                self.notification_prompts.insert(id.clone());
                self.delivery_receipts.insert(id.clone(), reply);
                self.awaiting_input = true;
                if !self
                    .req(ShimRequest::Write { line: Some(line) }, Some(id.clone()))
                    .await
                {
                    self.delivery_receipts.remove(&id);
                    self.notification_prompts.remove(&id);
                }
            }
            Err(e) => {
                let _ = reply.send(Err(e));
            }
        }
    }

    async fn write_cmd(&mut self, cmd: AgentCommand) -> Result<()> {
        self.write_tagged(cmd, None).await
    }

    async fn write_tagged(&mut self, cmd: AgentCommand, tag: Option<String>) -> Result<()> {
        let (Some(codec), true) = (self.codec.as_mut(), self.conn.is_some()) else {
            return Err(AGENT_NOT_RUNNING.into());
        };
        let encoded = codec.encode(&cmd)?;
        if matches!(cmd, AgentCommand::Send { .. }) {
            self.notification_prompts
                .extend(encoded.response_ids.iter().cloned());
            self.awaiting_input = true;
        }
        for line in encoded.lines {
            if !self
                .req(ShimRequest::Write { line: Some(line) }, tag.clone())
                .await
            {
                for id in &encoded.response_ids {
                    self.notification_prompts.remove(id);
                }
                return Err(SHIM_CONNECTION_FAILED.into());
            }
        }
        Ok(())
    }

    /// Write a correlated Pi command and keep its caller until the adapter
    /// decodes the response from the shim log.
    async fn write_control(&mut self, cmd: AgentCommand, pending: PendingControl) -> Result<()> {
        let encoded = match self.codec.as_mut() {
            Some(codec) if self.conn.is_some() => codec.encode(&cmd),
            _ => Err(AGENT_NOT_RUNNING.into()),
        };
        let encoded = match encoded {
            Ok(encoded) => encoded,
            Err(error) => {
                fail_control(pending, error.clone());
                return Err(error);
            }
        };
        let Some(request_id) = encoded.response_ids.first().cloned() else {
            let error = "Pi command has no correlated response id".to_owned();
            fail_control(pending, error.clone());
            return Err(error);
        };
        if matches!(cmd, AgentCommand::Send { .. }) {
            self.notification_prompts.insert(request_id.clone());
            self.awaiting_input = true;
        }
        self.pending_controls.insert(request_id.clone(), pending);
        for line in encoded.lines {
            if !self
                .req(ShimRequest::Write { line: Some(line) }, None)
                .await
            {
                let error = SHIM_CONNECTION_FAILED.to_owned();
                self.notification_prompts.remove(&request_id);
                if let Some(pending) = self.pending_controls.remove(&request_id) {
                    fail_control(pending, error.clone());
                }
                return Err(error);
            }
        }
        Ok(())
    }

    fn validate_prompt_with_commands(&self, text: &str, commands: &[CommandInfo]) -> Result<()> {
        let name = text
            .trim_start()
            .strip_prefix('/')
            .and_then(|body| body.split_ascii_whitespace().next())
            .unwrap_or_default();
        if let Some(command) = commands.iter().find(|command| command.name == name)
            && command.source != CommandSource::Builtin
        {
            return if command.action == CommandAction::AttachOnly {
                Err(format!(
                    "Pi command `/{name}` needs Pi's TUI; attach with `space a`"
                ))
            } else {
                Ok(())
            };
        }
        self.d.cfg.harness.validate_prompt(text)
    }

    /// A send to a stopped agent relaunches it; one interrupted mid-turn
    /// gets the resume message ahead of the text, as `resume` would send.
    async fn send(
        &mut self,
        mut text: String,
        mode: SendMode,
        origin: Origin,
        reply: oneshot::Sender<Result<Disposition>>,
    ) {
        let mut held = Vec::new();
        let result = async {
            if self.stopping.is_some() {
                return Err(AGENT_STOPPING.into());
            }
            let mut disposition = Disposition::Sent;
            if self.conn.is_none() {
                if let Some(commands) = &self.commands {
                    self.validate_prompt_with_commands(&text, commands)?;
                } else {
                    self.d.cfg.harness.validate_prompt(&text)?;
                }
                let rec = self.record()?;
                match rec.lifecycle {
                    Lifecycle::Attached => return Err("the agent is attached".into()),
                    Lifecycle::Queued => {
                        // Held in the durable intent and delivered after
                        // admission; the sender is told it queued.
                        let prompt = Prompt {
                            text: text.clone(),
                            mode,
                            origin,
                        };
                        if self.d.add_queued_prompt(&self.id, prompt)? {
                            return Ok(Disposition::Queued);
                        }
                        return Err(
                            "the agent left the queue while the message was sent; send it again"
                                .into(),
                        );
                    }
                    Lifecycle::Starting => return Err("the agent is still starting".into()),
                    _ => {}
                }
                // A cancelled, never-launched dispatch still owes its
                // original task: it goes first (as `resume` would send it),
                // then any held messages (`merge_held`), then this text.
                let resume = self.resume_text(&rec);
                let task = (self.launch == 0)
                    .then(|| rec.spec.task.clone())
                    .flatten()
                    .filter(|_| resume.is_none());
                if let Some(resume) = resume {
                    text = format!("{resume}\n\n{text}");
                }
                let own = Prompt {
                    text: text.clone(),
                    mode,
                    origin,
                };
                let repo = self.d.writer_repo(&rec).await?;
                let mut intent = match task {
                    Some(task) => LaunchIntent {
                        prepare: rec.workspace_id.is_none(),
                        prompt: Some(Prompt {
                            text: task,
                            mode: SendMode::Auto,
                            origin: Origin::Demi,
                        }),
                        followups: vec![own],
                    },
                    None => LaunchIntent {
                        prepare: self.launch == 0 && rec.workspace_id.is_none(),
                        prompt: Some(own),
                        followups: Vec::new(),
                    },
                };
                if !self.d.submit(&self.id, repo.as_deref(), &mut intent)? {
                    return Ok(Disposition::Queued);
                }
                // Immediate sends retain their caller until Pi's receipt. A
                // queued send is durable and runs through execute_launch later.
                // Held messages merged ahead of this one (`merge_held`) are
                // delivered by the launch; this send's own text came last.
                if intent.followups.is_empty() {
                    intent.prompt = None;
                } else {
                    intent.followups.pop();
                }
                if let Err(error) = self.execute_launch(intent).await {
                    self.fail(error.clone());
                    return Err(error);
                }
                disposition = Disposition::Relaunched;
            } else {
                if self.settled() {
                    // This send starts a new turn: never update mid-turn.
                    self.refresh_stale_workspace().await?;
                }
                // Messages a queued stop held (an attach since then launched
                // without them) go ahead of this one, in their own modes.
                held = self.d.take_held_prompts(&self.id)?;
            }
            Ok::<_, String>(disposition)
        }
        .await;
        match result {
            Err(error) => {
                let _ = reply.send(Err(error));
            }
            Ok(Disposition::Queued) => {
                let _ = reply.send(Ok(Disposition::Queued));
            }
            Ok(disposition) => {
                for Prompt { text, mode, origin } in held {
                    let (reply, _) = oneshot::channel();
                    self.send_running(text, mode, origin, Disposition::Sent, reply)
                        .await;
                }
                self.send_running(text, mode, origin, disposition, reply)
                    .await
            }
        }
    }

    async fn send_running(
        &mut self,
        text: String,
        mode: SendMode,
        origin: Origin,
        disposition: Disposition,
        reply: oneshot::Sender<Result<Disposition>>,
    ) {
        if text.trim_start().starts_with('/') && self.commands.is_none() {
            let pending = PendingControl::SendPreflight {
                text,
                mode,
                origin,
                disposition,
                reply,
            };
            let _ = self.write_control(AgentCommand::GetCommands, pending).await;
        } else {
            let validation = if let Some(commands) = &self.commands {
                self.validate_prompt_with_commands(&text, commands)
            } else {
                self.d.cfg.harness.validate_prompt(&text)
            };
            if let Err(error) = validation {
                let _ = reply.send(Err(error));
                return;
            }
            let text = self.with_stale_note(text);
            let pending = PendingControl::Prompt {
                reply: Some(reply),
                disposition,
            };
            let _ = self
                .write_control(AgentCommand::Send { text, mode, origin }, pending)
                .await;
        }
    }

    async fn compact(
        &mut self,
        instructions: Option<String>,
        reply: oneshot::Sender<Result<CompactResult>>,
    ) -> Result<()> {
        if self.control_busy() {
            let error = "refusing to compact while the agent is busy; Pi manual compaction aborts the active turn";
            let _ = reply.send(Err(error.into()));
            return Err(error.into());
        }
        self.write_control(
            AgentCommand::Compact { instructions },
            PendingControl::Compact(reply),
        )
        .await
    }

    fn control_busy(&self) -> bool {
        self.awaiting_input
            || self.codec.as_ref().is_some_and(|codec| codec.is_busy())
            || self.status.blocks_compaction()
    }

    async fn configure(
        &mut self,
        model: Option<String>,
        thinking: Option<String>,
        reply: oneshot::Sender<Result<ConfigureResult>>,
    ) {
        if model.is_none() && thinking.is_none() {
            let _ = reply.send(Err("model or thinking is required".into()));
            return;
        }
        let first = if let Some(model_name) = model.as_deref() {
            match model_name.split_once('/') {
                Some((provider, model)) if !provider.is_empty() && !model.is_empty() => {
                    AgentCommand::SetModel {
                        provider: provider.to_owned(),
                        model: model.to_owned(),
                    }
                }
                _ => {
                    let _ = reply.send(Err("model must be provider/model".into()));
                    return;
                }
            }
        } else {
            AgentCommand::SetThinking(thinking.clone().unwrap_or_default())
        };
        let pending = PendingControl::Configure { reply, thinking };
        if let Err(error) = self.write_control(first, pending).await {
            eprintln!("demid: {}: configure: {error}", self.id);
        }
    }

    async fn models(&mut self, reply: oneshot::Sender<Result<ModelsResult>>) {
        let pending = PendingControl::Models {
            reply,
            models: None,
            thinking_levels: None,
        };
        if let Err(error) = self.write_control(AgentCommand::GetModels, pending).await {
            eprintln!("demid: {}: model discovery: {error}", self.id);
        }
    }

    async fn control(
        &mut self,
        action: AgentControl,
        reply: oneshot::Sender<Result<AgentControlResult>>,
    ) {
        let command = match &action {
            AgentControl::SessionStats => AgentCommand::GetStats,
            AgentControl::GetSessionName => AgentCommand::GetState,
            AgentControl::SetSessionName { name } => {
                AgentCommand::SetSessionName { name: name.clone() }
            }
            AgentControl::ExportHtml { output_path } => AgentCommand::ExportHtml {
                output_path: output_path.clone(),
            },
            AgentControl::CopyAssistantText => AgentCommand::LastAssistantText,
        };
        let pending = PendingControl::Control { reply, action };
        if let Err(error) = self.write_control(command, pending).await {
            eprintln!("demid: {}: control: {error}", self.id);
        }
    }

    /// The resume message for an agent interrupted mid-turn (DESIGN §4).
    fn resume_text(&self, rec: &AgentRecord) -> Option<String> {
        let rate_limited = matches!(
            rec.lifecycle,
            Lifecycle::Stopped(StopReason::RateLimited { .. })
        );
        let Lifecycle::Interrupted { reason } = &rec.lifecycle else {
            return rate_limited.then(|| {
                RESUME_MESSAGE
                    .replace("{reason}", "the previous turn stopped on a rate limit")
                    .replace(
                        "{time}",
                        &crate::util::iso8601(self.last_at.unwrap_or(rec.created_at)),
                    )
            });
        };
        let mid_turn = rec
            .last_status_before_interrupt
            .is_some_and(|status| status.is_mid_turn());
        let why = reason
            .as_deref()
            .and_then(|r| r.lines().next())
            .map_or("its process ended".into(), |r| {
                format!("its process ended: {r}")
            });
        let when = self.last_at.unwrap_or(rec.created_at);
        mid_turn.then(|| {
            RESUME_MESSAGE
                .replace("{reason}", &why)
                .replace("{time}", &crate::util::iso8601(when))
        })
    }

    /// Relaunches a stopped agent. An agent cut off mid-turn gets the resume
    /// message (DESIGN §4 Resume); nothing is replayed.
    async fn resume(&mut self) -> Result<()> {
        if self.conn.is_some() {
            // A rate-limit stop shows `stopped` before Pi has exited.
            return Err(if self.stopping.is_some() {
                AGENT_STOPPING.into()
            } else {
                "the agent is running".into()
            });
        }
        let rec = self.record()?;
        if matches!(
            rec.lifecycle,
            Lifecycle::Attached | Lifecycle::Queued | Lifecycle::Starting
        ) {
            return Err("the agent is not stopped".into());
        }
        let resume = self.resume_text(&rec).or_else(|| {
            // A cancelled, never-launched dispatch still has its original task.
            (self.launch == 0).then(|| rec.spec.task.clone()).flatten()
        });
        self.relaunch(resume.map(|text| Prompt {
            text,
            mode: SendMode::Auto,
            origin: Origin::Demi,
        }))
        .await?;
        Ok(())
    }

    async fn retire_director(&mut self, reply: oneshot::Sender<Result<()>>) {
        let rec = match self.record() {
            Ok(rec) => rec,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if rec.role != Role::Director {
            let _ = reply.send(Err("agent is not the global director".into()));
            return;
        }
        let lease_active = match self.d.reg.lease(&self.id) {
            Ok(lease) => lease.is_some_and(|lease| lease.active()),
            Err(error) => {
                let _ = reply.send(Err(format!("cannot verify director attach state: {error}")));
                return;
            }
        };
        if lease_active || rec.lifecycle == Lifecycle::Attached {
            let _ = reply.send(Err(
                "director has an active attach lease; return it to Demi before replacing its session".into(),
            ));
            return;
        }
        if self.stopping.is_some() {
            let _ = reply.send(Err("director is already stopping".into()));
            return;
        }
        if self.conn.is_some() {
            let busy = self.status.is_starting_or_mid_turn()
                || self.awaiting_input
                || self
                    .codec
                    .as_ref()
                    .is_some_and(|codec| codec.is_busy() || codec.has_open_requests());
            if busy {
                let _ = reply.send(Err(
                    "director is busy or has an open question; interrupt or let it settle before `demi director new`".into(),
                ));
                return;
            }
            self.stop(StopMode::Kill, None, reply).await;
            return;
        }
        if shim::alive(&self.d.cfg.paths.agent_dir(&self.id)) {
            let _ = reply.send(Err(
                "director has a live shim whose state is unavailable; refusing replacement".into(),
            ));
            return;
        }
        // Cancel a not-yet-admitted director before replacing it, too.
        if matches!(rec.lifecycle, Lifecycle::Queued | Lifecycle::Starting) {
            self.stop(StopMode::Kill, None, reply).await;
            return;
        }
        let _ = reply.send(Ok(()));
    }

    async fn stop(
        &mut self,
        mode: StopMode,
        auto_park: Option<AutoPark>,
        reply: oneshot::Sender<Result<()>>,
    ) {
        if mode == StopMode::Park {
            match self.record() {
                Ok(record) if record.role == Role::Director => {
                    let _ = reply.send(Err(
                        "directors never park; use `demi stop --kill` only when you intend to stop one".into(),
                    ));
                    return;
                }
                Ok(_) => {}
                Err(error) => {
                    let _ = reply.send(Err(error));
                    return;
                }
            }
        }
        if self.conn.is_none() {
            match self.d.cancel_queued(&self.id, mode) {
                Ok(true) => {
                    self.d.drain_queue();
                    let _ = reply.send(Ok(()));
                    return;
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                    return;
                }
                Ok(false) => {}
            }
            // Killing a parked agent marks it stopped. A later `send` or
            // `resume` still relaunches it.
            if mode == StopMode::Kill
                && self
                    .record()
                    .is_ok_and(|r| matches!(r.lifecycle, Lifecycle::Parked { .. }))
            {
                self.set_lifecycle(Lifecycle::Stopped(StopReason::User));
            }
            let _ = reply.send(Ok(()));
            return;
        }
        if let Some(s) = self.stopping.as_mut() {
            s.replies.push(reply);
            // A kill overrides a park in progress.
            if mode == StopMode::Kill && s.mode == StopMode::Park {
                s.mode = StopMode::Kill;
                s.terminal_lifecycle = None;
                s.escalated = true;
                s.deadline = Instant::now() + KILL_GRACE;
                self.persist_stop(Some(StopMode::Kill));
                self.signal(Signal::SIGTERM).await;
            }
            return;
        }
        if let Some(info) = &auto_park {
            if let Err(error) = self.persist_auto_park(info) {
                eprintln!(
                    "demid: {}: cannot persist auto-park intent: {error}",
                    self.id
                );
                let _ = reply.send(Err(error));
                return;
            }
        } else {
            self.persist_stop(Some(mode));
        }
        let mut s = Stopping {
            mode,
            replies: vec![reply],
            deadline: Instant::now() + PARK_GRACE,
            escalated: false,
            terminal_lifecycle: auto_park.map(|auto| Lifecycle::Parked { auto: Some(auto) }),
        };
        match mode {
            StopMode::Park => {
                let busy = self.status.needs_interrupt_before_park();
                let dialogs = self.codec.as_ref().is_some_and(|c| c.has_open_requests());
                if busy || dialogs {
                    let _ = self.interrupt(None).await;
                } else {
                    self.close_stdin().await;
                    s.escalated = true;
                }
            }
            StopMode::Kill => {
                self.signal(Signal::SIGTERM).await;
                s.escalated = true;
                s.deadline = Instant::now() + KILL_GRACE;
            }
        }
        self.stopping = Some(s);
    }

    async fn stop_timeout(&mut self) {
        let Some(s) = self.stopping.as_mut() else {
            return;
        };
        if s.escalated {
            s.deadline = Instant::now() + KILL_GRACE;
            self.signal(Signal::SIGKILL).await;
        } else {
            s.escalated = true;
            s.deadline = Instant::now() + PARK_GRACE;
            self.close_stdin().await;
        }
    }

    async fn close_stdin(&mut self) {
        self.req(ShimRequest::CloseStdin, None).await;
    }

    async fn signal(&mut self, sig: Signal) {
        self.req(
            ShimRequest::Signal {
                sig: sig.into(),
                group: true,
            },
            None,
        )
        .await;
    }

    // ---- the log --------------------------------------------------------

    async fn shim_msg(&mut self, m: ShimMsg) {
        match m {
            ShimMsg::Record(r) => self.on_record(r).await,
            ShimMsg::Reply(v) => {
                let tag = self.pending.pop_front().flatten();
                if let Some(native) = tag {
                    if v["ok"] == false {
                        eprintln!("demid: {}: shim refused: {v}", self.id);
                        if let Some(receipt) = self.answer_receipts.remove(&native) {
                            if let Err(e) =
                                self.d.reg.finish_request_answer(&receipt.request_id, false)
                            {
                                eprintln!("demid: {}: answer rollback: {e}", self.id);
                            }
                            let _ = receipt.reply.send(Err("shim refused answer write".into()));
                        }
                        self.notification_prompts.remove(&native);
                        if let Some(reply) = self.delivery_receipts.remove(&native) {
                            let _ = reply.send(Err("shim refused delivery write".into()));
                        }
                    } else if let Some(receipt) = self.answer_receipts.remove(&native) {
                        match self.d.reg.finish_request_answer(&receipt.request_id, true) {
                            Ok(()) => {
                                let _ = receipt.reply.send(Ok(()));
                            }
                            Err(e) => {
                                let _ = receipt.reply.send(Err(e));
                            }
                        }
                    }
                }
            }
            ShimMsg::Exit(v) => self.exited(v).await,
            ShimMsg::Closed => self.lost().await,
        }
    }

    async fn on_record(&mut self, r: Record) {
        let live = r.seq > self.replay_until;
        if live {
            // This actor has crossed its own replay boundary. Capture the
            // preceding root snapshot before this new record mutates it.
            self.notification_restored.store(true, Ordering::Relaxed);
            self.d.push.live_boundary(&self.d, &self.id);
        }
        let Some(codec) = self.codec.as_mut() else {
            return;
        };
        let mut requeue = Vec::new();
        let events: Vec<AgentEvent> = match r.dir {
            Dir::Out | Dir::Oversized { .. } => {
                let previous_run = codec.run_generation();
                let decoded = match r.dir {
                    Dir::Oversized { bytes } => codec.decode_oversized(&r.body, bytes, r.at),
                    _ => codec.decode(&r.body, r.at),
                };
                let generation = codec.run_generation();
                if live && generation != previous_run {
                    self.d.push.run_started(&self.d, &self.id, generation);
                }
                // Hydration markers come first in their record, as the
                // snapshot is applied before the record's other events.
                let mut markers = Vec::new();
                let mut events = Vec::new();
                for d in decoded {
                    match d {
                        Output::Event(e) => events.push(e),
                        Output::Probed => self.checking_idle = false,
                        Output::TurnEnded => {
                            if live
                                && self
                                    .stats_at
                                    .is_none_or(|at| at.elapsed() >= TURN_STATS_EVERY)
                            {
                                self.want_stats = true;
                            }
                        }
                        Output::Accepted { id, result } => {
                            if result.is_err() {
                                self.notification_prompts.remove(&id);
                            }
                            if let Some(reply) = self.delivery_receipts.remove(&id) {
                                let _ = reply.send(result);
                            }
                        }
                        Output::Settled(settlement) => {
                            self.notification_prompts.clear();
                            if live {
                                // Persist before advancing the launch cursor. A repeated
                                // record is idempotent by (worker, launch, settle seq).
                                let result = self.record().and_then(|a| {
                                    self.d.reg.settle(&a, self.launch, r.seq, r.at, settlement)
                                });
                                if let Err(e) = result {
                                    // Do not checkpoint past an unpersisted settlement.
                                    eprintln!("demid: {}: {e}", self.id);
                                    self.conn = None;
                                    return;
                                }
                                self.d.push.settled(&self.d, &self.id, self.launch);
                            }
                        }
                        Output::Hydrated(Ok(h)) => {
                            self.awaiting_hydrate = false;
                            markers.push(AgentEvent::Hydrated);
                            for e in h.entries {
                                self.transcript.apply(e.at, &e.update);
                            }
                            self.idle_after_hydrate();
                            if let Some(l) = &mut self.lease
                                && l.status.state == LeaseState::Resuming
                            {
                                l.status.state = LeaseState::Completed;
                                let _ = self.save_attach();
                            }
                            self.d.publish_row(&self.id);
                        }
                        Output::Hydrated(Err(e)) => {
                            self.awaiting_hydrate = false;
                            self.idle_after_hydrate();
                            self.attach_failed(e);
                            self.d.publish_row(&self.id);
                        }
                        Output::QueueCleared { owner, others } => {
                            if !live {
                                continue;
                            }
                            let Some(clearing) = self.clearing.pop_front() else {
                                continue;
                            };
                            let mut texts = owner;
                            if clearing.requeue {
                                // A dequeue takes back only the owner's messages;
                                // what other agents sent goes straight back in.
                                requeue.extend(others);
                            } else {
                                // An interrupt stops the turn: everything that was
                                // waiting returns to the owner to resend or drop,
                                // labelled so another sender's text isn't taken
                                // for the owner's own.
                                texts.extend(others.into_iter().map(|m| {
                                    if let Some((name, body)) =
                                        crate::delivery::parse_agent_message(&m.text)
                                    {
                                        return format!("[queued by {name}] {body}");
                                    }
                                    let from = match m.origin {
                                        Origin::Director => "the director",
                                        _ => "an agent",
                                    };
                                    format!("[queued by {from}] {}", m.text)
                                }));
                            }
                            if let Some(r) = clearing.reply {
                                let _ = r.send(Ok(texts));
                            }
                        }
                        Output::Control { request_id, result } => {
                            self.control_response(request_id, result).await;
                        }
                    }
                }
                markers.extend(events);
                markers
            }
            Dir::In => codec.decode_input(&r.body, r.at),
            Dir::Tick => {
                self.tick_for = None;
                codec.expire(r.at)
            }
        };
        if self.codec.as_ref().is_some_and(|c| c.is_busy()) {
            self.awaiting_input = false;
        }
        if events.iter().any(resets_idle_baseline) {
            self.idle_since = None;
        }
        let rate_limited = events.iter().any(|event| {
            matches!(
                event,
                AgentEvent::Status {
                    status: RunStatus::RateLimited,
                    ..
                }
            )
        });
        // Extension status/widgets and the queue live on the row; a replay
        // rebuilds them silently.
        let mut live_ui_changed = false;
        for e in &events {
            live_ui_changed |= self.d.reg.apply_live_event(&self.id, e);
        }
        if live && live_ui_changed {
            self.d.publish_row(&self.id);
        }
        for (i, e) in events.into_iter().enumerate() {
            let cursor = Cursor {
                launch: self.launch,
                seq: r.seq,
                idx: i as u32,
            };
            let mode = if live {
                EmitMode::Live
            } else {
                EmitMode::Replay
            };
            self.emit(cursor, r.at, e, mode);
        }
        if live && rate_limited {
            self.begin_rate_limit_stop();
        }
        self.last_seq = r.seq;
        self.last_at = Some(r.at);
        if live && let Err(e) = self.d.reg.set_last_seq(&self.id, self.launch, r.seq) {
            eprintln!("demid: {}: {e}", self.id);
        }
        for m in requeue {
            let mode = if m.follow_up {
                SendMode::FollowUp
            } else {
                SendMode::Steer
            };
            let send = AgentCommand::Send {
                text: m.text,
                mode,
                origin: m.origin,
            };
            if let Err(e) = self.write_cmd(send).await {
                eprintln!("demid: {}: requeue after dequeue: {e}", self.id);
            }
        }
        if live {
            self.after_record().await;
        }
    }

    async fn control_response(
        &mut self,
        request_id: String,
        result: std::result::Result<ControlResponse, String>,
    ) {
        if result.is_err()
            || matches!(
                &result,
                Ok(ControlResponse::Prompt(PromptDisposition::Handled))
            )
        {
            self.notification_prompts.remove(&request_id);
        }
        // Every state reply, including idle probes nobody awaits, says what
        // the harness is really running; rows show it.
        if let Ok(ControlResponse::SessionState {
            model, thinking, ..
        }) = &result
            && self.d.reg.set_reported(
                &self.id,
                Reported {
                    model: model.clone(),
                    thinking: thinking.clone(),
                },
            )
        {
            self.d.publish_row(&self.id);
        }
        let Some(pending) = self.pending_controls.remove(&request_id) else {
            return;
        };
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                fail_control(pending, error);
                return;
            }
        };
        match (pending, response) {
            (PendingControl::Prompt { reply, disposition }, ControlResponse::Prompt(prompt)) => {
                // `handled` says only that this prompt did not start a run.
                // Extension-triggered work is tracked by normal lifecycle events.
                let _handled = matches!(prompt, PromptDisposition::Handled);
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(disposition));
                }
            }
            (PendingControl::Commands(reply), ControlResponse::Commands(commands)) => {
                self.commands = Some(commands.clone());
                let _ = reply.send(Ok(commands));
            }
            (
                PendingControl::SendPreflight {
                    text,
                    mode,
                    origin,
                    disposition,
                    reply,
                },
                ControlResponse::Commands(commands),
            ) => {
                self.commands = Some(commands.clone());
                if let Err(error) = self.validate_prompt_with_commands(&text, &commands) {
                    let _ = reply.send(Err(error));
                    return;
                }
                let pending = PendingControl::Prompt {
                    reply: Some(reply),
                    disposition,
                };
                let _ = self
                    .write_control(AgentCommand::Send { text, mode, origin }, pending)
                    .await;
            }
            (PendingControl::Compact(reply), ControlResponse::Compact(result)) => {
                let _ = reply.send(Ok(result));
            }
            (
                PendingControl::Models {
                    reply,
                    models: _,
                    thinking_levels,
                },
                ControlResponse::Models(models),
            ) => {
                let pending = PendingControl::Models {
                    reply,
                    models: Some(models),
                    thinking_levels,
                };
                let _ = self
                    .write_control(AgentCommand::GetThinkingLevels, pending)
                    .await;
            }
            (
                PendingControl::Models {
                    reply,
                    models,
                    thinking_levels: _,
                },
                ControlResponse::ThinkingLevels(levels),
            ) => {
                let pending = PendingControl::Models {
                    reply,
                    models,
                    thinking_levels: Some(levels),
                };
                let _ = self.write_control(AgentCommand::GetState, pending).await;
            }
            (
                PendingControl::Models {
                    reply,
                    models,
                    thinking_levels,
                },
                ControlResponse::SessionState {
                    model,
                    thinking,
                    session_name: _,
                },
            ) => {
                let _ = reply.send(Ok(ModelsResult {
                    models: models.unwrap_or_default(),
                    thinking_levels: thinking_levels.unwrap_or_default(),
                    current_model: model,
                    thinking,
                }));
            }
            (
                PendingControl::Configure {
                    reply,
                    thinking: Some(level),
                },
                ControlResponse::ModelChanged(_),
            ) => {
                let pending = PendingControl::Configure {
                    reply,
                    thinking: Some(level.clone()),
                };
                let _ = self
                    .write_control(AgentCommand::SetThinking(level), pending)
                    .await;
            }
            (
                PendingControl::Configure { reply, thinking },
                ControlResponse::ModelChanged(_) | ControlResponse::ThinkingChanged,
            ) => {
                let pending = PendingControl::Configure { reply, thinking };
                let _ = self.write_control(AgentCommand::GetState, pending).await;
            }
            (
                PendingControl::Configure { reply, thinking: _ },
                ControlResponse::SessionState {
                    model,
                    thinking,
                    session_name: _,
                },
            ) => {
                // Pi persists the switch in its session, but Demi's launch
                // flags would override it on the next relaunch or attach, so
                // they follow the accepted effective selection.
                match self.d.reg.set_launch_selection(
                    &self.id,
                    model.as_deref(),
                    thinking.as_deref(),
                ) {
                    Ok(()) => self.d.publish_row(&self.id),
                    Err(error) => eprintln!("demid: {}: configure: {error}", self.id),
                }
                let _ = reply.send(Ok(ConfigureResult { model, thinking }));
            }
            (
                PendingControl::Control {
                    reply,
                    action: AgentControl::SessionStats,
                    ..
                },
                ControlResponse::SessionStats(stats),
            ) => {
                let _ = reply.send(Ok(AgentControlResult::SessionStats(Box::new(stats))));
            }
            (
                PendingControl::Control {
                    reply,
                    action: AgentControl::GetSessionName,
                    ..
                },
                ControlResponse::SessionState { session_name, .. },
            ) => {
                let _ = reply.send(Ok(AgentControlResult::SessionName { name: session_name }));
            }
            (
                PendingControl::Control {
                    reply,
                    action: AgentControl::SetSessionName { .. },
                },
                ControlResponse::SessionNamed,
            ) => {
                let pending = PendingControl::Control {
                    reply,
                    action: AgentControl::GetSessionName,
                };
                let _ = self.write_control(AgentCommand::GetState, pending).await;
            }
            (
                PendingControl::Control {
                    reply,
                    action: AgentControl::ExportHtml { .. },
                    ..
                },
                ControlResponse::Exported(path),
            ) => {
                let _ = reply.send(Ok(AgentControlResult::Exported { path }));
            }
            (
                PendingControl::Control {
                    reply,
                    action: AgentControl::CopyAssistantText,
                    ..
                },
                ControlResponse::AssistantText(text),
            ) => {
                let _ = reply.send(Ok(AgentControlResult::AssistantText { text }));
            }
            (pending, _) => fail_control(pending, "unexpected Pi control response".into()),
        }
    }

    fn fail_controls(&mut self, error: &str) {
        for (_, pending) in self.pending_controls.drain() {
            fail_control(pending, error.to_owned());
        }
    }

    /// A normalized adapter outcome, not a Pi wire record. Persist the
    /// terminal reason and stop intent before the settled process is parked.
    fn begin_rate_limit_stop(&mut self) {
        if self.stopping.is_some() {
            return;
        }
        let terminal_lifecycle = Lifecycle::Stopped(StopReason::RateLimited { resets_at: None });
        self.set_lifecycle(terminal_lifecycle.clone());
        self.persist_stop(Some(StopMode::Park));
        self.stopping = Some(Stopping {
            mode: StopMode::Park,
            replies: Vec::new(),
            deadline: Instant::now() + PARK_GRACE,
            escalated: false,
            terminal_lifecycle: Some(terminal_lifecycle),
        });
    }

    /// No turn is running or waiting to start: the next prompt starts one.
    fn settled(&self) -> bool {
        self.status.is_settled()
            && !self.awaiting_input
            && self
                .codec
                .as_ref()
                .is_none_or(|c| !c.has_open_requests() && !c.is_busy())
            && !self.pending_controls.values().any(|p| {
                matches!(
                    p,
                    PendingControl::Prompt { .. } | PendingControl::SendPreflight { .. }
                )
            })
    }

    /// Prepends Demi's stale-update note to a prompt that starts a turn.
    /// Slash commands keep their text; the note waits for a plain prompt.
    /// Only a prompt that starts a turn carries it: a steer or follow-up
    /// into a running turn leaves it held.
    fn with_stale_note(&mut self, text: String) -> String {
        let fresh_launch =
            self.status == RunStatus::Starting && self.codec.as_ref().is_none_or(|c| !c.is_busy());
        if text.trim_start().starts_with('/') || !(self.settled() || fresh_launch) {
            return text;
        }
        match self.stale_note.take() {
            Some(note) => format!("{note}\n\n{text}"),
            None => text,
        }
    }

    /// Before a new turn (M3-02): if the agent's own Demi workspace is stale
    /// because its commit was rewritten elsewhere, run `jj workspace
    /// update-stale` there. Only for a Demi-owned workspace no other agent
    /// uses; never mid-turn (callers start a turn right after). A failed
    /// update refuses the turn.
    async fn refresh_stale_workspace(&mut self) -> Result<()> {
        let rec = self.record()?;
        let Some(workspace_id) = rec.workspace_id else {
            return Ok(());
        };
        let Some(ws) = self.d.reg.workspace(&workspace_id)? else {
            return Ok(());
        };
        if !ws.owned
            || !ws.state.is_active()
            || !self
                .d
                .workspace_users(&ws, Some(&self.id), false)?
                .is_empty()
        {
            return Ok(());
        }
        let notice_cleared = self.d.reg.set_workspace_notice(&workspace_id, None);
        // One stale update per repository at a time, so the heads it compares
        // before and after are its own.
        let _repo_lock = self.d.repo_lock(&ws.path).await;
        let (jj, path) = (self.d.cfg.jj.clone(), ws.path.clone());
        let stale = tokio::task::spawn_blocking(move || jj.stale_since(&path))
            .await
            .map_err(ctx("jj"))?
            .map_err(|e| format!("workspace {}: {e}", ws.jj_name))?;
        let Some(stale_op) = stale else {
            if self.d.reg.set_workspace_stale(&workspace_id, false) | notice_cleared {
                self.d.publish_row(&self.id);
            }
            return Ok(());
        };
        self.d.mark_workspace_stale(&workspace_id);
        let (jj, path, name) = (self.d.cfg.jj.clone(), ws.path.clone(), ws.jj_name.clone());
        let kept = tokio::task::spawn_blocking(move || jj.update_stale(&path, &name, &stale_op))
            .await
            .map_err(ctx("jj"))?
            .map_err(|e| {
                format!(
                    "workspace {} is stale (its commit was rewritten outside it) and `jj workspace update-stale` failed, so the turn was not started: {e}",
                    ws.jj_name
                )
            })?;
        drop(_repo_lock);
        self.d.reg.set_workspace_stale(&workspace_id, false);
        if let Some(kept) = kept {
            let files = kept.paths.join(", ");
            let restore = kept.restore_command();
            eprintln!(
                "demid: {}: updated stale workspace {}; unsaved edits kept in {} ({files})",
                self.id, ws.jj_name, kept.commit
            );
            self.d.reg.set_workspace_notice(
                &workspace_id,
                Some(format!(
                    "unsaved edits kept in commit {} ({files}): the workspace was stale and has been updated; the agent was asked to run `{restore}` (whole files: check any you already landed) and then `jj abandon {}`",
                    kept.commit, kept.commit
                )),
            );
            self.stale_note = Some(format!(
                "[Demi] Your workspace was stale (its commit was rewritten outside this workspace) and has been updated. Edits you made that weren't recorded yet ({files}) were saved in commit {}. Before continuing, bring back exactly those files with `{restore}`. It restores whole files: if one of them was already taken from your workspace (it may be in your parent commits now) or you changed it again since, check the result with `jj diff` and merge by hand. Then run `jj abandon {}` so the saved commit doesn't linger.",
                kept.commit, kept.commit
            ));
        }
        self.snapshot_diffstat().await;
        self.d.publish_row(&self.id);
        Ok(())
    }

    /// Snapshot the settled working copy and persist the tree's diffstat.
    async fn snapshot_diffstat(&mut self) {
        let Ok(rec) = self.record() else {
            return;
        };
        let Some(workspace_id) = rec.workspace_id else {
            return;
        };
        let Ok(Some(workspace)) = self.d.reg.workspace(&workspace_id) else {
            return;
        };
        let Some(base_commit) = workspace.base_commit else {
            return;
        };
        let (jj, path) = (self.d.cfg.jj.clone(), workspace.path);
        let stat = tokio::task::spawn_blocking(move || jj.diffstat(&path, &base_commit)).await;
        match stat {
            Ok(Ok(stat)) => {
                self.d.reg.set_workspace_stale(&workspace_id, false);
                if let Err(e) = self.d.reg.set_workspace_diffstat(&workspace_id, &stat) {
                    eprintln!("demid: {}: workspace diffstat: {e}", self.id);
                } else {
                    self.d.publish_row(&self.id);
                }
            }
            Ok(Err(e)) if e.is_stale() => self.d.mark_workspace_stale(&workspace_id),
            Ok(Err(e)) => eprintln!("demid: {}: workspace diffstat: {e}", self.id),
            Err(e) => eprintln!("demid: {}: workspace diffstat task: {e}", self.id),
        }
    }

    /// Follow-up actions once a live record is in.
    async fn after_record(&mut self) {
        if std::mem::take(&mut self.want_stats) {
            self.stats_at = Some(Instant::now());
            let _ = self.write_cmd(AgentCommand::GetStats).await;
        }
        let settled =
            self.status.is_settled() && self.codec.as_ref().is_some_and(|c| !c.has_open_requests());
        if settled && std::mem::take(&mut self.want_diffstat) {
            self.snapshot_diffstat().await;
        }
        if settled
            && let Some(s) = self.stopping.as_mut()
            && s.mode == StopMode::Park
            && !s.escalated
        {
            s.escalated = true;
            s.deadline = Instant::now() + PARK_GRACE;
            self.close_stdin().await;
        }
    }

    /// The cursor for events that follow the last record's own events.
    fn next_cursor(&self) -> Cursor {
        match self.cursor {
            Some(c) if c.launch == self.launch && c.seq == self.last_seq => Cursor {
                idx: c.idx + 1,
                ..c
            },
            _ => Cursor {
                launch: self.launch,
                seq: self.last_seq,
                idx: 0,
            },
        }
    }

    fn emit(&mut self, cursor: Cursor, at: Timestamp, event: AgentEvent, mode: EmitMode) {
        let live = matches!(mode, EmitMode::Live);
        let publish = !matches!(mode, EmitMode::Replay);
        let reg = &self.d.reg;
        let previous_status = self.status;
        let mut row = false;
        let r = match &event {
            AgentEvent::Update(u) => {
                self.transcript.apply(at, u);
                Ok(())
            }
            AgentEvent::Status { status, .. } => {
                if live && status.is_settled() && self.status != *status {
                    self.want_stats = true;
                    self.want_diffstat = true;
                }
                if matches!(
                    status,
                    RunStatus::Thinking
                        | RunStatus::Tool
                        | RunStatus::Compacting
                        | RunStatus::Retrying
                ) {
                    self.notification_prompts.clear();
                }
                self.status = *status;
                row = true;
                let r = reg.set_status(&self.id, *status);
                // A worker leaving its turn frees its capacity slot (§11).
                if live && previous_status != *status && !status.is_starting_or_mid_turn() {
                    self.d.drain_queue();
                }
                r
            }
            AgentEvent::Usage(u) => {
                row = true;
                reg.set_usage(&self.id, u)
            }
            AgentEvent::InteractionOpen(req) => {
                row = true;
                reg.open_request(req, self.launch)
            }
            AgentEvent::InteractionClose {
                request_id,
                outcome,
            } => {
                row = true;
                reg.close_request(request_id, *outcome)
            }
            _ => Ok(()),
        };
        if let Err(e) = r {
            eprintln!("demid: {}: {e}", self.id);
        }
        if live && publish {
            self.d
                .notifications
                .observe(&self.d, &self.id, previous_status, &event);
        }
        if live && publish {
            self.d.push.observe(&self.d, &self.id, &event);
            // Error notices need no row update; statuses and requests are
            // checked by publish_row below. No per-token tree scans.
            if matches!(&event, AgentEvent::Update(demi_protocol::acp::SessionUpdate::Notice(notice))
                if notice.severity == demi_protocol::acp::NoticeSeverity::Error)
            {
                self.d.push.check(&self.d, std::time::Instant::now());
            }
        }
        self.cursor = Some(cursor);
        let env = EventEnvelope {
            agent_id: self.id.clone(),
            cursor,
            at,
            event,
        };
        if publish {
            self.ring.lock().unwrap().push(env.clone());
            let _ = self.d.bus.send(Notification::Event(env));
        }
        if row {
            if publish {
                self.d.publish_row(&self.id);
            } else {
                self.d.publish_replayed_row(&self.id);
            }
        }
    }

    /// The harness is gone: close what it left open.
    fn finish_launch(&mut self) {
        self.notification_prompts.clear();
        // Clean exit or lost shim alike: the process's extension UI and
        // queue went with it.
        if self.d.reg.end_live_process(&self.id) {
            self.d.publish_row(&self.id);
        }
        self.delivery_receipts.clear();
        for (_, receipt) in self.answer_receipts.drain() {
            let _ = receipt
                .reply
                .send(Err("agent exited before answer receipt".into()));
        }
        for r in self.clearing.drain(..).filter_map(|c| c.reply) {
            let _ = r.send(Ok(Vec::new()));
        }
        if let Some(mut codec) = self.codec.take() {
            let at = self.last_at.unwrap_or_else(now);
            for e in codec.finish() {
                let cursor = self.next_cursor();
                self.emit(cursor, at, e, EmitMode::SyntheticClose);
            }
        }
    }

    /// Finished launches retain neither transcript data nor replay-ring data;
    /// a subscriber behind the last event replays from the logs.
    fn release_history(&mut self) {
        self.transcript = Transcript::default();
        *self.ring.lock().unwrap() = Ring::starting_after(self.cursor);
    }

    async fn exited(&mut self, info: serde_json::Value) {
        let before = self.status;
        self.finish_launch();
        if let Err(e) = self.d.reg.set_launch_exit(&self.id, self.launch, &info) {
            eprintln!("demid: {}: {e}", self.id);
        }
        if self.req(ShimRequest::AckExit, None).await {
            // The shim exits on the ack. Wait for it to release the session
            // lock, so an immediate resume or send never finds the old writer.
            let dir = self.d.cfg.paths.agent_dir(&self.id);
            let deadline = Instant::now() + SHIM_EXIT_GRACE;
            while shim::alive(&dir) && Instant::now() < deadline {
                tokio::time::sleep(SHIM_EXIT_POLL_INTERVAL).await;
            }
        }
        self.conn = None;
        self.pending.clear();
        self.fail_controls(PI_EXITED_BEFORE_REPLY);
        self.persist_stop(None);
        self.status = RunStatus::Idle;
        let _ = self.d.reg.set_status(&self.id, RunStatus::Idle);
        let lifecycle = match self.stopping.take() {
            Some(s) => {
                let terminal_lifecycle = s.terminal_lifecycle();
                for r in s.replies {
                    let _ = r.send(Ok(()));
                }
                terminal_lifecycle
            }
            None => {
                let receipt = serde_json::from_value::<ExitReceipt>(info.clone()).ok();
                self.ended(receipt.as_ref(), before)
            }
        };
        self.set_lifecycle(lifecycle);
        self.release_history();
        self.snapshot_diffstat().await;
    }

    /// An unrequested end: `exited` when clean, else `interrupted` with why.
    fn ended(&mut self, exit: Option<&ExitReceipt>, before: RunStatus) -> Lifecycle {
        let dir = self.d.cfg.paths.agent_dir(&self.id);
        match crate::daemon::crash_reason(&dir, self.launch, exit) {
            None => Lifecycle::Exited,
            reason => {
                let _ = self
                    .d
                    .reg
                    .set_last_status_before_interrupt(&self.id, Some(before));
                Lifecycle::Interrupted { reason }
            }
        }
    }

    /// The connection dropped without an exit event. A shim that still
    /// holds its lock evicted us for another client: reconnect. A dead shim
    /// means the agent was interrupted.
    async fn lost(&mut self) {
        self.idle_since = None;
        self.conn = None;
        self.pending.clear();
        for (_, receipt) in self.answer_receipts.drain() {
            let _ = receipt
                .reply
                .send(Err("shim disconnected before answer receipt".into()));
        }
        let agent_dir = self.d.cfg.paths.agent_dir(&self.id);
        let sock = self.d.cfg.paths.shim_sock(&self.id);
        let end = Instant::now() + RECONNECT;
        while shim::alive(&agent_dir) {
            if let Ok(mut c) = ShimConn::connect(&sock).await
                && c.request(ShimRequest::Read {
                    from: self.last_seq + 1,
                })
                .await
                .is_ok()
            {
                self.conn = Some(c);
                self.pending.push_back(None);
                return;
            }
            if Instant::now() >= end {
                // Never mark a live harness interrupted: a resume would
                // start a second one on the same session.
                eprintln!("demid: {}: shim alive but unreachable", self.id);
                return;
            }
            tokio::time::sleep(RECONNECT_RETRY_INTERVAL).await;
        }
        // The shim is gone. Take in whatever it logged that we hadn't read.
        let log = agent_dir.join(demi_shim::paths::events_log(self.launch));
        let rest: Vec<Record> =
            tokio::task::block_in_place(|| shim::read_log(&log, self.last_seq)).unwrap_or_default();
        for r in rest {
            self.on_record(r).await;
        }
        let exit_file = agent_dir.join(demi_shim::paths::exit_json(self.launch));
        let exit = shim::read_exit(&exit_file);
        let had_exit = exit.is_some();
        if let Some(info) = &exit {
            let _ = self
                .d
                .reg
                .set_launch_exit(&self.id, self.launch, &info.to_value());
        }
        let before = self.status;
        self.persist_stop(None);
        self.finish_launch();
        let stopping = self.stopping.take();
        let lifecycle = match (had_exit, stopping.as_ref()) {
            (true, Some(s)) => s.terminal_lifecycle(),
            _ => self.ended(exit.as_ref(), before),
        };
        self.set_lifecycle(lifecycle);
        self.fail_controls(PI_EXITED_BEFORE_REPLY);
        for r in stopping.into_iter().flat_map(|s| s.replies) {
            let _ = r.send(Ok(()));
        }
        self.release_history();
    }
}
