use demi_protocol::agent::{AgentRow, Lifecycle};
use demi_protocol::artifact::{
    ArtifactListResult, ArtifactUnpublishParams, ArtifactUnpublishResult,
};
use demi_protocol::attachment::{
    AttachmentBatch, AttachmentBeginParams, AttachmentDraft, AttachmentRef, AttachmentSendParams,
    AttachmentWriteParams, ProjectAttachmentBeginParams,
};
use demi_protocol::authority::{
    AuthorityFence, HandbackQuietParams, ProjectAuthorityParams, ProjectAuthorityResult,
    TakeArchiveParams, TakeParams, TransferReceipt,
};
use demi_protocol::board::{
    BoardPage, BoardThreadPage, BoardThreadParams, BoardThreadSummary, BoardThreadsParams,
    RepoBoard, RepoThreadParams, RepoThreadSummary, RepoThreadsParams,
};
use demi_protocol::chat::{
    ChatState, ChatStateParams, SetChatBlockSeenParams, SetChatPresentationParams,
};
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlResult, CompactResult, ConfigureResult, ModelsResult,
};
use demi_protocol::conversation::{FreshParams, FreshResult};
use demi_protocol::daemon::{
    DirectorRepo, Disposition, InterruptResult, Notification, NotificationSettings, ResumeResult,
    SendMode, SpawnResult, StopMode, WriterReview,
};
use demi_protocol::history::{RemoveResult, RemoveWorkspace, TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, RequestId};
use demi_protocol::interaction::{InteractionRequest, InteractionResponse};
use demi_protocol::project::{
    HandoffReplyParams, HandoffTarget, LeadRepliesParams, LeadReplyHistoryPage,
    ProjectCreateParams, ProjectCreateStatusParams, ProjectCreated, ProjectLaunchOptions,
    ProjectLaunchOptionsParams, ProjectMcpCatalog, ProjectMcpCatalogParams, ProjectRenameParams,
    ProjectRenamed,
};
use demi_protocol::topics::{
    AckUpdatesParams, ObservedUpdate, ProjectTopic, ProjectUpdate, ProjectUpdatesParams,
    TopicCreateParams, TopicHistoryPage, TopicHistoryParams, TopicScope, TopicSendParams,
};
use std::collections::BTreeMap;

/// Agent rows and the open inbox, fetched once per subscription; pushed
/// rows and request events keep them current afterwards.

#[derive(Debug, Default)]
pub struct Snapshot {
    pub agents: Vec<AgentRow>,
    /// Stable primary identity from `director.ensure`; other directors are peers.
    pub primary_director_id: Option<AgentId>,
    pub requests: Vec<InteractionRequest>,
    pub notification_settings: NotificationSettings,
    pub project_authority_available: bool,
    pub quiet_handback_available: bool,
    pub quiet_take_available: bool,
    pub live_handoff_available: bool,
    pub director_topics_available: bool,
    pub lightweight_projects_available: bool,
    pub project_launch_options_available: bool,
    pub project_mcp_available: bool,
    pub project_repository_available: bool,
    pub director_fresh_available: bool,
    pub attachment_generation: Option<String>,
    pub project_attachments: bool,
}

/// On-demand read-only board operations. They deliberately stay outside the
/// event stream and never carry a post or attention mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardRead {
    Threads(BoardThreadsParams),
    Thread(BoardThreadParams),
    Repos,
    RepoThreads(RepoThreadsParams),
    RepoThread(RepoThreadParams),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardReadResult {
    Threads(BoardPage<BoardThreadSummary>),
    Thread(Box<BoardThreadPage>),
    Repos(Vec<RepoBoard>),
    RepoThreads(BoardPage<RepoThreadSummary>),
    RepoThread(Box<BoardThreadPage<RepoThreadSummary>>),
}

