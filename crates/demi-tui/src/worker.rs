//! One in-flight command on the command transport and bounded mailboxes. The
//! push stream, host actions, and input receipt waits have their own transports.
//! The UI never joins these threads: an unresponsive host must not trap
//! terminal cleanup.
use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc::{self, Receiver, Sender, SyncSender},
};

use demi_protocol::agent::Lifecycle;
use demi_protocol::artifact::{ArtifactListResult, ArtifactUnpublishResult};
use demi_protocol::authority::{AuthorityFence, ProjectAuthorityResult, TransferReceipt};
use demi_protocol::chat::{
    ChatState, ChatStateParams, SetChatBlockSeenParams, SetChatPresentationParams,
};
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlResult, CompactResult, ConfigureResult, ModelsResult,
};
use demi_protocol::conversation::{FreshParams, FreshResult};
use demi_protocol::daemon::{InterruptResult, Notification, ResumeResult, SpawnResult, StopMode};
use demi_protocol::history::{RemoveResult, TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, RequestId};
use demi_protocol::interaction::InteractionResponse;
use demi_protocol::project::{
    AckUpdatesParams, HandoffReplyParams, HandoffTarget, ProjectCreateParams,
    ProjectCreateStatusParams, ProjectCreated, ProjectRecoverHeldParams,
};

use crate::app::UnpublishPlan;
use crate::app::{
    ActionJob, ActionOutput, BoardRead, BoardReadResult, DeskRead, DeskReadResult, DeskWrite,
    DeskWriteResult, ForegroundAction, Host, HostAction, OperationError, OperationResult,
    PickerKind, PreparedAction, ReadAuthority, ReceiptTransport, RemoveChoice, ResumePlan,
    Snapshot, Submission, Subscription, TransferCommand, TreeJob, TreeOperation, TreeReceipt,
};
use crate::files::{Page, SearchCache, SearchSpec};

/// Notifications buffered between the stream reader and the UI. A UI this
/// far behind stops reading; demid then reports it lagged.
const FEED: usize = 1024;

pub(crate) struct ChatStateRequest {
    pub visit: u64,
    pub params: ChatStateParams,
}

pub(crate) enum Work {
    Subscribe(BTreeMap<AgentId, Cursor>),
    Snapshot,
    ProjectAuthority(ReadAuthority),
    ProjectCreate(ProjectCreateParams),
    ReplyHandoff(HandoffReplyParams),
    DismissHandoff(HandoffTarget),
    ProjectTransfer {
        lead: AgentId,
        operation_id: String,
        command: TransferCommand,
    },
    DirectorCreate {
        name: String,
        repo_keys: Vec<String>,
    },
    DirectorFresh {
        params: FreshParams,
        revision: u64,
    },
    DirectorRepos(u64),
    ArtifactsList(u64),
    ArtifactUnpublish(Box<UnpublishPlan>),
    BoardRead {
        generation: u64,
        request: BoardRead,
    },
    DeskRead(DeskRead),
    DeskWrite(DeskWrite),
    CatchUp(AckUpdatesParams),
    ChatState(ChatStateRequest),
    SetChatBlockSeen(SetChatBlockSeenParams),
    SetChatPresentation(SetChatPresentationParams),
    Hydrate {
        id: AgentId,
        visit: u64,
        before: Option<TranscriptPosition>,
    },
    Send(Submission),
    Interrupt {
        id: AgentId,
        conversation_generation: u32,
    },
    Tree(TreeJob),
    /// Take the agent's queued messages back without interrupting it.
    Dequeue(AgentId),
    RecoverHeld(ProjectRecoverHeldParams),
    /// `before`: the lifecycle the UI showed, to tell a no-op stop apart.
    Stop {
        id: AgentId,
        mode: StopMode,
        before: Option<Lifecycle>,
        conversation_generation: u32,
    },
    /// Exact owner Resume; tree operations use their own unrepaired lane.
    Resume(Box<ResumePlan>),
    /// Remove a stopped agent, doing `choice` with its workspace.
    Remove {
        id: AgentId,
        choice: RemoveChoice,
    },
    Respond {
        agent: AgentId,
        id: RequestId,
        response: InteractionResponse,
        revision: u64,
        authority: Option<AuthorityFence>,
    },
    Commands(AgentId),
    OpenPanel {
        generation: u64,
        id: AgentId,
        invocation: String,
    },
    Panel {
        generation: u64,
        call: demi_protocol::panel::PanelCall,
    },
    Compact {
        id: AgentId,
        instructions: Option<String>,
        revision: u64,
    },
    Configure {
        id: AgentId,
        conversation_generation: u32,
        model: Option<String>,
        thinking: Option<String>,
        revision: Option<u64>,
    },
    /// `cycle`: apply the next thinking level instead of opening a picker.
    Models {
        id: AgentId,
        kind: PickerKind,
        revision: Option<u64>,
        cycle: bool,
    },
    Control {
        id: AgentId,
        action: AgentControl,
        revision: u64,
        conversation_generation: Option<u32>,
    },
    Action(HostAction),
}

