//! Fixed offline host shared by app tests and the PTY re-exec witness.
use super::*;
use demi_protocol::{
    agent::Lifecycle,
    control::{AgentControl, AgentControlResult, ConfigureResult},
    daemon::{Disposition, InterruptResult, ResumeResult, SpawnResult, StopMode, WriterReview},
    event::AgentEvent,
    history::TranscriptPage,
    interaction::InteractionResponse,
};
use serde_json::json;
use std::collections::BTreeMap;

pub(super) static ARTIFACT_OPENER: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Substitute only the executable, so PTYs still observe native arguments.
#[cfg(feature = "integration-test-support")]
pub fn use_test_artifact_opener(path: PathBuf) {
    ARTIFACT_OPENER.set(path).expect("set test opener once");
}

#[cfg(feature = "integration-test-support")]
pub(super) static LAZY_SYNTAX: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "integration-test-support")]
pub fn use_lazy_syntax() {
    LAZY_SYNTAX.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub(super) fn row(id: &str) -> AgentRow {
    serde_json::from_value(json!({"id":id,"name":id,"role":"worker","depth":0,
        "harness":"pi","cwd":"/tmp","lifecycle":{"state":"running"},"status":"idle",
        "openRequests":0}))
    .unwrap()
}

pub(super) fn snapshot(requests: Vec<InteractionRequest>) -> Snapshot {
    Snapshot {
        agents: vec![row("agent-a"), row("agent-b")],
        requests,
        ..Snapshot::default()
    }
}
pub(super) fn app() -> App {
    App {
        agents: vec![row("agent-a"), row("agent-b")],
        selected: Some("agent-a".into()),
        editor_agent: Some("agent-a".into()),
        link: LinkState {
            connected: true,
            ..LinkState::default()
        },
        ..App::default()
    }
}

#[cfg(test)]
pub(super) fn connected_app() -> (App, Sender<Feed>) {
    let mut app = app();
    let (sender, receiver) = std::sync::mpsc::channel();
    app.link.state = Link::Up;
    app.link.feed = Some(receiver);
    app.transcript.agent = app.selected.clone();
    (app, sender)
}

pub(super) type FakeReceiptGate = std::sync::Arc<std::sync::Mutex<Option<Receiver<()>>>>;

pub(super) struct FakeHost {
    pub(super) events: Sender<&'static str>,
    pub(super) subscribe_gate: Option<Receiver<()>>,
    pub(super) send_gate: FakeReceiptGate,
    pub(super) send_error: Option<OperationError>,
}

struct FakeReceiptTransport {
    events: Sender<&'static str>,
    send_gate: FakeReceiptGate,
    send_error: Option<OperationError>,
}

impl ReceiptTransport for FakeReceiptTransport {
    fn send(&self, _: AgentId, _: String, _: SendMode) -> OperationResult<Disposition> {
        self.events.send("send").unwrap();
        let gate = self.send_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.recv().unwrap();
        }
        self.send_error.clone().map_or(Ok(Disposition::Sent), Err)
    }

    fn send_with_attachments(
        &self,
        _: demi_protocol::attachment::AttachmentSendParams,
    ) -> OperationResult<Disposition> {
        self.events.send("send-attachments").unwrap();
        self.send_error.clone().map_or(Ok(Disposition::Sent), Err)
    }

    fn compact(
        &self,
        _: AgentId,
        _: Option<String>,
        _: Option<u32>,
    ) -> OperationResult<demi_protocol::control::CompactResult> {
        Err(OperationError::NotAttempted(
            "compaction is unavailable".into(),
        ))
    }

    fn tree_target(
        &self,
        operation: TreeOperation,
        id: AgentId,
        _: u32,
    ) -> OperationResult<TreeReceipt> {
        match operation {
            TreeOperation::Resume if id.0 == "agent-b" => {
                Err(OperationError::Refused("the agent is running".into()))
            }
            TreeOperation::Resume => Ok(TreeReceipt::Applied),
            TreeOperation::Interrupt if id.0 == "child" => Ok(TreeReceipt::InterruptRequested(
                demi_protocol::daemon::InterruptResult {
                    cleared: vec!["child's queued text".into()],
                    native_queue_warning: Some("one sender unknown".into()),
                    held_queue_warning: None,
                },
            )),
            TreeOperation::Interrupt if id.0 == "grandchild" => Err(OperationError::Unconfirmed(
                "transport closed after write".into(),
            )),
            TreeOperation::Interrupt => Ok(TreeReceipt::Skipped("now idle".into())),
            _ => Err(OperationError::NotAttempted(
                "unexpected test operation".into(),
            )),
        }
    }
}
pub(super) struct FakeSubscription(pub(super) Option<Receiver<Notification>>);
impl Subscription for FakeSubscription {
    fn next(&mut self) -> Result<Notification, String> {
        match &self.0 {
            Some(rx) => rx.recv().map_err(|_| "closed".into()),
            None => {
                std::thread::park();
                Err("closed".into())
            }
        }
    }
}
struct FakeJob {
    events: Sender<&'static str>,
    gate: Option<Receiver<()>>,
}
impl ActionJob for FakeJob {
    fn prepare(&mut self) -> OperationResult<PreparedAction> {
        self.events.send("prepare").unwrap();
        if let Some(gate) = self.gate.take() {
            let _ = gate.recv();
        }
        let events = self.events.clone();
        Ok(PreparedAction::Foreground(Box::new(move || {
            events.send("foreground").unwrap();
            Ok(())
        })))
    }
    fn finish(&mut self, result: Result<(), String>) -> OperationResult<ActionOutput> {
        self.events.send("finish").unwrap();
        result
            .map(|()| ActionOutput::Attach {
                state: demi_protocol::attach::LeaseState::Attached,
                detail: "lease retained".into(),
                command_failed: false,
            })
            .map_err(OperationError::Refused)
    }
}
impl Host for FakeHost {
    fn subscribe(&mut self, _: BTreeMap<AgentId, Cursor>) -> Result<Box<dyn Subscription>, String> {
        self.events.send("subscribe").unwrap();
        if let Some(gate) = self.subscribe_gate.take() {
            gate.recv().unwrap();
        }
        Ok(Box::new(FakeSubscription(None)))
    }
    fn snapshot(&mut self) -> Result<Snapshot, String> {
        self.events.send("snapshot").unwrap();
        Ok(snapshot(Vec::new()))
    }
    fn director_create(
        &mut self,
        name: String,
        _repo_keys: Vec<String>,
    ) -> OperationResult<SpawnResult> {
        self.events.send("director_create").unwrap();
        Ok(SpawnResult {
            id: "created-root".into(),
            name,
        })
    }
    fn board_read(&mut self, _: BoardRead) -> Result<BoardReadResult, String> {
        self.events.send("board_read").unwrap();
        Err("board read failed".into())
    }
    fn transcript(
        &mut self,
        _: &AgentId,
        _: Option<TranscriptPosition>,
    ) -> Result<TranscriptPage, String> {
        self.events.send("transcript").unwrap();
        Ok(page(vec![], None, None))
    }
    fn receipt_transport(&self) -> impl ReceiptTransport {
        FakeReceiptTransport {
            events: self.events.clone(),
            send_gate: self.send_gate.clone(),
            send_error: self.send_error.clone(),
        }
    }
    fn interrupt(&mut self, _: &AgentId, _: u32) -> OperationResult<InterruptResult> {
        self.events.send("interrupt").unwrap();
        Ok(InterruptResult::default())
    }
    fn dequeue(&mut self, _: &AgentId) -> OperationResult<InterruptResult> {
        self.events.send("dequeue").unwrap();
        Ok(InterruptResult::default())
    }
    fn stop(&mut self, _: &AgentId, mode: StopMode, _: u32) -> OperationResult<Lifecycle> {
        self.events.send("stop").unwrap();
        Ok(match mode {
            StopMode::Park => Lifecycle::Parked { auto: None },
            StopMode::Kill => Lifecycle::Stopped(demi_protocol::agent::StopReason::User),
        })
    }
    fn resume(
        &mut self,
        id: &AgentId,
        _repair: bool,
        _confirm: Option<WriterReview>,
    ) -> OperationResult<ResumeResult> {
        self.events.send("resume").unwrap();
        if id.0 == "agent-b" {
            Err(OperationError::Refused("the agent is running".into()))
        } else {
            Ok(ResumeResult::default())
        }
    }
    fn remove(
        &mut self,
        _: &AgentId,
        _: demi_protocol::history::RemoveWorkspace,
    ) -> OperationResult<demi_protocol::history::RemoveResult> {
        self.events.send("remove").unwrap();
        Err(OperationError::NotAttempted(
            "removal is unavailable".into(),
        ))
    }
    fn respond(&mut self, _: &RequestId, _: InteractionResponse) -> OperationResult<()> {
        Ok(())
    }
    fn commands(&mut self, _: &AgentId) -> Result<Vec<AgentCommand>, String> {
        Err("command discovery is unavailable".into())
    }
    fn configure(
        &mut self,
        _: &AgentId,
        _: Option<String>,
        _: Option<String>,
        _: Option<u32>,
    ) -> OperationResult<ConfigureResult> {
        Err(OperationError::NotAttempted(
            "model configuration is unavailable".into(),
        ))
    }
    fn models(&mut self, _: &AgentId) -> Result<ModelsResult, String> {
        Err("model discovery is unavailable".into())
    }
    fn scoped_models(&mut self, _: &AgentId) -> Result<ModelsResult, String> {
        Err("scoped model discovery is unavailable".into())
    }
    fn control(
        &mut self,
        _: &AgentId,
        _: AgentControl,
        _: Option<u32>,
    ) -> OperationResult<AgentControlResult> {
        Err(OperationError::NotAttempted(
            "session control is unavailable".into(),
        ))
    }
    fn action(&mut self, _: HostAction) -> Result<Box<dyn ActionJob>, String> {
        Ok(Box::new(FakeJob {
            events: self.events.clone(),
            gate: self.send_gate.lock().unwrap().take(),
        }))
    }
}

