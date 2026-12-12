//! One in-flight command on the command transport and bounded mailboxes. The
//! push stream, host actions, and input receipt waits have their own transports.
//! The UI never joins these threads: an unresponsive host must not trap
//! terminal cleanup.
use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Arc, Mutex,
    mpsc::{self, Receiver, Sender, SyncSender},
};

use demi_protocol::agent::Lifecycle;
use demi_protocol::artifact::ArtifactListResult;
use demi_protocol::chat::{
    ChatState, ChatStateParams, SetChatBlockSeenParams, SetChatPresentationParams,
};
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlResult, CompactResult, ConfigureResult, ModelsResult,
};
use demi_protocol::daemon::{Notification, SpawnResult, StopMode, TuiPresenceParams};
use demi_protocol::history::{RemoveResult, TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, RequestId};
use demi_protocol::interaction::InteractionResponse;
use demi_protocol::project::SeeLeadRepliesParams;

use crate::app::{
    ActionJob, ActionOutput, BoardRead, BoardReadResult, ForegroundAction, Host, HostAction,
    OperationError, OperationResult, PickerKind, ReceiptTransport, RemoveChoice, Snapshot,
    Submission, Subscription, TreeJob, TreeOperation, TreeReceipt,
};
use crate::files::{self, Entry, Source};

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
    DirectorCreate {
        name: String,
        repo_keys: Vec<String>,
    },
    DirectorRepos(u64),
    ArtifactsList(u64),
    BoardRead {
        generation: u64,
        request: BoardRead,
    },
    NewLeadReplies(AgentId),
    SeeLeadReplies(SeeLeadRepliesParams),
    ChatState(ChatStateRequest),
    SetChatBlockSeen(SetChatBlockSeenParams),
    SetChatPresentation(SetChatPresentationParams),
    Hydrate {
        id: AgentId,
        visit: u64,
        before: Option<TranscriptPosition>,
    },
    Send(Submission),
    Interrupt(AgentId),
    Tree(TreeJob),
    /// Take the agent's queued messages back without interrupting it.
    Dequeue(AgentId),
    /// `before`: the lifecycle the UI showed, to tell a no-op stop apart.
    Stop {
        id: AgentId,
        mode: StopMode,
        before: Option<Lifecycle>,
    },
    /// Resume each agent in order; a refusal does not stop the rest.
    Resume {
        ids: Vec<AgentId>,
        repair: bool,
    },
    /// Remove a stopped agent, doing `choice` with its workspace.
    Remove {
        id: AgentId,
        choice: RemoveChoice,
    },
    Respond {
        id: RequestId,
        response: InteractionResponse,
        revision: u64,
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
    },
    Action(HostAction),
    Presence(TuiPresenceParams),
}

pub(crate) enum Completion {
    Subscribed(Result<Box<dyn Subscription>, String>),
    Snapshot(Result<Snapshot, String>),
    DirectorRepos(
        u64,
        Result<Vec<demi_protocol::daemon::DirectorRepo>, String>,
    ),
    DirectorCreated {
        requested_name: String,
        requested_repo_keys: Vec<String>,
        result: OperationResult<SpawnResult>,
    },
    ArtifactsListed(u64, Result<ArtifactListResult, String>),
    BoardRead {
        generation: u64,
        request: BoardRead,
        result: Result<BoardReadResult, String>,
    },
    NewLeadReplies {
        root: AgentId,
        result: Result<Vec<AgentId>, String>,
    },
    SawLeadReplies {
        params: SeeLeadRepliesParams,
        result: OperationResult<()>,
    },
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
    Sent {
        id: AgentId,
        revision: u64,
        result: OperationResult<demi_protocol::daemon::Disposition>,
    },
    /// The agent and texts taken back from its queue without interrupting it.
    Dequeued {
        id: AgentId,
        result: OperationResult<Vec<String>>,
    },
    /// The agent and texts the interrupt cleared from its queue.
    Interrupted {
        id: AgentId,
        result: OperationResult<Vec<String>>,
    },
    Responded {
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
    Resumed(Vec<(AgentId, OperationResult<()>)>),
    TreeTarget(AgentId, OperationResult<TreeReceipt>),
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
    Compacted {
        id: AgentId,
        revision: u64,
        result: OperationResult<CompactResult>,
    },
    Configured {
        id: AgentId,
        revision: Option<u64>,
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
        revision: u64,
        result: OperationResult<AgentControlResult>,
    },
    Action(Result<Box<dyn ActionJob>, String>),
    Presence {
        presence: TuiPresenceParams,
        result: Result<(), String>,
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
    finished: SyncSender<Completion>,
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
            "Host worker stopped without an operation receipt".into(),
        ))
    })
}