pub(crate) enum Completion {
    Subscribed(Result<Box<dyn Subscription>, String>),
    Snapshot(Result<Snapshot, String>),
    ProjectAuthority(ReadAuthority, Result<Box<ProjectAuthorityResult>, String>),
    DirectorRepos(
        u64,
        Result<Vec<demi_protocol::daemon::DirectorRepo>, String>,
    ),
    DirectorFresh {
        params: FreshParams,
        revision: u64,
        result: OperationResult<FreshResult>,
    },
    DirectorCreated {
        requested_name: String,
        requested_repo_keys: Vec<String>,
        result: OperationResult<SpawnResult>,
    },
    ArtifactsListed(u64, Result<ArtifactListResult, String>),
    ArtifactUnpublished(Box<UnpublishPlan>, OperationResult<ArtifactUnpublishResult>),
    BoardRead {
        generation: u64,
        request: BoardRead,
        result: Result<BoardReadResult, String>,
    },
    DeskRead(DeskRead, Result<DeskReadResult, String>),
    DeskWrite(DeskWrite, OperationResult<DeskWriteResult>),
    CaughtUp(AckUpdatesParams, OperationResult<DeskWriteResult>),
    ChatState {
        request: ChatStateRequest,
        result: Result<ChatState, String>,
    },
    SetChatBlockSeen {
        params: SetChatBlockSeenParams,
        result: OperationResult<()>,
    },
    SetChatPresentation {
        params: SetChatPresentationParams,
        result: OperationResult<()>,
    },
    Hydrated {
        id: AgentId,
        visit: u64,
        before: Option<TranscriptPosition>,
        result: Result<TranscriptPage, String>,
    },
    /// The agent and texts taken back from its queue without interrupting it.
    Dequeued {
        id: AgentId,
        result: OperationResult<InterruptResult>,
    },
    RecoveredHeld {
        params: ProjectRecoverHeldParams,
        result: OperationResult<InterruptResult>,
    },
    /// The agent and texts the interrupt cleared from its queue.
    Interrupted {
        id: AgentId,
        result: OperationResult<InterruptResult>,
    },
    Responded {
        agent: AgentId,
        id: RequestId,
        revision: u64,
        result: OperationResult<()>,
    },
    /// The agent's lifecycle after the stop.
    Stopped {
        id: AgentId,
        mode: StopMode,
        before: Option<Lifecycle>,
        result: OperationResult<Lifecycle>,
    },
    Resumed(Box<ResumePlan>, OperationResult<ResumeResult>),
    Removed {
        id: AgentId,
        choice: RemoveChoice,
        result: OperationResult<RemoveResult>,
    },
    Commands {
        id: AgentId,
        result: Result<Vec<AgentCommand>, String>,
    },
    Panel {
        generation: u64,

        disconnect: Option<Box<dyn FnOnce() + Send>>,
        result: Result<demi_protocol::panel::PanelReply, String>,
    },
    Configured {
        id: AgentId,
        result: OperationResult<ConfigureResult>,
    },
    Models {
        id: AgentId,
        kind: PickerKind,
        revision: Option<u64>,
        cycle: bool,
        result: Result<ModelsResult, String>,
    },
    Controlled {
        id: AgentId,
        action: AgentControl,
        result: OperationResult<AgentControlResult>,
    },
    Action(Result<Box<dyn ActionJob>, String>),
}

