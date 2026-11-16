//! One task per agent (DESIGN §4). It owns the current launch's codec and
//! shim connection, decodes every log record (both directions) into events,
//! folds them into the transcript and registry, and publishes them.
//!
//! All state comes from the shim log. After a daemon restart the actor
//! replays only the current live launch from seq 1; registry writes
//! are idempotent and side actions (stats requests, closing stdin) only
//! happen for records past the persisted `last_seq`.

mod control;
mod idle_park;
mod launch;
mod lease;
mod log;
mod ring;
mod send;
#[cfg(test)]
#[path = "agent_send_tests.rs"]
mod send_tests;
mod stale;
mod stop;

use control::PendingControl;
#[cfg(test)]
use control::fail_control;
pub use ring::Ring;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::admission::{LaunchIntent, Prompt};
use crate::attach::{self, Lease};
use crate::history::Live;
use demi_adapters::command::AgentCommand;
use demi_adapters::driver::{ControlResponse, Driver, Idle, Output};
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
const DIRECTOR_ATTACH_REFUSAL: &str =
    "director has an active attach lease; return it to Demi before replacing its session";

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
        receipts: Receipts::default(),
        want_stats: false,
        stats_at: None,
        tick_for: None,
        attach: AttachState::default(),
        awaiting_input: false,
        checking_idle: false,
        probe_state: false,
        idle_since: None,
        removed: false,
        want_diffstat: false,
        stale_note: None,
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

/// In-memory callers waiting for shim or harness receipts. These have
/// different completion boundaries: process exit, connection loss and control
/// failure must not be collapsed into one blanket reset.
#[derive(Default)]
struct Receipts {
    delivery_receipts: HashMap<String, oneshot::Sender<Result<()>>>,
    /// A successful shim write is the answer receipt; persist the state only
    /// when that correlated write is accepted.
    answer_receipts: HashMap<String, AnswerReceipt>,
    /// One entry per shim request awaiting its reply, in order: the native
    /// id for an answer's write, so a refused write un-answers it.
    pending: VecDeque<Option<String>>,
    /// One entry per interrupt written, awaiting its cleared queue; `None`
    /// for interrupts no client waits on (park, forced attach).
    clearing: VecDeque<Clearing>,
    /// RPC ids awaiting one of the control/prompt replies. Kept out of the
    /// persisted event stream; after a daemon restart no caller is waiting.
    pending_controls: HashMap<String, PendingControl>,
}

impl Receipts {
    /// Reset process-owned waiters once the harness is gone. Shim reply tags
    /// and controls stay live until their separate caller-owned cleanup phase
    /// (a normal exit still writes AckExit after this reset).
    fn reset(&mut self) {
        self.delivery_receipts.clear();
        for (_, receipt) in self.answer_receipts.drain() {
            let _ = receipt
                .reply
                .send(Err("agent exited before answer receipt".into()));
        }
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
    attach_replies: Vec<oneshot::Sender<Result<AttachResult>>>,
    attach_closed: bool,
    awaiting_hydrate: bool,
}

struct Actor {
    notification_busy: Arc<AtomicBool>,
    notification_restored: Arc<AtomicBool>,
    // A started receipt may precede agent_start while the public row is Idle
    // (Q46). Keep only notification intent until a run event/settlement, or a
    // handled/refused receipt; never change admission or public run status.
    notification_prompts: HashSet<String>,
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
    commands: Option<Vec<CommandInfo>>,
}

fn reply_error<T>(reply: oneshot::Sender<Result<T>>, error: impl Into<String>) {
    // The caller may have gone away; refusal must still consume the sender.
    let _ = reply.send(Err(error.into()));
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
            reply: Some(reply),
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

    #[test]
    fn pending_send_preflight_without_reply_is_valid() {
        fail_control(
            PendingControl::SendPreflight {
                text: "/attach-only".into(),
                mode: SendMode::FollowUp,
                origin: Origin::Demi,
                disposition: Disposition::Sent,
                reply: None,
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
                    || !self.receipts.pending.is_empty()
                    || self.awaiting_input
                    || self.attach.awaiting_hydrate
                    || !self.receipts.delivery_receipts.is_empty()
                    || !self.receipts.answer_receipts.is_empty()
                    || !self.receipts.pending_controls.is_empty()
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
        let Some(c) = c.refuse_during_attach(
            self.attach.lease.as_ref(),
            self.attach.attach_closed,
            || self.d.cfg.harness.builtin_commands(),
        ) else {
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
                    .attach
                    .lease
                    .as_ref()
                    .is_some_and(|l| l.status.lease_id == lease_id);
                if ours
                    && self
                        .attach
                        .lease
                        .as_ref()
                        .is_some_and(|l| l.status.state == LeaseState::Attached)
                {
                    self.attach_poll().await;
                }
                let r = match &self.attach.lease {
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
                Ok(()) => self.receipts.clearing.push_back(Clearing {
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
                            self.receipts
                                .answer_receipts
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
}