#[derive(Debug, Clone)]
pub enum DeskRead {
    Updates(ProjectUpdatesParams),
    Excerpt {
        params: LeadRepliesParams,
        id: demi_protocol::ids::DeliveryId,
    },
    Topics(TopicScope),
    History(TopicHistoryParams),
    DirectorTopics(demi_protocol::topics::DirectorTopicsParams),
    DirectorHistory(demi_protocol::topics::DirectorTopicHistoryParams),
    ProjectCreateStatus(ProjectCreateStatusParams),
    ProjectLaunchOptions {
        params: ProjectLaunchOptionsParams,
        visit: u64,
    },
    ProjectMcpCatalog {
        params: ProjectMcpCatalogParams,
        visit: u64,
        generation: u64,
    },
    HeldRecoveryStatus {
        params: demi_protocol::project::ProjectRecoverHeldParams,
        historical: bool,
    },
}

pub enum DeskReadResult {
    Updates(Vec<ProjectUpdate>),
    Excerpt(LeadReplyHistoryPage),
    Topics(Vec<ProjectTopic>),
    History(TopicHistoryPage),
    DirectorTopics(demi_protocol::topics::DirectorTopicsPage),
    ProjectCreateStatus(Option<ProjectCreated>),
    ProjectLaunchOptions(ProjectLaunchOptions),
    ProjectMcpCatalog(ProjectMcpCatalog),
    HeldRecoveryStatus(Option<InterruptResult>),
}

#[derive(Debug, Clone)]
pub enum DeskWrite {
    Acknowledge(AckUpdatesParams),
    Create(TopicCreateParams),
    RenameTopic(demi_protocol::topics::DirectorTopicRenameParams),
    RenameProject(ProjectRenameParams),
}

pub enum DeskWriteResult {
    Acknowledged(Vec<ObservedUpdate>),
    Created(ProjectTopic),
    DirectorTopic(demi_protocol::topics::DirectorTopic),
    ProjectRenamed(ProjectRenamed),
}

/// Presence sender tied to a usable subscription. Only the input tick (or a
/// clear) crosses this boundary, never terminal content.
pub type InputReporter = Box<dyn FnMut(Option<u64>) -> Result<(), String> + Send>;

/// One nonblocking reader for a dedicated alert feed. Dropping it closes
/// the path, invalidating any pending connection or buffered alerts.
pub type AlertFeed = Box<
    dyn FnMut() -> Result<demi_protocol::daemon::TuiAlert, std::sync::mpsc::TryRecvError> + Send,
>;
/// Starts an alert feed without blocking terminal I/O. Never called until a
/// live owner terminal confirms OSC 99 o=unfocused and the ordinary feed is up.
pub type OpenAlertFeed = Box<dyn Fn() -> AlertFeed>;

/// The daemon's push stream (`events.subscribe`).
pub trait Subscription: Send {
    fn input_reporter(&mut self) -> Option<InputReporter> {
        None
    }

    /// Blocks for the next notification. An error means the connection is
    /// gone; the app subscribes again from its last cursor.
    fn next(&mut self) -> Result<Notification, String>;
}

/// Actions which require the embedding CLI or terminal host. The TUI does not
/// know the attach lease protocol: the host owns this callback boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostAction {
    Attach(AgentId),
    Review(AgentId, demi_protocol::ids::WorkspaceId),
}

/// Generic text at the host boundary; rendering does not know the viewer's schema.
pub struct ReviewNotes {
    pub lead: AgentId,
    pub workspace: demi_protocol::ids::WorkspaceId,
    pub context: std::path::PathBuf,
    pub heading: String,
    pub notes: Vec<(String, String)>,
}

pub enum ActionOutput {
    Status(String),
    Warning(String),
    Attach {
        state: demi_protocol::attach::LeaseState,
        detail: String,
        command_failed: bool,
    },
    Review(String, ReviewNotes),
}

/// Evidence about the intended operation, not the transport error text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationError {
    /// The intended command was not submitted for execution.
    NotAttempted(String),
    /// A rejection that is known not to have applied the operation.
    Refused(String),
    /// The operation might have applied, possibly only in part.
    Unconfirmed(String),
}

/// `Ok` carries the operation's receipt, not merely local admission.
pub type OperationResult<T> = Result<T, OperationError>;

#[cfg(test)]
impl From<String> for OperationError {
    fn from(error: String) -> Self {
        Self::Refused(error)
    }
}

#[cfg(test)]
impl From<&str> for OperationError {
    fn from(error: &str) -> Self {
        Self::Refused(error.into())
    }
}