/// Local to one App, independent of draft revisions (which a retry can reuse).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReceiptId(pub(crate) u64);

pub(crate) enum Receipt {
    Handoff {
        key: ReceiptId,
        result: OperationResult<Option<demi_protocol::daemon::Disposition>>,
    },
    ProjectCreated {
        key: ProjectCreateStatusParams,
        result: OperationResult<ProjectCreated>,
    },
    ProjectTransfer {
        lead: AgentId,
        operation_id: String,
        result: OperationResult<TransferReceipt>,
    },
    Sent {
        key: ReceiptId,
        id: AgentId,
        result: OperationResult<demi_protocol::daemon::Disposition>,
    },
    Compacted {
        key: ReceiptId,
        id: AgentId,
        generation: Option<u32>,
        result: OperationResult<CompactResult>,
    },
    TreeTarget {
        batch: ReceiptId,
        id: AgentId,
        result: OperationResult<TreeReceipt>,
    },
}

pub(crate) enum ActionEvent {
    /// Run this with the terminal suspended and send back its result.
    Ready(ForegroundAction, Sender<Result<(), String>>),
    Done(OperationResult<ActionOutput>),
}

pub(crate) struct Worker {
    pub(crate) commands: SyncSender<Work>,
    pub(crate) replies: Receiver<Completion>,
    pub(crate) receipts: Receiver<Receipt>,
    finished: SyncSender<Receipt>,
    receipt_transport: Arc<dyn ReceiptTransport>,
}

/// Start a detached thread: terminal cleanup must never wait for a host.
fn spawn_named(
    name: &str,
    purpose: &str,
    run: impl FnOnce() + Send + 'static,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(run)
        .map(|_| ())
        .map_err(|e| format!("start {purpose}: {e}"))
}

/// Report a lost receipt using the same completion as the call itself. The
/// command worker retires after a panic instead of reusing the failed Host.
fn run_operation<T>(
    failed: &mut bool,
    call: impl FnOnce() -> OperationResult<T>,
) -> OperationResult<T> {
    if *failed {
        return Err(OperationError::NotAttempted("Host worker stopped".into()));
    }
    catch_unwind(AssertUnwindSafe(call)).unwrap_or_else(|_| {
        *failed = true;
        Err(OperationError::Unconfirmed(
            "Host operation ended without a receipt".into(),
        ))
    })
}

impl Worker {
    pub(crate) fn import_transport(&self) -> Arc<dyn ReceiptTransport> {
        self.receipt_transport.clone()
    }