pub(super) fn page(
    entries: Vec<EventEnvelope>,
    at: Option<Cursor>,
    before: Option<TranscriptPosition>,
) -> TranscriptPage {
    let mut t = Transcript::default();
    for e in entries {
        if let AgentEvent::Update(u) = e.event {
            t.apply(e.at, &u);
        }
    }
    serde_json::from_value(json!({"entries":t.entries(),"cursor":at,"before":before,
        "unavailableLaunches":[]}))
    .unwrap()
}

#[cfg(feature = "integration-test-support")]
mod clipboard {
    use super::*;
    use demi_render::model::{Item, ItemBody};
    use std::sync::{OnceLock, mpsc};

    static CLIPBOARD_FILE: OnceLock<PathBuf> = OnceLock::new();

    pub fn use_file_clipboard(path: PathBuf) {
        CLIPBOARD_FILE.set(path).expect("set test clipboard once");
    }

    pub(in crate::app) fn file_clipboard() -> Option<Box<dyn TextClipboard>> {
        CLIPBOARD_FILE
            .get()
            .map(|path| Box::new(FileClipboard(path.clone())) as Box<dyn TextClipboard>)
    }

    struct FileClipboard(PathBuf);
    impl TextClipboard for FileClipboard {
        fn set_text(&mut self, text: String) -> Result<(), String> {
            std::fs::write(&self.0, text).map_err(|e| e.to_string())
        }
    }

