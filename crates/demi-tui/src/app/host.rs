use demi_protocol::agent::{AgentRow, Lifecycle};
use demi_protocol::board::{
    BoardPage, BoardThreadPage, BoardThreadParams, BoardThreadSummary, BoardThreadsParams,
    RepoBoard, RepoThreadParams, RepoThreadSummary, RepoThreadsParams,
};
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlResult, CompactResult, ConfigureResult, ModelsResult,
};
use demi_protocol::daemon::{
    DirectorRepo, Notification, NotificationSettings, SendMode, SpawnResult, StopMode,
    TuiPresenceParams,
};
use demi_protocol::history::{RemoveResult, RemoveWorkspace, TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, RequestId};
use demi_protocol::interaction::{InteractionRequest, InteractionResponse};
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

/// The daemon's push stream (`events.subscribe`).
pub trait Subscription: Send {
    /// Blocks for the next notification. An error means the connection is
    /// gone; the app subscribes again from its last cursor.
    fn next(&mut self) -> Result<Notification, String>;
}

/// Actions which require the embedding CLI or terminal host. The TUI does not
/// know the attach lease protocol: the host owns this callback boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostAction {
    Attach(AgentId),
    Review(AgentId, ReviewAction),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewAction {
    Open { tip: Option<String> },
    Import,
}

/// Generic text at the host boundary; rendering does not know the review tool's schema.
#[derive(Debug)]
pub struct ReviewNotes {
    pub lead: AgentId,
    pub base: String,
    pub tip: String,
    pub notes: Vec<(String, String)>,
}

pub enum ActionOutput {
    Status(String),
    Review(ReviewNotes),
}

/// Operations supplied by the `demi` host. Keep daemon transport and CLI
/// concerns out of this crate. Nothing here is polled: the app subscribes,
/// fetches the lists and the focused transcript once, then applies pushes.
pub trait Host {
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
    ) -> Result<SpawnResult, String>;
    fn director_repos(&mut self) -> Result<Vec<DirectorRepo>, String> {
        Err("Director repository choices unavailable".into())
    }
    /// Fetch one bounded board view on demand; boards are never pushed.
    fn board_read(&mut self, request: BoardRead) -> Result<BoardReadResult, String>;
    /// The newest transcript page, or the page before `before`.
    fn transcript(
        &mut self,
        id: &AgentId,
        before: Option<TranscriptPosition>,
    ) -> Result<TranscriptPage, String>;
    fn send(&mut self, id: &AgentId, text: String, mode: SendMode) -> Result<(), String>;
    /// Returns the queued messages the interrupt cleared, so they are not lost.
    fn interrupt(&mut self, id: &AgentId) -> Result<Vec<String>, String>;
    /// Returns the queued messages taken back; the running turn continues.
    fn dequeue(&mut self, id: &AgentId) -> Result<Vec<String>, String>;
    /// Park or kill; returns the agent's lifecycle afterwards, since stopping
    /// an agent that isn't running may change nothing.
    fn stop(&mut self, id: &AgentId, mode: StopMode) -> Result<Lifecycle, String>;
    fn resume(&mut self, id: &AgentId) -> Result<(), String>;
    /// `agents.remove`: demid enforces every removal rule.
    fn remove(&mut self, id: &AgentId, workspace: RemoveWorkspace) -> Result<RemoveResult, String>;
    fn respond(&mut self, id: &RequestId, response: InteractionResponse) -> Result<(), String>;
    fn commands(&mut self, id: &AgentId) -> Result<Vec<AgentCommand>, String>;
    fn compact(
        &mut self,
        id: &AgentId,
        instructions: Option<String>,
    ) -> Result<CompactResult, String>;
    fn configure(
        &mut self,
        id: &AgentId,
        model: Option<String>,
        thinking: Option<String>,
    ) -> Result<ConfigureResult, String>;
    fn models(&mut self, id: &AgentId) -> Result<ModelsResult, String>;
    fn control(&mut self, id: &AgentId, action: AgentControl)
    -> Result<AgentControlResult, String>;
    /// Create the job for an action without blocking: it is called on the
    /// host worker thread, and the job then runs on its own thread and transport.
    fn action(&mut self, action: HostAction) -> Result<Box<dyn ActionJob>, String>;
    /// Report which agent is selected and whether Demi currently occupies the
    /// terminal. The server scopes this state to the TUI connection.
    fn presence(&mut self, presence: TuiPresenceParams) -> Result<(), String>;
}

/// A host action that may wait, e.g. attach waiting for a turn to settle.
/// Pushed updates, hydration and interrupts continue meanwhile.
pub trait ActionJob: Send {
    /// Output from an action that does not need the terminal, e.g. a note import.
    fn background(&mut self) -> Option<Result<ActionOutput, String>> {
        None
    }
    /// May block. Only the returned interactive foreground command runs with
    /// the terminal suspended.
    fn prepare(&mut self) -> Result<ForegroundAction, String>;
    /// Called once with the foreground command's result, without retries
    /// (e.g. the lease notification). Returns the status-line message.
    fn finish(&mut self, result: Result<(), String>) -> Result<String, String>;
}

pub type ForegroundAction = Box<dyn FnOnce() -> Result<(), String> + Send>;