    pub(crate) fn start(mut host: impl Host + Send + 'static) -> Result<Self, String> {
        let (commands, rx) = mpsc::sync_channel(1);
        let (tx, replies) = mpsc::sync_channel(1);
        let receipt_transport = Arc::new(host.receipt_transport());
        let (finished, receipts) = mpsc::sync_channel(1);
        spawn_named("demi-host", "host worker", move || {
            let mut failed = false;
            while let Ok(work) = rx.recv() {
                let reply = match work {
                    Work::Subscribe(since) => Completion::Subscribed(host.subscribe(since)),
                    Work::Snapshot => Completion::Snapshot(host.snapshot()),
                    Work::DirectorFresh { params, revision } => Completion::DirectorFresh {
                        result: run_operation(&mut failed, || host.director_fresh(params.clone())),
                        params,
                        revision,
                    },
                    Work::ProjectAuthority(request) => {
                        let result = host.project_authority(request.params.clone()).map(Box::new);
                        Completion::ProjectAuthority(request, result)
                    }
                    Work::DirectorCreate { name, repo_keys } => Completion::DirectorCreated {
                        requested_name: name.clone(),
                        requested_repo_keys: repo_keys.clone(),
                        result: run_operation(&mut failed, || {
                            host.director_create(name, repo_keys)
                        }),
                    },
                    Work::DirectorRepos(generation) => {
                        Completion::DirectorRepos(generation, host.director_repos())
                    }
                    Work::ArtifactsList(generation) => {
                        Completion::ArtifactsListed(generation, host.artifacts_list())
                    }
                    Work::ArtifactUnpublish(plan) => {
                        let result = run_operation(&mut failed, || {
                            host.artifact_unpublish(plan.params.clone())
                        });
                        Completion::ArtifactUnpublished(plan, result)
                    }
                    Work::BoardRead {
                        generation,
                        request,
                    } => Completion::BoardRead {
                        generation,
                        result: host.board_read(request.clone()),
                        request,
                    },
                    Work::DeskRead(request) => {
                        let result = host.desk_read(request.clone());
                        Completion::DeskRead(request, result)
                    }
                    Work::CatchUp(params) => {
                        let result = run_operation(&mut failed, || {
                            host.desk_write(DeskWrite::Acknowledge(params.clone()))
                        });
                        Completion::CaughtUp(params, result)
                    }
                    Work::DeskWrite(request) => {
                        let result =
                            run_operation(&mut failed, || host.desk_write(request.clone()));
                        Completion::DeskWrite(request, result)
                    }
                    Work::ChatState(request) => Completion::ChatState {
                        result: host.chat_state(request.params.clone()),
                        request,
                    },
                    Work::SetChatBlockSeen(params) => Completion::SetChatBlockSeen {
                        result: run_operation(&mut failed, || {
                            host.set_chat_block_seen(params.clone())
                        }),
                        params,
                    },
                    Work::SetChatPresentation(params) => Completion::SetChatPresentation {
                        result: run_operation(&mut failed, || {
                            host.set_chat_presentation(params.clone())
                        }),
                        params,
                    },
                    Work::Hydrate { id, visit, before } => {
                        let result = host.transcript(&id, before);
                        Completion::Hydrated {
                            id,
                            visit,
                            before,
                            result,
                        }
                    }
                    Work::Send(_)
                    | Work::Compact { .. }
                    | Work::Tree(_)
                    | Work::ProjectTransfer { .. }
                    | Work::ReplyHandoff(_)
                    | Work::DismissHandoff(_)
                    | Work::ProjectCreate(_) => {
                        unreachable!("receipt work does not enter the command mailbox")
                    }
                    Work::Interrupt {
                        id,
                        conversation_generation,
                    } => Completion::Interrupted {
                        result: run_operation(&mut failed, || {
                            host.interrupt(&id, conversation_generation)
                        }),
                        id,
                    },
                    Work::Dequeue(id) => Completion::Dequeued {
                        result: run_operation(&mut failed, || host.dequeue(&id)),
                        id,
                    },
                    Work::RecoverHeld(params) => Completion::RecoveredHeld {
                        result: run_operation(&mut failed, || host.recover_held(params.clone())),
                        params,
                    },
                    Work::Stop {
                        id,
                        mode,
                        before,
                        conversation_generation,
                    } => Completion::Stopped {
                        result: run_operation(&mut failed, || {
                            host.stop(&id, mode, conversation_generation)
                        }),
                        id,
                        mode,
                        before,
                    },
                    Work::Resume(plan) => {
                        let result = run_operation(&mut failed, || {
                            host.resume(plan.id(), true, plan.writer_review.clone())
                        });
                        Completion::Resumed(plan, result)
                    }
                    Work::Remove { id, choice } => Completion::Removed {
                        result: run_operation(&mut failed, || host.remove(&id, choice.workspace())),
                        id,
                        choice,
                    },
                    Work::Respond {
                        agent,
                        id,
                        response,
                        revision,
                        authority,
                    } => {
                        let result = run_operation(&mut failed, || {
                            host.respond_with_authority(&id, response, authority)
                        });
                        Completion::Responded {
                            agent,
                            id,
                            revision,
                            result,
                        }
                    }
                    Work::OpenPanel {
                        generation,
                        id,
                        invocation,
                    } => Completion::Panel {
                        generation,

                        result: host.open_panel(&id, &invocation),
                        disconnect: host.panel_disconnect(),
                    },
                    Work::Panel { generation, call } => {
                        let opening = matches!(call.op, demi_protocol::panel::PanelOp::Open { .. });
                        let result = host.panel(call);
                        Completion::Panel {
                            generation,
                            disconnect: opening.then(|| host.panel_disconnect()).flatten(),
                            result,
                        }
                    }
                    Work::Commands(id) => Completion::Commands {
                        result: host.commands(&id),
                        id,
                    },
                    Work::Configure {
                        id,
                        conversation_generation,
                        model,
                        thinking,
                        ..
                    } => Completion::Configured {
                        result: run_operation(&mut failed, || {
                            host.configure(&id, model, thinking, Some(conversation_generation))
                        }),
                        id,
                    },
                    Work::Models {
                        id,
                        kind,
                        revision,
                        cycle,
                    } => Completion::Models {
                        result: match kind {
                            PickerKind::Model => host.scoped_models(&id),
                            PickerKind::Thinking => host.models(&id),
                        },
                        id,
                        kind,
                        revision,
                        cycle,
                    },
                    Work::Control {
                        id,
                        action,
                        conversation_generation,
                        ..
                    } => Completion::Controlled {
                        result: run_operation(&mut failed, || {
                            host.control(&id, action.clone(), conversation_generation)
                        }),
                        id,
                        action,
                    },
                    Work::Action(action) => Completion::Action(host.action(action)),
                };
                if failed {
                    // Close admission before delivering the last reply,
                    // which frees the UI to send the next command.
                    drop(rx);
                    let _ = tx.send(reply);
                    return;
                }
                if tx.send(reply).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self {
            commands,
            replies,
            receipts,
            finished,
            receipt_transport,
        })
    }

    /// Dispatch once; only failure to spawn is reported synchronously. The UI
    /// owns the admission slots, not an unbounded queue of receipt work.
    pub(crate) fn spawn_receipt<T>(
        &self,
        call: impl FnOnce(&dyn ReceiptTransport) -> OperationResult<T> + Send + 'static,
        reply: impl FnOnce(OperationResult<T>) -> Receipt + Clone + Send + 'static,
    ) -> Option<Receipt> {
        let complete = reply.clone();
        let transport = Arc::clone(&self.receipt_transport);
        let finished = self.finished.clone();
        spawn_named("demi-receipt", "receipt worker", move || {
            let result = run_operation(&mut false, || call(transport.as_ref()));
            let _ = finished.send(complete(result));
        })
        .err()
        .map(|error| reply(Err(OperationError::NotAttempted(error))))
    }

    /// Resume keeps the CLI's admission order. Interrupt and Compact use
    /// bounded parallel receipt lanes outside the command worker. Live idle
    /// sessions are not bounded by max_running, so don't spawn a thread per ID.
    pub(crate) fn spawn_tree(
        &self,
        batch: ReceiptId,
        operation: TreeOperation,
        targets: Vec<(AgentId, u32)>,
    ) -> Vec<Receipt> {
        let lanes = match operation {
            TreeOperation::Resume => 1,
            TreeOperation::Interrupt
            | TreeOperation::Compact
            | TreeOperation::Park
            | TreeOperation::Unpark => 8,
        };
        let count = lanes.min(targets.len());
        let targets = Arc::new(Mutex::new(VecDeque::from(targets)));
        let mut started = false;
        let mut error = String::new();
        for _ in 0..count {
            let transport = Arc::clone(&self.receipt_transport);
            let finished = self.finished.clone();
            let targets = Arc::clone(&targets);
            match spawn_named("demi-tree", "Tree receipt worker", move || {
                loop {
                    let Some((id, generation)) = targets.lock().unwrap().pop_front() else {
                        break;
                    };
                    // Each target gets a fresh connection. A panic for one
                    // target cannot orphan its receipt or the rest of this lane.
                    let result = run_operation(&mut false, || {
                        transport.tree_target(operation, id.clone(), generation)
                    });
                    if finished
                        .send(Receipt::TreeTarget { batch, id, result })
                        .is_err()
                    {
                        break;
                    }
                }
            }) {
                Ok(()) => started = true,
                Err(failure) => error = failure,
            }
        }
        if started {
            Vec::new()
        } else {
            targets
                .lock()
                .unwrap()
                .drain(..)
                .map(|(id, _)| Receipt::TreeTarget {
                    batch,
                    id,
                    result: Err(OperationError::NotAttempted(error.clone())),
                })
                .collect()
        }
    }

    #[cfg(test)]
    pub(crate) fn command_channels(
        commands: SyncSender<Work>,
        replies: Receiver<Completion>,
    ) -> Self {
        let (finished, receipts) = mpsc::sync_channel(1);
        Self {
            commands,
            replies,
            receipts,
            finished,
            receipt_transport: Arc::new(NoReceiptTransport),
        }
    }
}

#[cfg(test)]
struct NoReceiptTransport;

#[cfg(test)]
impl ReceiptTransport for NoReceiptTransport {
    fn send(
        &self,
        _: AgentId,
        _: String,
        _: demi_protocol::daemon::SendMode,
    ) -> OperationResult<demi_protocol::daemon::Disposition> {
        panic!("unexpected send")
    }

    fn compact(
        &self,
        _: AgentId,
        _: Option<String>,
        _: Option<u32>,
    ) -> OperationResult<CompactResult> {
        panic!("unexpected compact")
    }
}

pub(crate) fn spawn_action(mut job: Box<dyn ActionJob>) -> Result<Receiver<ActionEvent>, String> {
    let (tx, events) = mpsc::channel();
    spawn_named("demi-action", "host action", move || {
        let done = match job.prepare() {
            Ok(PreparedAction::Done(output)) => Ok(output),
            Ok(PreparedAction::Foreground(foreground)) => {
                let (result_tx, result) = mpsc::channel();
                if tx.send(ActionEvent::Ready(foreground, result_tx)).is_err() {
                    return;
                }
                let Ok(result) = result.recv() else {
                    return;
                };
                job.finish(result)
            }
            Err(error) => Err(error),
        };
        let _ = tx.send(ActionEvent::Done(done));
    })?;
    Ok(events)
}

/// What the stream reader hands the UI.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Feed {
    Note(Notification),
    /// The connection ended; nothing more comes from this reader.
    Closed(String),
}

/// Reads one subscription until it ends, the subscriber lags, or the UI
/// drops the receiver (a newer subscription replaced it).
pub(crate) fn spawn_feed(mut sub: Box<dyn Subscription>) -> Result<Receiver<Feed>, String> {
    let (tx, feed) = mpsc::sync_channel(FEED);
    spawn_named("demi-events", "event reader", move || {
        loop {
            let item = match sub.next() {
                Ok(Notification::Lagged) => {
                    let _ = tx.send(Feed::Note(Notification::Lagged));
                    return;
                }
                Ok(n) => Feed::Note(n),
                Err(e) => {
                    let _ = tx.send(Feed::Closed(e));
                    return;
                }
            };
            if tx.send(item).is_err() {
                return;
            }
        }
    })?;
    Ok(feed)
}

/// One long-lived completion worker. A busy filesystem must neither block input
/// nor leave a thread or queued walk behind for each directory the owner types.
pub(crate) struct PathWorker {
    pending: Arc<Mutex<PathQueue>>,
    wake: SyncSender<()>,
    epoch: Arc<AtomicU64>,
}

#[derive(Default)]
struct PathQueue {
    // A quick reopen can replace a queued job, but mustn't erase the
    // preceding close: a new popup needs a fresh directory listing.
    reset: bool,
    job: Option<PathJob>,
}

struct PathJob {
    epoch: u64,
    spec: SearchSpec,
    reply: Sender<Result<Page, String>>,
}

impl PathWorker {
    pub(crate) fn start() -> Result<Self, String> {
        let (wake, updates) = mpsc::sync_channel(1);
        let pending = Arc::new(Mutex::new(PathQueue::default()));
        let epoch = Arc::new(AtomicU64::new(0));
        let jobs = pending.clone();
        let current = epoch.clone();
        spawn_named("demi-files", "path search", move || {
            let mut cache = SearchCache::default();
            while updates.recv().is_ok() {
                let next = std::mem::take(&mut *jobs.lock().expect("path search queue"));
                if next.reset {
                    cache = SearchCache::default();
                }
                let Some(job) = next.job else { continue };
                let result =
                    cache.search(&job.spec, || current.load(Ordering::Relaxed) != job.epoch);
                let _ = job.reply.send(result);
            }
        })?;
        Ok(Self {
            pending,
            wake,
            epoch,
        })
    }