    pub fn run_pty_child(path: PathBuf) {
        // This PTY entry does not pass through the demi-it multicall binary.
        super::use_test_artifact_opener(PathBuf::new());
        let text = format!("first {}\nsecond 界e\u{301}🙂", "wrapword ".repeat(9));
        let mut app = app();
        app.focus = Focus::Transcript;
        app.transcript.view = TranscriptView::new(vec![Item {
            id: 0,
            rev: 0,
            body: ItemBody::User(text),
        }]);
        app.clipboard = Some(Box::new(FileClipboard(path)));
        app.transcript.agent = app.selected.clone();
        app.transcript.hydration = Hydration::Ready(None);
        app.link.state = Link::Up;
        let (events, _rx) = mpsc::channel();
        let worker = Worker::start(FakeHost {
            events,
            subscribe_gate: None,
            send_gate: Default::default(),
            send_error: None,
        })
        .unwrap();
        let guard = TerminalGuard::enter().unwrap();
        let mut terminal = app.tty.screen().unwrap();
        app.event_loop(&mut terminal, &worker).unwrap();
        drop(guard);
        assert_eq!(app.editor.text(), "draft after copy");
    }
}
#[cfg(feature = "integration-test-support")]
pub(super) use clipboard::file_clipboard;
#[cfg(feature = "integration-test-support")]
pub use clipboard::{run_pty_child, use_file_clipboard};