impl Worker {
    pub(crate) fn start(mut host: impl Host + Send + 'static) -> Result<Self, String> {
        let (commands, rx) = mpsc::sync_channel(1);
        let (tx, replies) = mpsc::sync_channel(1);
        let receipt_transport = Arc::new(host.receipt_transport());
        let finished = tx.clone();
        spawn_named("demi-host", "host worker", move || {
            let mut failed = false;
            while let Ok(work) = rx.recv() {
                let reply = match work {
                    Work::Subscribe(since) => Completion::Subscribed(host.subscribe(since)),
                    Work::Snapshot => Completion::Snapshot(host.snapshot()),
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
                    Work::BoardRead {
                        generation,
                        request,
                    } => Completion::BoardRead {
                        generation,
                        result: host.board_read(request.clone()),
                        request,
                    },
                    Work::NewLeadReplies(root) => Completion::NewLeadReplies {
                        result: host.new_lead_replies(&root),
                        root,
                    },
                    Work::SeeLeadReplies(params) => Completion::SawLeadReplies {
                        result: run_operation(&mut failed, || {
                            host.see_lead_replies(params.clone())
                        }),
                        params,
                    },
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
                    Work::Send(_) | Work::Compact { .. } | Work::Tree(_) => {
                        unreachable!("receipt work does not enter the command mailbox")
                    }
                    Work::Interrupt(id) => Completion::Interrupted {
                        result: run_operation(&mut failed, || host.interrupt(&id)),
                        id,
                    },
                    Work::Dequeue(id) => Completion::Dequeued {
                        result: run_operation(&mut failed, || host.dequeue(&id)),
                        id,
                    },
                    Work::Stop { id, mode, before } => Completion::Stopped {
                        result: run_operation(&mut failed, || host.stop(&id, mode)),
                        id,
                        mode,
                        before,
                    },
                    Work::Resume { ids, repair } => Completion::Resumed(
                        ids.into_iter()
                            .map(|id| {
                                let result =
                                    run_operation(&mut failed, || host.resume(&id, repair));
                                (id, result)
                            })
                            .collect(),
                    ),
                    Work::Remove { id, choice } => Completion::Removed {
                        result: run_operation(&mut failed, || host.remove(&id, choice.workspace())),
                        id,
                        choice,
                    },
                    Work::Respond {
                        id,
                        response,
                        revision,
                    } => {
                        let result = run_operation(&mut failed, || host.respond(&id, response));
                        Completion::Responded {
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
                    Work::Panel { generation, call } => Completion::Panel {
                        generation,

                        disconnect: None,
                        result: host.panel(call),
                    },
                    Work::Commands(id) => Completion::Commands {
                        result: host.commands(&id),
                        id,
                    },
                    Work::Configure {
                        id,
                        model,
                        thinking,
                        revision,
                    } => Completion::Configured {
                        result: run_operation(&mut failed, || host.configure(&id, model, thinking)),
                        id,
                        revision,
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
                        revision,
                    } => Completion::Controlled {
                        result: run_operation(&mut failed, || host.control(&id, action.clone())),
                        id,
                        action,
                        revision,
                    },
                    Work::Action(action) => Completion::Action(host.action(action)),
                    Work::Presence(presence) => Completion::Presence {
                        result: host.presence(presence.clone()),
                        presence,
                    },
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
            finished,
            receipt_transport,
        })
    }

    /// Dispatch once; only failure to spawn is reported synchronously. The UI
    /// owns the admission slots, not an unbounded queue of receipt work.
    pub(crate) fn spawn_receipt<T>(
        &self,
        call: impl FnOnce(&dyn ReceiptTransport) -> OperationResult<T> + Send + 'static,
        reply: impl FnOnce(OperationResult<T>) -> Completion + Clone + Send + 'static,
    ) -> Option<Completion> {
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
        operation: TreeOperation,
        ids: Vec<AgentId>,
    ) -> Vec<(AgentId, OperationResult<TreeReceipt>)> {
        let lanes = match operation {
            TreeOperation::Resume => 1,
            TreeOperation::Interrupt
            | TreeOperation::Compact
            | TreeOperation::Park
            | TreeOperation::Unpark => 8,
        };
        let count = lanes.min(ids.len());
        let targets = Arc::new(Mutex::new(VecDeque::from(ids)));
        let mut started = false;
        let mut error = String::new();
        for _ in 0..count {
            let transport = Arc::clone(&self.receipt_transport);
            let finished = self.finished.clone();
            let targets = Arc::clone(&targets);
            match spawn_named("demi-tree", "Tree receipt worker", move || {
                loop {
                    let Some(id) = targets.lock().unwrap().pop_front() else {
                        break;
                    };
                    let result = transport.tree_target(operation, id.clone());
                    if finished.send(Completion::TreeTarget(id, result)).is_err() {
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
                .map(|id| (id, Err(OperationError::NotAttempted(error.clone()))))
                .collect()
        }
    }

    #[cfg(test)]
    pub(crate) fn command_channels(
        commands: SyncSender<Work>,
        replies: Receiver<Completion>,
    ) -> Self {
        let (finished, _) = mpsc::sync_channel(1);
        Self {
            commands,
            replies,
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

    fn compact(&self, _: AgentId, _: Option<String>) -> OperationResult<CompactResult> {
        panic!("unexpected compact")
    }
}

pub(crate) fn spawn_action(mut job: Box<dyn ActionJob>) -> Result<Receiver<ActionEvent>, String> {
    let (tx, events) = mpsc::channel();
    spawn_named("demi-action", "host action", move || {
        let done = match job.prepare() {
            Ok(foreground) => {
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

/// Lists `@` completion candidates on their own thread: a big cwd walk must
/// never stall the UI or queue behind host work. Dropping the receiver (the
/// popup closed) discards the result.
pub(crate) fn spawn_listing(
    source: Source,
) -> Result<Receiver<Result<Vec<Entry>, String>>, String> {
    let (tx, listing) = mpsc::sync_channel(1);
    spawn_named("demi-files", "file listing", move || {
        let _ = tx.send(files::list(&source));
    })?;
    Ok(listing)
}