/// Operations supplied by the `demi` host. Keep daemon transport and CLI
/// concerns out of this crate. Nothing here is polled: the app subscribes,
/// fetches the lists and the focused transcript once, then applies pushes.
pub trait Host {
    fn desktop_alert_source(&self) -> Option<OpenAlertFeed> {
        None
    }

    /// Open the push stream: every agent's rows and events, replaying each
    /// `since` agent's events after its cursor first.
    fn subscribe(
        &mut self,
        since: BTreeMap<AgentId, Cursor>,
    ) -> Result<Box<dyn Subscription>, String>;
    /// Fetch rows and the open inbox.
    fn snapshot(&mut self) -> Result<Snapshot, String>;
    /// Create a named peer director without replacing or pausing another root.
    fn director_create(
        &mut self,
        name: String,
        repo_keys: Vec<String>,
    ) -> OperationResult<SpawnResult>;
    fn director_fresh(&mut self, _: FreshParams) -> OperationResult<FreshResult> {
        Err(OperationError::NotAttempted(
            "Fresh conversations unavailable".into(),
        ))
    }
    fn director_repos(&mut self) -> Result<Vec<DirectorRepo>, String> {
        Err("Director repository choices unavailable".into())
    }
    fn project_authority(
        &mut self,
        _: ProjectAuthorityParams,
    ) -> Result<ProjectAuthorityResult, String> {
        Err("Project authority unavailable".into())
    }
    /// Fetch the bounded owner list on demand; the app filters it to the current subtree.
    fn artifacts_list(&mut self) -> Result<ArtifactListResult, String> {
        Err("Artifacts unavailable".into())
    }
    fn artifact_unpublish(
        &mut self,
        _: ArtifactUnpublishParams,
    ) -> OperationResult<ArtifactUnpublishResult> {
        Err(OperationError::NotAttempted(
            "Guarded Unpublish unavailable".into(),
        ))
    }
    /// Fetch one bounded board view on demand; boards are never pushed.
    fn board_read(&mut self, request: BoardRead) -> Result<BoardReadResult, String>;
    fn desk_read(&mut self, _: DeskRead) -> Result<DeskReadResult, String> {
        Err("Project Desk data unavailable".into())
    }
    fn desk_write(&mut self, _: DeskWrite) -> OperationResult<DeskWriteResult> {
        Err(OperationError::NotAttempted(
            "Project Desk mutations unavailable".into(),
        ))
    }
    fn chat_state(&mut self, _: ChatStateParams) -> Result<ChatState, String> {
        Err("Quiet Chat state unavailable".into())
    }
    fn chat_state_v2(
        &mut self,
        params: ChatStateParams,
    ) -> Result<demi_protocol::chat::ChatStateV2, String> {
        self.chat_state(params).map(Into::into)
    }
    fn set_chat_block_seen(&mut self, _: SetChatBlockSeenParams) -> OperationResult<()> {
        Err(OperationError::NotAttempted(
            "Quiet Chat state unavailable".into(),
        ))
    }
    fn set_chat_presentation(&mut self, _: SetChatPresentationParams) -> OperationResult<()> {
        Err(OperationError::NotAttempted(
            "Quiet Chat state unavailable".into(),
        ))
    }
    /// The newest transcript page, or the page before `before`.
    fn transcript(
        &mut self,
        id: &AgentId,
        before: Option<TranscriptPosition>,
    ) -> Result<TranscriptPage, String>;
    /// Provide an independent transport factory without connecting. The UI
    /// runs one-shot Send and Compact calls off the command worker.
    fn receipt_transport(&self) -> impl ReceiptTransport;
    /// Returns the queued messages the interrupt cleared, so they are not lost.
    fn interrupt(
        &mut self,
        id: &AgentId,
        conversation_generation: u32,
    ) -> OperationResult<InterruptResult>;
    /// Returns the queued messages taken back; the running turn continues.
    fn dequeue(&mut self, id: &AgentId) -> OperationResult<InterruptResult>;
    fn recover_held(
        &mut self,
        _: demi_protocol::project::ProjectRecoverHeldParams,
    ) -> OperationResult<InterruptResult> {
        Err(OperationError::NotAttempted(
            "Held project recovery unavailable".into(),
        ))
    }
    /// Park or kill; returns the agent's lifecycle afterwards, since stopping
    /// an agent that isn't running may change nothing.
    fn stop(
        &mut self,
        id: &AgentId,
        mode: StopMode,
        conversation_generation: u32,
    ) -> OperationResult<Lifecycle>;
    fn resume(
        &mut self,
        id: &AgentId,
        repair: bool,
        confirm: Option<WriterReview>,
    ) -> OperationResult<ResumeResult>;
    /// `agents.remove`: demid enforces every removal rule.
    fn remove(&mut self, id: &AgentId, workspace: RemoveWorkspace)
    -> OperationResult<RemoveResult>;
    fn respond(&mut self, id: &RequestId, response: InteractionResponse) -> OperationResult<()>;
    fn respond_with_authority(
        &mut self,
        id: &RequestId,
        response: InteractionResponse,
        authority: Option<AuthorityFence>,
    ) -> OperationResult<()> {
        if authority.is_some() {
            return Err(authority_unavailable());
        }
        self.respond(id, response)
    }
    /// Invalidate precisely the command connection that opened the view, even
    /// if its worker is blocked awaiting Apply. Never start another call.
    fn panel_disconnect(&self) -> Option<Box<dyn FnOnce() + Send>> {
        None
    }
    fn open_panel(
        &mut self,
        _: &AgentId,
        _: &str,
    ) -> Result<demi_protocol::panel::PanelReply, String> {
        Err("Native panel unavailable".into())
    }
    fn panel(
        &mut self,
        _: demi_protocol::panel::PanelCall,
    ) -> Result<demi_protocol::panel::PanelReply, String> {
        Err("Native panel unavailable".into())
    }
    fn commands(&mut self, id: &AgentId) -> Result<Vec<AgentCommand>, String>;
    fn configure(
        &mut self,
        id: &AgentId,
        model: Option<String>,
        thinking: Option<String>,
        conversation_generation: Option<u32>,
    ) -> OperationResult<ConfigureResult>;
    fn models(&mut self, id: &AgentId) -> Result<ModelsResult, String>;
    /// Models available to this agent's owner in the current launch scope.
    fn scoped_models(&mut self, id: &AgentId) -> Result<ModelsResult, String>;
    fn control(
        &mut self,
        id: &AgentId,
        action: AgentControl,
        conversation_generation: Option<u32>,
    ) -> OperationResult<AgentControlResult>;
    /// Create the job for an action without blocking: it is called on the
    /// host worker thread, and the job then runs on its own thread and transport.
    fn action(&mut self, action: HostAction) -> Result<Box<dyn ActionJob>, String>;
}