    pub(crate) fn search(&self, spec: SearchSpec) -> Receiver<Result<Page, String>> {
        let (reply, result) = mpsc::channel();
        let epoch = self.epoch.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        self.replace(Some(PathJob { epoch, spec, reply }));
        result
    }

    pub(crate) fn clear(&self) {
        self.epoch.fetch_add(1, Ordering::Relaxed);
        self.replace(None);
    }

    fn replace(&self, next: Option<PathJob>) {
        let mut pending = self.pending.lock().expect("path search queue");
        pending.reset |= next.is_none();
        pending.job = next;
        // A pending wake already covers the newest job. If the thread
        // stopped, drop the job so the UI sees a disconnected reply.
        if let Err(mpsc::TrySendError::Disconnected(_)) = self.wake.try_send(()) {
            pending.job = None;
        }
    }
}

impl Drop for PathWorker {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;
    use crate::files::Anchor;

    #[test]
    fn busy_search_keeps_one_wake_and_only_the_latest_request_across_reopen() {
        // Don't consume the wake until the entire burst has arrived, just
        // as if the worker were blocked in an earlier directory read.
        let (wake, updates) = mpsc::sync_channel(1);
        let worker = PathWorker {
            pending: Arc::new(Mutex::new(PathQueue::default())),
            wake,
            epoch: Arc::new(AtomicU64::new(0)),
        };
        let spec = |query: &str| SearchSpec {
            query: query.into(),
            anchor: Anchor::Relative,
            cwd: "/unused".into(),
            home: None,
            directories_only: false,
        };
        let previous = worker.search(spec("earlier"));
        worker.clear();
        let prefix = worker.search(spec("file"));
        let latest = worker.search(spec("file.py"));
        for stale in [previous, prefix] {
            assert_eq!(stale.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        }
        updates.try_recv().unwrap();
        assert_eq!(updates.try_recv(), Err(mpsc::TryRecvError::Empty));
        let next = std::mem::take(&mut *worker.pending.lock().unwrap());
        assert!(next.reset);
        let job = next.job.unwrap();
        assert_eq!(job.spec, spec("file.py"));
        assert_eq!(job.epoch, worker.epoch.load(Ordering::Relaxed));
        job.reply.send(Ok(Page::default())).unwrap();
        assert_eq!(latest.try_recv().unwrap().unwrap(), Page::default());
    }
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    use std::time::Duration;

    struct PanickingTree;

    impl ReceiptTransport for PanickingTree {
        fn send(
            &self,
            _: AgentId,
            _: String,
            _: demi_protocol::daemon::SendMode,
        ) -> OperationResult<demi_protocol::daemon::Disposition> {
            unreachable!()
        }

        fn compact(
            &self,
            _: AgentId,
            _: Option<String>,
            _: Option<u32>,
        ) -> OperationResult<CompactResult> {
            unreachable!()
        }

        fn tree_target(
            &self,
            _: TreeOperation,
            id: AgentId,
            _: u32,
        ) -> OperationResult<TreeReceipt> {
            assert_ne!(id.0, "panic", "lost Tree transport");
            Ok(TreeReceipt::Applied)
        }
    }

    #[test]
    fn tree_panic_yields_one_uncertain_receipt_and_later_targets_still_complete() {
        let (commands, _) = mpsc::sync_channel(1);
        let (_, replies) = mpsc::sync_channel(1);
        let (finished, receipts) = mpsc::sync_channel(1);
        let worker = Worker {
            commands,
            replies,
            receipts,
            finished,
            receipt_transport: Arc::new(PanickingTree),
        };
        let targets = vec![("panic".into(), 0), ("healthy".into(), 0)];
        let batch = ReceiptId(1);
        assert!(
            worker
                .spawn_tree(batch, TreeOperation::Resume, targets)
                .is_empty()
        );
        assert!(matches!(
            worker.receipts.recv_timeout(Duration::from_secs(1)),
            Ok(Receipt::TreeTarget { batch: key, id, result: Err(OperationError::Unconfirmed(_)) })
                if key == batch && id.0 == "panic"
        ));
        assert!(matches!(
            worker.receipts.recv_timeout(Duration::from_secs(1)),
            Ok(Receipt::TreeTarget { batch: key, id, result: Ok(TreeReceipt::Applied) })
                if key == batch && id.0 == "healthy"
        ));
        assert!(worker.receipts.try_recv().is_err());
    }
}