/// Preparation can itself finish a compound action (e.g. hand a
/// partially decoded lease back) without suspending the terminal.
pub enum PreparedAction {
    Foreground(ForegroundAction),
    Done(ActionOutput),
}

/// A host action that may wait, e.g. attach waiting for a turn to settle.
/// Pushed updates, hydration and interrupts continue meanwhile.
pub trait ActionJob: Send {
    /// May block. Only the returned interactive foreground command runs with
    /// the terminal suspended.
    fn prepare(&mut self) -> OperationResult<PreparedAction>;
    /// Called once with the foreground command's result, without retries
    /// (e.g. the lease notification or a draft to offer on viewer return).
    fn finish(&mut self, result: Result<(), String>) -> OperationResult<ActionOutput>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeOperation {
    Resume,
    Interrupt,
    Compact,
    Park,
    Unpark,
}

pub enum TreeReceipt {
    Applied,
    Queued,
    InterruptRequested(InterruptResult),
    Skipped(String),
}

/// Each call uses a fresh connection. No calls or retries on the command
/// worker's connection, which remains available for browsing.
pub trait ReceiptTransport: Send + Sync + 'static {
    fn attachment_begin(&self, _: AttachmentBeginParams) -> OperationResult<AttachmentBatch> {
        Err(attachment_unavailable())
    }
    fn project_attachment_begin(
        &self,
        _: ProjectAttachmentBeginParams,
    ) -> OperationResult<AttachmentBatch> {
        Err(attachment_unavailable())
    }
    /// Renew live, unconsumed New project drafts. Only a confirmed reply can
    /// identify expired slots; a missing reply is not evidence of expiry.
    fn retain_project_attachments(
        &self,
        _: Vec<AttachmentDraft>,
    ) -> OperationResult<Vec<AttachmentDraft>> {
        Err(attachment_unavailable())
    }
    fn attachment_write(&self, _: AttachmentWriteParams) -> OperationResult<()> {
        Err(attachment_unavailable())
    }
    fn attachment_commit(&self, _: AttachmentBatch) -> OperationResult<Vec<AttachmentRef>> {
        Err(attachment_unavailable())
    }
    fn attachment_cancel(&self, _: AttachmentBatch) -> OperationResult<()> {
        Err(attachment_unavailable())
    }
    fn send_with_attachments(&self, _: AttachmentSendParams) -> OperationResult<Disposition> {
        Err(attachment_unavailable())
    }
    fn project_create(&self, _: ProjectCreateParams) -> OperationResult<ProjectCreated> {
        Err(OperationError::NotAttempted(
            "Lightweight projects unavailable".into(),
        ))
    }
    fn topic_send(&self, _: TopicSendParams) -> OperationResult<Disposition> {
        Err(OperationError::NotAttempted(
            "Topic send unavailable".into(),
        ))
    }
    fn director_topic_send(
        &self,
        _: demi_protocol::topics::DirectorTopicSendParams,
    ) -> OperationResult<Disposition> {
        Err(OperationError::NotAttempted(
            "Director topic send unavailable".into(),
        ))
    }
    fn send(&self, id: AgentId, text: String, mode: SendMode) -> OperationResult<Disposition>;
    fn send_with_fences(
        &self,
        id: AgentId,
        text: String,
        mode: SendMode,
        authority: Option<AuthorityFence>,
        conversation_generation: Option<u32>,
        live_handoff: bool,
    ) -> OperationResult<Disposition> {
        if live_handoff {
            return Err(OperationError::NotAttempted(
                "Shared project replies unavailable on this connection".into(),
            ));
        }
        if conversation_generation.is_some() {
            return Err(OperationError::NotAttempted(
                "Conversation fencing unavailable".into(),
            ));
        }
        if authority.is_some() {
            return Err(authority_unavailable());
        }
        self.send(id, text, mode)
    }
    fn reply_handoff(&self, _: HandoffReplyParams) -> OperationResult<Disposition> {
        Err(OperationError::NotAttempted(
            "Handoff replies unavailable".into(),
        ))
    }
    fn dismiss_handoff(&self, _: HandoffTarget) -> OperationResult<()> {
        Err(OperationError::NotAttempted(
            "Handoff dismissal unavailable".into(),
        ))
    }
    fn project_take_quiet(&self, _: TakeParams) -> OperationResult<TransferReceipt> {
        Err(OperationError::NotAttempted(
            "Take over is unavailable on this daemon".into(),
        ))
    }
    fn project_take_archive(&self, _: TakeArchiveParams) -> OperationResult<TransferReceipt> {
        Err(OperationError::NotAttempted(
            "Archive & Take over unavailable on this connection".into(),
        ))
    }
    fn project_handback_quiet(&self, _: HandbackQuietParams) -> OperationResult<TransferReceipt> {
        Err(OperationError::NotAttempted(
            "Hand back is unavailable on this daemon".into(),
        ))
    }
    fn project_handback_live(&self, _: HandbackQuietParams) -> OperationResult<TransferReceipt> {
        Err(OperationError::NotAttempted(
            "Live Hand back is unavailable on this connection".into(),
        ))
    }
    fn compact(
        &self,
        id: AgentId,
        instructions: Option<String>,
        conversation_generation: Option<u32>,
    ) -> OperationResult<CompactResult>;
    fn tree_target(&self, _: TreeOperation, _: AgentId, _: u32) -> OperationResult<TreeReceipt> {
        Err(OperationError::NotAttempted(
            "Tree operations unavailable".into(),
        ))
    }
}

fn attachment_unavailable() -> OperationError {
    OperationError::NotAttempted("Attachments unavailable".into())
}

fn authority_unavailable() -> OperationError {
    OperationError::NotAttempted("Project authority unavailable".into())
}

pub type ForegroundAction = Box<dyn FnOnce() -> Result<(), String> + Send>;
