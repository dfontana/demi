use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, TrySendError};
use std::time::{Duration, Instant};

use crossterm::event::{
    self, Event, KeyCode as CrosstermKeyCode, KeyEvent, KeyModifiers, MouseEventKind,
};
use demi_editor::widget::EditorView;
use demi_editor::{Editor, Key, KeyCode, Outcome, SubmitKind};
use demi_protocol::agent::{AgentRow, HarnessId, Lifecycle, Role, RunStatus};
use demi_protocol::control::{
    AgentCommand, AgentControl, AgentControlResult, CommandAction, CompactResult, ConfigureResult,
    ModelsResult, SessionStats,
};
use demi_protocol::daemon::{
    Notification, NotificationSettings, SendMode, StopMode, TuiPresenceParams,
};
use demi_protocol::event::{AgentEvent, EventEnvelope, QueuedMessage, WidgetPlacement};
use demi_protocol::history::{TranscriptPage, TranscriptPosition};
use demi_protocol::ids::{AgentId, Cursor, RequestId};
use demi_protocol::interaction::{InteractionRequest, InteractionResponse, RequestBody};
use demi_protocol::meta::Origin;
use demi_protocol::transcript::Transcript;
use demi_render::graphics::Placement;
use demi_render::selection::{CopyRow, selected_cells, selected_text};
use demi_render::{Kitty, TranscriptView};
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, CrosstermBackend};
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use serde_json::{Value, json};

use crate::clipboard::{SystemClipboard, TextClipboard};
use crate::files::{self, AtToken, Entry, Query, Source};
use crate::graphics::{self, Images};
use crate::terminal::{TerminalGuard, input_key, with_terminal_suspended};
use crate::worker::{
    ActionEvent, Completion, Feed, Work, Worker, spawn_action, spawn_feed, spawn_listing,
};

const EVENT_POLL: Duration = Duration::from_millis(35);
const LEADER_TIMEOUT: Duration = Duration::from_secs(15);
const SPINNER_INTERVAL: Duration = Duration::from_millis(100);
const MAIL_PULSE_INTERVAL: Duration = Duration::from_millis(650);
const COPY_TOAST_DURATION: Duration = Duration::from_secs(2);
const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// How soon a lost subscription is retried.
const RECONNECT: Duration = Duration::from_millis(500);
/// Notifications applied per loop turn, so keys stay responsive in a burst.
const NOTES_PER_TURN: usize = 4096;
/// The revision of a configure that has no draft to clear (shift+tab).
const NO_DRAFT: u64 = u64::MAX;
/// Submitted messages remembered per agent for Up/Down recall.
const HISTORY: usize = 100;
/// Rows the slash-command popup shows at once.
const SLASH_ROWS: usize = 8;
/// Secondary text and idle borders: the theme's foreground, dimmed, which
/// reads on light and dark themes alike (ANSI dark gray does not).
const MUTED: Style = Style::new().add_modifier(Modifier::DIM);
/// Shown while a slash input waits for the agent's command catalog.
const SLASH_WAITING: &str = "Loading slash commands…; the command runs once they arrive";
/// `@` popup hints; they clear once the popup moves on.
const PATH_CHOICE: &str = "Several paths; type to filter or choose with ↑/↓";
const PATH_WAITING: &str = "No path to complete yet";

/// Agent rows and the open inbox, fetched once per subscription; pushed
/// rows and request events keep them current afterwards.
#[derive(Debug, Default)]
pub struct Snapshot {
    pub agents: Vec<AgentRow>,
    pub requests: Vec<InteractionRequest>,
    pub notification_settings: NotificationSettings,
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
    fn respond(&mut self, id: &RequestId, response: InteractionResponse) -> Result<(), String>;
    fn commands(&mut self, _id: &AgentId) -> Result<Vec<AgentCommand>, String> {
        Err("command discovery is unavailable".into())
    }
    fn compact(
        &mut self,
        _id: &AgentId,
        _instructions: Option<String>,
    ) -> Result<CompactResult, String> {
        Err("compaction is unavailable".into())
    }
    fn configure(
        &mut self,
        _id: &AgentId,
        _model: Option<String>,
        _thinking: Option<String>,
    ) -> Result<ConfigureResult, String> {
        Err("model configuration is unavailable".into())
    }
    fn models(&mut self, _id: &AgentId) -> Result<ModelsResult, String> {
        Err("model discovery is unavailable".into())
    }
    fn control(
        &mut self,
        _id: &AgentId,
        _action: AgentControl,
    ) -> Result<AgentControlResult, String> {
        Err("session control is unavailable".into())
    }
    /// Create the job for an action without blocking: it is called on the
    /// host worker thread, and the job then runs on its own thread and transport.
    fn action(&mut self, action: HostAction) -> Result<Box<dyn ActionJob>, String>;
    /// Report which agent is selected and whether Demi currently occupies the
    /// terminal. The server scopes this state to the TUI connection.
    fn presence(&mut self, _presence: TuiPresenceParams) -> Result<(), String> {
        Ok(())
    }
}

/// A host action that may wait, e.g. attach waiting for a turn to settle.
/// Pushed updates, hydration and interrupts continue meanwhile.
pub trait ActionJob: Send {
    /// May block. Only the returned interactive foreground command runs with
    /// the terminal suspended.
    fn prepare(&mut self) -> Result<ForegroundAction, String>;
    /// Called once with the foreground command's result, without retries
    /// (e.g. the lease notification). Returns the status-line message.
    fn finish(&mut self, result: Result<(), String>) -> Result<String, String>;
}

pub type ForegroundAction = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// A foreground command handed back by the action thread.
struct Foreground {
    action: ForegroundAction,
    done: Sender<Result<(), String>>,
}

/// At most one host action at a time. `request` is not yet sent to the
/// worker; `events` arrive from the action's own thread.
struct PendingAction {
    agent: AgentId,
    request: Option<HostAction>,
    events: Option<Receiver<ActionEvent>>,
    ready: bool,
}

/// The focused agent's transcript: fetched once, then kept by events.
#[derive(Debug, PartialEq)]
enum Hydration {
    /// A page is wanted or in flight; pushed events wait here meanwhile.
    Loading(Vec<EventEnvelope>),
    /// `cursor`: the last event applied, so replays and pushes dedupe.
    Ready(Option<Cursor>),
}

/// The push connection.
#[derive(Debug, PartialEq)]
enum Link {
    /// Subscribe at this instant.
    Down(Instant),
    Subscribing,
    Up,
}

#[derive(Default)]
struct AgentDraft {
    text: String,
    revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Tree,
    Transcript,
    Input,
    Inbox,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickerKind {
    Model,
    Thinking,
}

struct Picker {
    agent: AgentId,
    kind: PickerKind,
    models: ModelsResult,
    index: usize,
    revision: u64,
}

/// `@` completion candidates for one source.
enum Listing {
    Loading(Receiver<Result<Vec<Entry>, String>>),
    Ready(Vec<Entry>),
    Failed(String),
}

/// What the `@` popup shows.
enum AtState {
    Loading,
    Failed(String),
    Ready(Vec<Entry>),
}

/// Frozen visible viewport: cancel rather than retarget after reflow or scrolling.
struct TranscriptDrag {
    rows: Vec<CopyRow>,
    rect: Rect,
    scroll: usize,
    agent: Option<AgentId>,
    anchor: (usize, usize),
    end: (usize, usize),
    selectable: bool,
    moved: bool,
}

impl TranscriptDrag {
    fn endpoint(&self, x: u16, y: u16) -> (usize, usize) {
        let last = self.rows.len().saturating_sub(1);
        if y < self.rect.y {
            return (0, 0);
        }
        if usize::from(y - self.rect.y) > last {
            return (last, usize::MAX);
        }
        (
            usize::from(y - self.rect.y),
            usize::from(x.saturating_sub(self.rect.x)),
        )
    }
}

struct App {
    agents: Vec<AgentRow>,
    requests: Vec<InteractionRequest>,
    selected: Option<AgentId>,
    editor_agent: Option<AgentId>,
    drafts: HashMap<AgentId, AgentDraft>,
    commands: HashMap<AgentId, Vec<AgentCommand>>,
    commands_due: bool,
    /// A slash input submitted before its agent's catalog arrived. It runs
    /// against the catalog once loaded if the draft is still unchanged, so a
    /// built-in never reaches the model as prompt text.
    deferred_slash: Option<(AgentId, String, SendMode, u64)>,
    picker: Option<Picker>,
    focus: Focus,
    prior_focus: Focus,
    editor: Editor,
    inbox_editor: Editor,
    transcript: TranscriptView,
    transcript_agent: Option<AgentId>,
    /// The focused agent's entries (the protocol reducer over the page
    /// fetched plus pushed events); `transcript` renders them.
    model: Transcript,
    model_changed: bool,
    hydration: Hydration,
    hydrate_due: bool,
    /// Where the preceding page ends; `None` when there is no older history.
    older: Option<TranscriptPosition>,
    older_due: bool,
    link: Link,
    feed: Option<Receiver<Feed>>,
    lists_due: bool,
    /// The list RPC is in flight; pushes wait until its baseline is installed.
    snapshot_inflight: bool,
    snapshot_notifications: Vec<Notification>,
    collapsed: HashSet<AgentId>,
    tree_scroll: usize,
    inbox_index: usize,
    inbox_request: Option<RequestId>,
    inbox_scroll: usize,
    /// The wheel moved the inbox list without changing its selection.
    inbox_free_scroll: bool,
    inbox_detail_open: bool,
    prompt_scroll: u16,
    choice_index: usize,
    choice_scroll: usize,
    editor_revision: u64,
    inbox_revision: u64,
    pending: Option<Work>,
    busy: bool,
    mutation_pending: bool,
    spinner_frame: usize,
    spinner_next_tick: Option<Instant>,
    mail_pulse_frame: bool,
    mail_pulse_next_tick: Option<Instant>,
    action: Option<PendingAction>,
    interrupt_during_attach: bool,
    dirty: bool,
    leader_deadline: Option<Instant>,
    /// A kill waiting for `y`, and the prompt asking for it. Any other key,
    /// a click, a paste, or another status message cancels it.
    confirm_kill: Option<(AgentId, String)>,
    help: bool,
    /// First row of the single-column help overlay on narrow terminals.
    help_scroll: u16,
    /// The wheel moved the tree's viewport on its own: drawing leaves it
    /// there instead of snapping back to the selection until the next key
    /// or click.
    tree_free_scroll: bool,
    /// Open requests already seen; `None` until the first snapshot, so
    /// questions that were open at startup do not ring.
    known_requests: Option<HashSet<RequestId>>,
    bell: bool,
    bell_enabled: bool,
    visible: bool,
    reported_presence: Option<TuiPresenceParams>,
    title_request_count: Option<usize>,
    connected: bool,
    status: String,
    previous_transcript_max: usize,
    tree_rect: Rect,
    inbox_list_rect: Rect,
    inbox_detail_rect: Rect,
    /// The last draw used the narrow layout, where one main pane shows at a
    /// time: the agent tree or inbox when focused, otherwise the transcript.
    narrow: bool,
    /// The last draw hid the transcript behind another narrow pane, so
    /// `transcript_inner` is stale and must not take clicks.
    transcript_hidden: bool,
    transcript_inner: Rect,
    transcript_drag: Option<TranscriptDrag>,
    copied_until: Option<Instant>,
    clipboard: Box<dyn TextClipboard>,
    input_rect: Rect,
    /// The highlighted row of the slash-command popup, and whether the
    /// owner chose it (↑/↓ or a click) rather than it being the default.
    slash_index: usize,
    slash_chosen: bool,
    /// Where the popup was drawn and its first row's match index.
    slash_popup: Option<(Rect, usize)>,
    /// The draft revision of a picker load started by typing a space.
    picker_load: Option<u64>,
    /// A command submitted while that load was in flight; it runs instead.
    submit_after_picker: Option<(AgentId, String, SendMode, u64)>,
    /// What the owner submitted to each agent this session, oldest first,
    /// and the entry Up/Down is showing (only while the editor still holds it).
    history: HashMap<AgentId, Vec<String>>,
    history_pos: Option<(AgentId, usize)>,
    /// `@` completion: the home `~/` means, the directory the TUI started in
    /// (the director's own cwd is empty, so it completes from here), listings
    /// by source (kept only while the popup is open), the last ranking, and
    /// the agent and draft revision Esc closed the popup at.
    home: Option<PathBuf>,
    launch_dir: Option<PathBuf>,
    listings: HashMap<Source, Listing>,
    at_ranked: Option<(Query, Vec<Entry>)>,
    at_dismissed: Option<(Option<AgentId>, u64)>,
    quit: bool,
    redraw_after_external: bool,
    /// The terminal confirmed kitty graphics at startup; `None` keeps every
    /// image and diagram as text, and nothing graphical is written.
    kitty: Option<Kitty>,
    /// Images the terminal holds, and what the last frame needs: the
    /// transcript's visible images and every id its layout uses (`None` when
    /// the transcript wasn't drawn).
    images: Images,
    frame_images: Vec<Arc<Placement>>,
    frame_live: Option<HashSet<u32>>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            agents: Vec::new(),
            requests: Vec::new(),
            selected: None,
            editor_agent: None,
            drafts: HashMap::new(),
            commands: HashMap::new(),
            commands_due: false,
            deferred_slash: None,
            picker: None,
            focus: Focus::Tree,
            prior_focus: Focus::Tree,
            editor: Editor::default(),
            inbox_editor: Editor::default(),
            transcript: TranscriptView::default(),
            transcript_agent: None,
            model: Transcript::default(),
            model_changed: false,
            hydration: Hydration::Loading(Vec::new()),
            hydrate_due: false,
            older: None,
            older_due: false,
            link: Link::Down(Instant::now()),
            feed: None,
            lists_due: false,
            snapshot_inflight: false,
            snapshot_notifications: Vec::new(),
            collapsed: HashSet::new(),
            tree_scroll: 0,
            inbox_index: 0,
            inbox_request: None,
            inbox_scroll: 0,
            inbox_free_scroll: false,
            inbox_detail_open: false,
            prompt_scroll: 0,
            choice_index: 0,
            choice_scroll: 0,
            editor_revision: 0,
            inbox_revision: 0,
            pending: None,
            busy: false,
            mutation_pending: false,
            spinner_frame: 0,
            spinner_next_tick: None,
            mail_pulse_frame: false,
            mail_pulse_next_tick: None,
            action: None,
            interrupt_during_attach: false,
            dirty: true,
            leader_deadline: None,
            confirm_kill: None,
            help: false,
            help_scroll: 0,
            tree_free_scroll: false,
            known_requests: None,
            bell: false,
            bell_enabled: true,
            visible: true,
            reported_presence: None,
            title_request_count: None,
            connected: false,
            status: "Connecting to demid…".into(),
            previous_transcript_max: 0,
            tree_rect: Rect::default(),
            inbox_list_rect: Rect::default(),
            inbox_detail_rect: Rect::default(),
            narrow: false,
            transcript_hidden: false,
            transcript_inner: Rect::default(),
            transcript_drag: None,
            copied_until: None,
            clipboard: Box::<SystemClipboard>::default(),
            input_rect: Rect::default(),
            slash_index: 0,
            slash_chosen: false,
            slash_popup: None,
            picker_load: None,
            submit_after_picker: None,
            history: HashMap::new(),
            history_pos: None,
            home: std::env::var_os("HOME").map(PathBuf::from),
            launch_dir: std::env::current_dir().ok(),
            listings: HashMap::new(),
            at_ranked: None,
            at_dismissed: None,
            quit: false,
            redraw_after_external: false,
            kitty: None,
            images: Images::default(),
            frame_images: Vec::new(),
            frame_live: None,
        }
    }
}

/// Run the TUI until `q` is pressed in the tree. A normal quit never stops
/// agents; the daemon and shims continue independently.
pub fn run(host: impl Host + Send + 'static) -> Result<(), String> {
    prewarm_common_syntax();
    let notice = {
        let _guard = TerminalGuard::enter().map_err(|e| format!("terminal setup: {e}"))?;
        let (kitty, late_reply) = graphics::startup();
        if kitty.is_some() {
            std::thread::spawn(demi_render::mermaid::prewarm);
        }
        let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))
            .map_err(|e| format!("terminal backend: {e}"))?;
        let worker = Worker::start(host)?;
        let mut app = App {
            kitty,
            ..App::default()
        };
        app.event_loop(&mut terminal, &worker, late_reply)?;
        app.exit_notice()
    };
    if let Some(notice) = notice {
        eprintln!("{notice}");
    }
    Ok(())
}

impl App {
    fn presence(&self) -> TuiPresenceParams {
        TuiPresenceParams {
            visible: self.visible,
            focused_agent_id: self.selected.clone(),
        }
    }

    fn send_presence_now(&mut self, worker: &Worker) {
        let presence = self.presence();
        if worker
            .commands
            .send(Work::Presence(presence.clone()))
            .is_ok()
        {
            self.reported_presence = Some(presence);
        }
    }

    fn run_external_editor(
        &mut self,
        text: &str,
        worker: Option<&Worker>,
    ) -> Result<String, String> {
        self.visible = false;
        self.reported_presence = None;
        self.title_request_count = None;
        if let Some(worker) = worker {
            self.send_presence_now(worker);
        }
        let result = external_edit(text);
        self.visible = true;
        self.reported_presence = None;
        self.images.forget();
        result
    }

    /// Writes the image transmissions and deletions the last drawn frame
    /// needs; a no-op unless the terminal confirmed kitty graphics.
    fn flush_images(&mut self, out: &mut impl Write) -> io::Result<()> {
        let visible = std::mem::take(&mut self.frame_images);
        let live = self.frame_live.take();
        if self.kitty.is_none() {
            return Ok(());
        }
        self.images.sync(&visible, live.as_ref(), out)
    }

    fn update_title(&mut self, backend: &mut CrosstermBackend<io::Stdout>) -> Result<(), String> {
        let count = self.requests.len();
        if self.title_request_count == Some(count) {
            return Ok(());
        }
        let title = format!("\x1b]2;demi ({count})\x1b\\");
        backend
            .write_all(title.as_bytes())
            .and_then(|()| Write::flush(backend))
            .map_err(|e| format!("set terminal title: {e}"))?;
        self.title_request_count = Some(count);
        Ok(())
    }

    fn should_ring_for(&self, agent: &AgentId) -> bool {
        self.bell_enabled && self.visible && self.selected.as_ref() != Some(agent)
    }

    /// The footer spinner runs while a TUI request is pending, or while the
    /// focused agent or a director is working. Rows count only while
    /// connected and after the reconnect snapshot, so stale rows never spin.
    fn spinner_active(&self) -> bool {
        let pending = self.mutation_pending || self.action.as_ref().is_some_and(|a| !a.ready);
        let fresh = self.connected && !self.lists_due && !self.snapshot_inflight;
        pending
            || fresh
                && self.agents.iter().any(|row| {
                    (row.role == Role::Director || self.selected.as_ref() == Some(&row.id))
                        && working(row)
                })
    }

    /// Advance the compact footer spinner from a supplied monotonic instant.
    /// Returns true only when a visible frame changed; idle calls are inert.
    fn tick_spinner(&mut self, now: Instant) -> bool {
        if !self.spinner_active() {
            self.spinner_next_tick = None;
            self.spinner_frame = 0;
            return false;
        }
        let Some(next) = self.spinner_next_tick else {
            self.spinner_next_tick = Some(now + SPINNER_INTERVAL);
            return false;
        };
        if now < next {
            return false;
        }
        self.spinner_frame = (self.spinner_frame + 1) % SPINNER_FRAMES.len();
        self.spinner_next_tick = Some(now + SPINNER_INTERVAL);
        true
    }

    fn spinner_glyph(&self) -> Option<&'static str> {
        self.spinner_active()
            .then(|| SPINNER_FRAMES[self.spinner_frame])
    }

    fn mail_pulse_active(&self) -> bool {
        !self.requests.is_empty()
            && self.link == Link::Up
            && self.connected
            && !self.lists_due
            && !self.snapshot_inflight
    }

    /// Pulse the inbox glyph independently of the work throbber. Requests only
    /// animate after a fresh snapshot, so disconnected/stale rows do not imply
    /// that the saved request state is current.
    fn tick_mail_pulse(&mut self, now: Instant) -> bool {
        if !self.mail_pulse_active() {
            self.mail_pulse_next_tick = None;
            let changed = std::mem::replace(&mut self.mail_pulse_frame, false);
            return changed;
        }
        let Some(next) = self.mail_pulse_next_tick else {
            self.mail_pulse_next_tick = Some(now + MAIL_PULSE_INTERVAL);
            return false;
        };
        if now < next {
            return false;
        }
        self.mail_pulse_frame = !self.mail_pulse_frame;
        self.mail_pulse_next_tick = Some(now + MAIL_PULSE_INTERVAL);
        true
    }

    fn expire_copy_toast(&mut self, now: Instant) -> bool {
        if self.copied_until.is_some_and(|until| now >= until) {
            self.copied_until = None;
            return true;
        }
        false
    }

    fn mail_style(&self) -> Style {
        if self.requests.is_empty() {
            MUTED
        } else if self.mail_pulse_frame {
            Style::default().fg(Color::Magenta).bold()
        } else {
            Style::default().fg(Color::Yellow).bold()
        }
    }

    fn event_loop(
        &mut self,
        terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
        worker: &Worker,
        mut late_reply: graphics::LateReply,
    ) -> Result<(), String> {
        loop {
            if let Some(foreground) = self.pump(worker) {
                self.visible = false;
                self.reported_presence = None;
                self.send_presence_now(worker);
                let result = with_terminal_suspended(foreground.action)
                    .map_err(|e| format!("suspend terminal: {e}"))?;
                let _ = foreground.done.send(result);
                self.images.forget();
                self.visible = true;
                self.reported_presence = None;
                self.title_request_count = None;
                self.status = "Foreground command returned; confirming with demid…".into();
                self.dirty = true;
                repaint_all(terminal).map_err(|e| format!("redraw after host action: {e}"))?;
            }
            self.drain_feed();
            self.update_title(terminal.backend_mut())?;
            if std::mem::take(&mut self.bell) {
                let backend = terminal.backend_mut();
                backend
                    .write_all(b"\x07")
                    .and_then(|()| Write::flush(backend))
                    .map_err(|e| format!("ring bell: {e}"))?;
            }
            if std::mem::take(&mut self.model_changed) {
                self.transcript.sync(self.model.entries());
                self.dirty = true;
            }
            let now = Instant::now();
            self.dirty |= self.expire_leader(now);
            self.dirty |= self.tick_spinner(now);
            self.dirty |= self.tick_mail_pulse(now);
            self.dirty |= self.expire_copy_toast(now);
            if self.dirty {
                // Images go out inside the draw, before ratatui flushes the
                // rows that show them (same stdout, so in order).
                let mut images = Ok(());
                terminal
                    .draw(|frame| {
                        self.draw(frame);
                        images = self.flush_images(&mut io::stdout());
                    })
                    .map_err(|e| format!("draw TUI: {e}"))?;
                images.map_err(|e| format!("draw images: {e}"))?;
                self.dirty = false;
            }

            let mut events = late_reply.expire(Instant::now());
            if events.is_empty() {
                if !event::poll(EVENT_POLL).map_err(|e| format!("read terminal event: {e}"))? {
                    continue;
                }
                let event = event::read().map_err(|e| format!("read terminal event: {e}"))?;
                events = late_reply.feed(event);
            }
            for event in events {
                self.dirty = true;
                match event {
                    Event::Key(key) => {
                        if let Some(action) = self.key_with_worker(key, Some(worker)) {
                            self.start_action(action);
                        }
                        if self.quit {
                            self.visible = false;
                            self.send_presence_now(worker);
                            return Ok(());
                        } else if self.redraw_after_external {
                            self.redraw_after_external = false;
                            repaint_all(terminal)
                                .map_err(|e| format!("redraw after external command: {e}"))?;
                        }
                    }
                    Event::Mouse(mouse) => self.mouse(mouse.kind, mouse.column, mouse.row),
                    Event::Paste(text) => self.paste(&text),
                    // A font-size change resizes the cells: re-fit the images.
                    // ratatui clears the screen on resize (`ESC[2J`, which kitty
                    // says clears images), so the visible ones are sent again.
                    Event::Resize(_, _) if self.kitty.is_some() => {
                        self.transcript_drag = None;
                        self.kitty = Some(graphics::kitty_cells());
                        self.images.forget();
                    }
                    Event::Resize(_, _) => {
                        self.transcript_drag = None;
                    }
                    _ => {}
                }
            }
        }
    }

    fn start_action(&mut self, action: HostAction) {
        self.transcript_drag = None;
        let HostAction::Attach(agent) = &action;
        if let Some(pending) = &self.action {
            self.status = format!(
                "attach: {} is already pending; not started again",
                self.agent_name(&pending.agent)
            );
            return;
        }
        self.status = format!(
            "attach: waiting for {}'s turn to settle — ctrl+c interrupts it",
            self.agent_name(agent)
        );
        self.action = Some(PendingAction {
            agent: agent.clone(),
            request: Some(action),
            events: None,
            ready: false,
        });
    }

    fn agent_name(&self, id: &AgentId) -> String {
        self.agents
            .iter()
            .find(|r| &r.id == id)
            .map_or_else(|| id.0.clone(), |r| r.name.clone())
    }

    /// Printed after the terminal is restored when `q` left an attach behind.
    fn exit_notice(&self) -> Option<String> {
        let pending = self.action.as_ref()?;
        let name = self.agent_name(&pending.agent);
        Some(if pending.ready {
            format!(
                "demi: quit before demid confirmed the attach to {name}; the lease stays with that session. Run `demi attach {name}` to reach it."
            )
        } else {
            format!(
                "demi: quit while the attach to {name} was waiting for its turn to settle. demid keeps the handoff (lease `releasing`) and, once the turn settles, starts {name}'s own TUI under zmx; `demi attach {name}` then reaches it with the same lease. Until then a new attach reports the handoff in progress. If demid restarts first, it keeps waiting for the turn to settle; `demi attach {name}` reaches the same lease once ready."
            )
        })
    }
}

/// Force the next draw to repaint every cell after the terminal was handed to
/// another program. Unlike `Terminal::clear`, this never queries the cursor
/// position, which can stall or fail on a terminal that does not answer.
fn repaint_all(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> io::Result<()> {
    terminal.backend_mut().clear_region(ClearType::All)?;
    // Each swap resets the buffer it makes current, so two reset both.
    terminal.swap_buffers();
    terminal.swap_buffers();
    Ok(())
}

fn prewarm_common_syntax() {
    // two-face's SyntaxSet and common grammar first-use work are initialized
    // away from the UI thread. Timings and exclusions are documented in the
    // crate README; this deliberately makes no first-paint budget claim.
    let _ = std::thread::Builder::new()
        .name("demi-syntax-prewarm".into())
        .spawn(|| {
            for (source, language) in [
                ("fn main() {}\n", "rust"),
                ("const answer: number = 42;\n", "typescript"),
                ("print('hello')\n", "python"),
                ("echo hello\n", "bash"),
            ] {
                let _ = demi_render::highlight::highlight(source, language);
            }
        });
}

impl App {
    fn apply_snapshot(&mut self, result: Result<Snapshot, String>) {
        match result {
            Ok(mut snapshot) => {
                let known_requests = self.known_requests.take();
                snapshot.requests.sort_by_key(|r| r.created_at);
                self.dirty |= self.agents != snapshot.agents || self.requests != snapshot.requests;
                self.agents = snapshot.agents;
                self.requests = snapshot.requests;
                self.bell_enabled = snapshot.notification_settings.bell;
                self.agents_changed();
                self.requests_changed();
                self.snapshot_inflight = false;
                for notification in std::mem::take(&mut self.snapshot_notifications) {
                    self.notify(notification);
                }
                let current_requests: HashSet<_> =
                    self.requests.iter().map(|r| r.id.clone()).collect();
                if let Some(known) = known_requests {
                    let new_agents: Vec<AgentId> = self
                        .requests
                        .iter()
                        .filter(|request| !known.contains(&request.id))
                        .map(|request| request.agent_id.clone())
                        .collect();
                    for agent in new_agents {
                        self.bell |= self.should_ring_for(&agent);
                    }
                }
                self.known_requests = Some(current_requests);
            }
            Err(error) => {
                self.snapshot_inflight = false;
                self.snapshot_notifications.clear();
                self.lost(format!("Disconnected: {error}; reconnecting…"));
            }
        }
    }

    /// The subscription is gone: subscribe again from the last cursor.
    fn lost(&mut self, status: String) {
        self.feed = None;
        if self.link != Link::Subscribing {
            self.link = Link::Down(Instant::now() + RECONNECT);
        }
        self.lists_due = false;
        self.dirty |= self.connected || self.status != status;
        self.connected = false;
        self.status = status;
    }

    fn agents_changed(&mut self) {
        if self
            .selected
            .as_ref()
            .is_none_or(|id| !self.agents.iter().any(|r| &r.id == id))
        {
            self.selected = self
                .agents
                .iter()
                .find(|row| row.role == Role::Director)
                .or_else(|| self.agents.first())
                .map(|row| row.id.clone());
        }
        self.sync_editor_agent();
        self.commands
            .retain(|id, _| self.agents.iter().any(|agent| &agent.id == id));
        self.clamp_tree_scroll();
    }

    fn requests_changed(&mut self) {
        self.clamp_inbox();
    }

    /// Rings for open questions not seen before. The first list only marks
    /// what is already open; pushes before it don't count.
    fn note_requests(&mut self, from_list: bool) {
        if self.known_requests.is_none() && !from_list {
            return;
        }
        let ids: HashSet<RequestId> = self.requests.iter().map(|r| r.id.clone()).collect();
        if let Some(known) = &self.known_requests {
            let new_agents: Vec<AgentId> = self
                .requests
                .iter()
                .filter(|request| !known.contains(&request.id))
                .map(|request| request.agent_id.clone())
                .collect();
            for agent in new_agents {
                self.bell |= self.should_ring_for(&agent);
            }
        }
        self.known_requests = Some(ids);
    }

    fn reset_transcript(&mut self) {
        self.transcript_drag = None;
        self.copied_until = None;
        self.transcript = TranscriptView::default();
        self.transcript.graphics = self.kitty;
        self.transcript_agent = None;
        self.model = Transcript::default();
        self.model_changed = false;
        self.hydration = Hydration::Loading(Vec::new());
        self.hydrate_due = false;
        self.older = None;
        self.older_due = false;
        self.previous_transcript_max = 0;
        self.dirty = true;
    }

    /// Fetch the newest page again; events meanwhile wait for it.
    fn rehydrate(&mut self) {
        self.hydration = Hydration::Loading(Vec::new());
        self.hydrate_due = true;
        self.older_due = false;
    }

    /// Where to resume the focused agent's events after a reconnect.
    fn since(&self) -> BTreeMap<AgentId, Cursor> {
        let zero = Cursor {
            launch: 0,
            seq: 0,
            idx: 0,
        };
        match (&self.transcript_agent, &self.hydration) {
            (Some(id), Hydration::Ready(cursor)) => {
                BTreeMap::from([(id.clone(), cursor.unwrap_or(zero))])
            }
            _ => BTreeMap::new(),
        }
    }

    fn drain_feed(&mut self) {
        let mut ended = None;
        let mut any = false;
        if let Some(feed) = &self.feed {
            let mut notes = Vec::new();
            while notes.len() < NOTES_PER_TURN {
                match feed.try_recv() {
                    Ok(Feed::Note(n)) => notes.push(n),
                    Ok(Feed::Closed(e)) => {
                        ended = Some(format!("Disconnected: {e}; reconnecting…"));
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        ended = Some("Disconnected; reconnecting…".into());
                        break;
                    }
                }
            }
            any = !notes.is_empty();
            for n in notes {
                if n == Notification::Lagged {
                    // Not a lost daemon: resubscribe at once.
                    self.feed = None;
                    self.link = Link::Down(Instant::now());
                    break;
                }
                self.notify(n);
            }
        }
        if any {
            self.note_requests(false);
        }
        if let Some(status) = ended {
            self.lost(status);
        }
    }

    fn notify(&mut self, n: Notification) {
        if self.snapshot_inflight {
            self.snapshot_notifications.push(n);
            return;
        }
        match n {
            Notification::Event(e) => self.event(e),
            Notification::Row(row) => {
                match self.agents.iter_mut().find(|r| r.id == row.id) {
                    Some(old) if *old == row => return,
                    Some(old) => *old = row,
                    None => self.agents.push(row),
                }
                self.agents_changed();
                self.dirty = true;
            }
            Notification::RowRemoved(p) => {
                self.agents.retain(|r| r.id != p.id);
                self.requests.retain(|r| r.agent_id != p.id);
                self.agents_changed();
                self.requests_changed();
                self.dirty = true;
            }
            Notification::Resync(p) => {
                if self.transcript_agent.as_ref() == Some(&p.id) {
                    self.status = "Event history unavailable; refreshing transcript…".into();
                    self.dirty = true;
                    self.rehydrate();
                }
            }
            // Bridge-only pushes; the TUI never subscribes to them.
            Notification::Lagged
            | Notification::DeliveriesClaim(_)
            | Notification::RequestsClaim(_) => {}
        }
    }

    fn event(&mut self, e: EventEnvelope) {
        match &e.event {
            AgentEvent::InteractionOpen(req) => {
                if !self.requests.iter().any(|r| r.id == req.id) {
                    let at = self
                        .requests
                        .partition_point(|r| r.created_at <= req.created_at);
                    self.requests.insert(at, req.clone());
                    self.requests_changed();
                    self.dirty = true;
                }
            }
            AgentEvent::InteractionClose { request_id, .. }
                if self.requests.iter().any(|r| &r.id == request_id) =>
            {
                self.requests.retain(|r| &r.id != request_id);
                self.requests_changed();
                self.dirty = true;
            }
            _ => {}
        }
        if self.transcript_agent.as_ref() != Some(&e.agent_id) {
            return;
        }
        match &mut self.hydration {
            Hydration::Loading(buffer) => buffer.push(e),
            Hydration::Ready(cursor) => {
                if cursor.is_some_and(|c| e.cursor <= c) {
                    return;
                }
                *cursor = Some(e.cursor);
                self.apply_event(e);
            }
        }
    }

    /// One new event for the focused transcript (already deduplicated).
    fn apply_event(&mut self, e: EventEnvelope) {
        match e.event {
            AgentEvent::Update(u) => {
                self.model.apply(e.at, &u);
                self.model_changed = true;
            }
            AgentEvent::Hydrated => self.rehydrate(),
            _ => {}
        }
    }

    fn hydrated(&mut self, before: Option<TranscriptPosition>, page: TranscriptPage) {
        let unavailable = (!page.unavailable_launches.is_empty()).then(|| {
            format!(
                "History unavailable for launches {:?} (logs expired)",
                page.unavailable_launches
            )
        });
        if before.is_some() {
            // An older page: only onto the history it was asked for.
            if !matches!(self.hydration, Hydration::Ready(_)) || self.older != before {
                return;
            }
            let added = page.transcript.entries.len();
            let width = self.transcript_inner.width as usize;
            let rows = self.transcript.layout(width).len();
            self.model.prepend(&page.transcript.entries);
            self.older = page.before;
            self.transcript.expanded = self
                .transcript
                .expanded
                .iter()
                .map(|i| i + added as u64)
                .collect();
            self.transcript.focused = self.transcript.focused.map(|i| i + added as u64);
            self.transcript.sync(self.model.entries());
            let grown = self.transcript.layout(width).len().saturating_sub(rows);
            self.transcript.scroll += grown;
            self.previous_transcript_max += grown;
            self.status = unavailable.unwrap_or_else(|| {
                if self.older.is_some() {
                    format!("Loaded {added} older entries")
                } else {
                    "Start of history".into()
                }
            });
            self.dirty = true;
            return;
        }
        // A resync/reconnect arrived after this fetch started. The next
        // queued fetch must cover it; do not install the now-stale page.
        if self.hydrate_due {
            return;
        }
        let Hydration::Loading(buffer) = &mut self.hydration else {
            return;
        };
        let buffer = std::mem::take(buffer);
        self.transcript.expanded.clear();
        self.transcript.focused = None;
        self.transcript.scroll = 0;
        self.previous_transcript_max = 0;
        self.model = Transcript::from_entries(page.transcript.entries);
        self.older = page.before;
        self.hydration = Hydration::Ready(page.transcript.cursor);
        self.model_changed = true;
        for e in buffer {
            self.event(e);
        }
        if let Some(notice) = unavailable {
            self.status = notice;
            self.dirty = true;
        }
    }

    fn queue(&mut self, work: Work) -> bool {
        if self.mutation_pending {
            self.status = "Action pending; not sent again. Draft retained.".into();
            return false;
        }
        self.pending = Some(work);
        self.mutation_pending = true;
        self.status = "Action pending; draft retained until confirmed".into();
        true
    }

    fn queue_lifecycle(&mut self, work: Work, status: String) {
        if self.mutation_pending {
            self.status = "Another action is in progress; try again".into();
        } else if self.queue(work) {
            self.status = status;
        }
    }

    fn pump(&mut self, worker: &Worker) -> Option<Foreground> {
        self.sync_editor_agent();
        self.refresh_listings();
        if let Some(foreground) = self.action_event() {
            return Some(foreground);
        }
        if let Ok(reply) = worker.replies.try_recv() {
            self.busy = false;
            self.dirty = true;
            self.complete(reply);
        }
        if self.transcript_agent != self.selected {
            self.reset_transcript();
            self.transcript_agent = self.selected.clone();
            self.hydrate_due = self.selected.is_some() && self.link == Link::Up;
        }
        if self.busy {
            return None;
        }
        let work = if let Some(work) = self.pending.take() {
            Some(work)
        } else if let Some(action) = self.action.as_mut().and_then(|a| a.request.take()) {
            Some(Work::Action(action))
        } else if self.mutation_pending {
            None
        } else if matches!(self.link, Link::Down(at) if Instant::now() >= at) {
            self.link = Link::Subscribing;
            Some(Work::Subscribe(self.since()))
        } else if self.link != Link::Up {
            None
        } else if self.reported_presence.as_ref() != Some(&self.presence()) {
            Some(Work::Presence(self.presence()))
        } else if std::mem::take(&mut self.lists_due) {
            Some(Work::Snapshot)
        } else if self.commands_due
            && let Some(id) = self.selected.clone()
        {
            self.commands_due = false;
            Some(Work::Commands(id))
        } else if self.hydrate_due && self.selected.is_some() {
            self.hydrate_due = false;
            self.selected
                .clone()
                .map(|id| Work::Hydrate { id, before: None })
        } else if std::mem::take(&mut self.older_due) && self.older.is_some() {
            self.selected.clone().map(|id| Work::Hydrate {
                id,
                before: self.older,
            })
        } else {
            None
        };
        if let Some(work) = work {
            let snapshot = matches!(&work, Work::Snapshot);
            match worker.commands.try_send(work) {
                Ok(()) => {
                    self.busy = true;
                    if snapshot {
                        self.snapshot_inflight = true;
                    }
                }
                Err(error) => {
                    self.mutation_pending = false;
                    let (TrySendError::Full(work) | TrySendError::Disconnected(work)) = error;
                    if matches!(work, Work::Action(_)) {
                        self.action = None;
                    }
                    if matches!(work, Work::Commands(_)) {
                        self.commands_due = true;
                    }
                    self.report(Err("Host worker unavailable".into()));
                }
            }
        }
        None
    }

    fn subscribed(&mut self, result: Result<Box<dyn Subscription>, String>) {
        match result.and_then(spawn_feed) {
            Ok(feed) => {
                self.feed = Some(feed);
                self.link = Link::Up;
                self.lists_due = true;
                self.connected = true;
                if self.status.starts_with("Disconnected") || self.status.starts_with("Connecting")
                {
                    self.status = "Connected".into();
                }
                // Resume the wire from the last cursor, and refresh the page
                // once per connection. Events arriving meanwhile are buffered
                // and deduplicated against that page's boundary.
                self.rehydrate();
            }
            Err(error) => {
                self.link = Link::Down(Instant::now() + RECONNECT);
                self.lost(format!("Disconnected: {error}; reconnecting…"));
            }
        }
    }

    fn action_event(&mut self) -> Option<Foreground> {
        let pending = self.action.as_mut()?;
        let event = match pending.events.as_ref()?.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                ActionEvent::Done(Err("host action ended without a result".into()))
            }
        };
        match event {
            ActionEvent::Ready(action, done) => {
                pending.ready = true;
                Some(Foreground { action, done })
            }
            ActionEvent::Done(result) => {
                self.action = None;
                self.status = result.unwrap_or_else(|error| format!("Attach failed: {error}"));
                self.dirty = true;
                None
            }
        }
    }

    fn complete(&mut self, reply: Completion) {
        self.sync_editor_agent();
        match reply {
            Completion::Subscribed(result) => self.subscribed(result),
            Completion::Snapshot(result) => self.apply_snapshot(result),
            Completion::Hydrated { id, before, result }
                if self.transcript_agent.as_ref() == Some(&id) =>
            {
                match result {
                    Ok(page) => self.hydrated(before, page),
                    Err(error) => {
                        self.lost(format!("Disconnected: transcript: {error}; reconnecting…"))
                    }
                }
            }
            Completion::Hydrated { .. } => {}
            Completion::Sent {
                id,
                revision,
                result,
            } => {
                self.mutation_pending = false;
                if result.is_ok() {
                    self.clear_sent_draft(&id, revision);
                }
                self.report(result.map(|()| "Message accepted".into()));
            }
            Completion::Responded {
                id,
                revision,
                result,
            } => {
                self.mutation_pending = false;
                if result.is_ok()
                    && self.inbox_request.as_ref() == Some(&id)
                    && revision == self.inbox_revision
                {
                    self.inbox_editor.clear();
                    self.inbox_revision += 1;
                }
                // Answering the last open request returns to where the owner
                // came from rather than leaving them on an empty inbox.
                if result.is_ok()
                    && self.focus == Focus::Inbox
                    && self.requests.iter().all(|r| r.id == id)
                {
                    self.focus = self.prior_focus;
                    self.inbox_detail_open = false;
                }
                self.report(result.map(|()| "Inbox response accepted".into()));
            }
            Completion::Dequeued { id, result } => {
                self.mutation_pending = false;
                let name = self.agent_name(&id);
                let result = result.map(|cleared| self.restore_queue(&id, cleared));
                self.report(result.map(|n| match n {
                    0 => format!("Nothing of yours is queued for {name}"),
                    n => format!("{n} queued message(s) returned to {name}'s draft"),
                }));
            }
            Completion::Interrupted { id, result } => {
                self.mutation_pending = false;
                let during_attach = std::mem::take(&mut self.interrupt_during_attach);
                let name = self.agent_name(&id);
                let result = result.map(|cleared| self.restore_queue(&id, cleared));
                match (&self.action, result) {
                    (_, Err(error)) => self.report(Err(error)),
                    (Some(pending), Ok(n)) if !pending.ready => {
                        let restored = if n == 0 {
                            String::new()
                        } else {
                            format!("; {n} queued message(s) returned to {name}'s draft")
                        };
                        self.status = format!(
                            "Interrupt sent to {name}{restored}; attach to {} proceeds once the turn settles",
                            self.agent_name(&pending.agent)
                        );
                        self.dirty = true;
                    }
                    // The attach it ended may already have reported its outcome.
                    (_, Ok(0)) if during_attach => {}
                    (_, Ok(0)) => self.report(Ok(format!("Interrupt confirmed for {name}"))),
                    (_, Ok(n)) => self.report(Ok(format!(
                        "Interrupted {name}; {n} queued message(s) returned to {name}'s draft"
                    ))),
                }
            }
            Completion::Stopped {
                id,
                mode,
                before,
                result,
            } => {
                self.mutation_pending = false;
                let name = self.agent_name(&id);
                let verb = match mode {
                    StopMode::Park => "Park",
                    StopMode::Kill => "Kill",
                };
                self.status = match (mode, result) {
                    (_, Err(error)) => format!("{verb} {name} refused: {error}"),
                    (_, Ok(now)) if before.as_ref() == Some(&now) => format!(
                        "{verb} {name} changed nothing: it is {}",
                        lifecycle_name(&now)
                    ),
                    (StopMode::Park, Ok(Lifecycle::Parked { .. })) => format!("Parked {name}"),
                    (StopMode::Kill, Ok(Lifecycle::Stopped(_))) => format!("Killed {name}"),
                    (_, Ok(now)) => format!(
                        "{verb} {name} changed nothing: it is {}",
                        lifecycle_name(&now)
                    ),
                };
                self.dirty = true;
            }
            Completion::Resumed(results) => {
                self.mutation_pending = false;
                let failed: Vec<String> = results
                    .iter()
                    .filter_map(|(id, r)| {
                        r.as_ref()
                            .err()
                            .map(|e| format!("{}: {e}", self.agent_name(id)))
                    })
                    .collect();
                self.status = match results.as_slice() {
                    [(id, Ok(()))] => format!("Resumed {}", self.agent_name(id)),
                    [(id, Err(error))] => {
                        format!("Resume {} refused: {error}", self.agent_name(id))
                    }
                    _ if failed.is_empty() => {
                        format!("Resumed all {} interrupted agents", results.len())
                    }
                    _ => format!(
                        "Resumed {} of {} interrupted agents; refused: {}",
                        results.len() - failed.len(),
                        results.len(),
                        failed.join("; ")
                    ),
                };
                self.dirty = true;
            }
            Completion::Commands { id, result } => {
                let deferred = self
                    .deferred_slash
                    .take_if(|(deferred, ..)| deferred == &id);
                match result {
                    Ok(commands) => {
                        self.commands.insert(id.clone(), commands);
                        if let Some((_, text, mode, revision)) = deferred {
                            let selected_draft = self.selected.as_ref() == Some(&id)
                                && self.editor_agent.as_ref() == Some(&id);
                            if selected_draft && self.editor_revision == revision {
                                self.submit_input(id, text, mode, revision);
                            } else if self.status == SLASH_WAITING {
                                // Keep an edited draft actionable, but clear a switched-away notice.
                                self.status = if selected_draft {
                                    "Slash commands loaded; press Enter to run"
                                } else {
                                    ""
                                }
                                .into();
                            }
                        }
                    }
                    Err(error) if self.selected.as_ref() == Some(&id) => {
                        self.status = format!("Slash commands unavailable: {error}");
                    }
                    Err(_) => {}
                }
                self.dirty = true;
            }
            Completion::Compacted {
                id,
                revision,
                result,
            } => {
                self.mutation_pending = false;
                if result.is_ok() {
                    self.clear_sent_draft(&id, revision);
                }
                let name = self.agent_name(&id);
                self.report(result.map(|r| {
                    let before = r
                        .tokens_before
                        .map_or_else(|| "?".into(), |n| n.to_string());
                    let after = r
                        .estimated_tokens_after
                        .map_or_else(|| "?".into(), |n| n.to_string());
                    format!("Compacted {name} ({before} tokens before; ~{after} after)")
                }));
            }
            Completion::Configured {
                id,
                revision,
                result,
            } => {
                self.mutation_pending = false;
                if result.is_ok() {
                    self.clear_sent_draft(&id, revision);
                }
                let name = self.agent_name(&id);
                self.report(result.map(|r| {
                    let model = r
                        .model
                        .map_or_else(|| "model unchanged".into(), |m| format!("model {m}"));
                    let thinking = r
                        .thinking
                        .map_or_else(String::new, |t| format!(" · thinking {t}"));
                    format!("Configured {name}: {model}{thinking}")
                }));
            }
            Completion::Models {
                id,
                kind,
                revision,
                cycle,
                result,
            } => {
                self.mutation_pending = false;
                if cycle {
                    self.apply_next_thinking(id, result);
                    return;
                }
                self.picker_load = None;
                if let Some((owner, text, mode, submitted)) = self.submit_after_picker.take() {
                    if self.editor_agent.as_ref() == Some(&owner)
                        && self.editor_revision == submitted
                    {
                        self.submit_input(owner, text, mode, submitted);
                    }
                    return;
                }
                if self.editor_revision != revision {
                    // The draft moved on (e.g. arguments typed): no picker.
                    self.status.clear();
                    return;
                }
                match result {
                    Ok(models) if self.selected.as_ref() == Some(&id) => {
                        let count = match kind {
                            PickerKind::Model => models.models.len(),
                            PickerKind::Thinking => models.thinking_levels.len(),
                        };
                        if count == 0 {
                            self.status = match kind {
                                PickerKind::Model => "No models are configured in Pi".into(),
                                PickerKind::Thinking => "No thinking levels are available".into(),
                            };
                        } else {
                            let index = match kind {
                                PickerKind::Model => models
                                    .current_model
                                    .as_deref()
                                    .and_then(|current| {
                                        models.models.iter().position(|model| {
                                            format!("{}/{}", model.provider, model.id) == current
                                        })
                                    })
                                    .unwrap_or(0),
                                PickerKind::Thinking => models
                                    .thinking
                                    .as_deref()
                                    .and_then(|current| {
                                        models
                                            .thinking_levels
                                            .iter()
                                            .position(|level| level == current)
                                    })
                                    .unwrap_or(0),
                            };
                            self.picker = Some(Picker {
                                agent: id,
                                kind,
                                models,
                                index,
                                revision,
                            });
                        }
                    }
                    Ok(_) => {}
                    Err(error) => self.report(Err(error)),
                }
            }
            Completion::Controlled {
                id,
                action,
                revision,
                result,
            } => {
                self.mutation_pending = false;
                let name = self.agent_name(&id);
                let result = result.and_then(|value| match value {
                    AgentControlResult::SessionStats(stats) => {
                        Ok(format!("{name}: {}", session_summary(&stats)))
                    }
                    AgentControlResult::SessionName { name: current } => match action {
                        AgentControl::SetSessionName { name: session_name } => {
                            Ok(format!("Updated {name}'s session name to {session_name}"))
                        }
                        _ => Ok(current.map_or_else(
                            || format!("{name}: session has no display name"),
                            |current| format!("{name}: session {current}"),
                        )),
                    },
                    AgentControlResult::Exported { path } => {
                        Ok(format!("{name}: exported to {path}"))
                    }
                    AgentControlResult::AssistantText { text: Some(text) } => self
                        .clipboard
                        .set_text(text)
                        .map(|()| format!("Copied {}'s last assistant response", name))
                        .map_err(|error| format!("clipboard unavailable: {error}")),
                    AgentControlResult::AssistantText { text: None } => {
                        Ok(format!("{name}: no assistant response to copy"))
                    }
                });
                if result.is_ok() {
                    self.clear_sent_draft(&id, revision);
                }
                self.report(result);
            }
            Completion::Presence { presence, result } => {
                self.reported_presence = Some(presence);
                if let Err(error) = result {
                    eprintln!("demi: TUI presence telemetry: {error}");
                }
            }
            Completion::Action(result) => match result.and_then(spawn_action) {
                Ok(events) => {
                    if let Some(pending) = &mut self.action {
                        pending.events = Some(events);
                    }
                }
                Err(error) => {
                    self.action = None;
                    self.status = format!("Attach failed: {error}");
                }
            },
        }
    }

    /// Switches the shared editor to the selected agent, keeping each draft
    /// and revision bound to its owner.
    fn sync_editor_agent(&mut self) {
        if self.editor_agent == self.selected {
            return;
        }
        self.commands_due = self.selected.is_some();
        self.picker = None;

        let was_unbound = self.editor_agent.is_none();
        if let Some(previous) = self.editor_agent.take() {
            self.drafts.insert(
                previous,
                AgentDraft {
                    text: self.editor.text(),
                    revision: self.editor_revision,
                },
            );
        }

        if let Some(next) = self.selected.clone() {
            if let Some(draft) = self.drafts.remove(&next) {
                self.editor.set_text(&draft.text);
                self.editor_revision = draft.revision;
            } else if !was_unbound {
                self.editor.clear();
                self.editor_revision = 0;
            }
        } else {
            self.editor.clear();
            self.editor_revision = 0;
        }
        self.editor_agent = self.selected.clone();
        self.dirty = true;
    }

    fn clear_sent_draft(&mut self, id: &AgentId, revision: u64) {
        if self.editor_agent.as_ref() == Some(id) {
            if self.editor_revision == revision {
                self.editor.clear();
                self.editor_revision += 1;
            }
        } else if let Some(draft) = self.drafts.get_mut(id)
            && draft.revision == revision
        {
            draft.text.clear();
            draft.revision += 1;
        }
    }

    /// Appends an interrupt's cleared texts to the originating agent's draft.
    fn restore_queue(&mut self, id: &AgentId, cleared: Vec<String>) -> usize {
        if cleared.is_empty() {
            return 0;
        }

        let active = self.editor_agent.as_ref() == Some(id);
        let (mut draft, revision) = if active {
            (self.editor.text(), self.editor_revision)
        } else {
            let draft = self.drafts.remove(id).unwrap_or_default();
            (draft.text, draft.revision)
        };
        // As in Pi: the queued messages first, then whatever was being typed.
        let mut restored = cleared.join("\n\n");
        if !draft.trim().is_empty() {
            restored.push_str("\n\n");
            restored.push_str(&draft);
        }
        draft = restored;
        let revision = revision + 1;
        if active {
            self.editor.set_text(&draft);
            self.editor_revision = revision;
        } else {
            self.drafts.insert(
                id.clone(),
                AgentDraft {
                    text: draft,
                    revision,
                },
            );
        }
        self.dirty = true;
        cleared.len()
    }

    #[cfg(test)]
    fn key(&mut self, key: KeyEvent) -> Option<HostAction> {
        self.key_with_worker(key, None)
    }

    fn key_with_worker(&mut self, key: KeyEvent, worker: Option<&Worker>) -> Option<HostAction> {
        let key = input_key(key)?;
        self.transcript_drag = None;
        self.sync_editor_agent();
        self.tree_free_scroll = false;
        // Cancel the prefix before modal/focus routing, but let Esc continue to
        // the same handler it would have reached without a pending leader.
        if key.code == CrosstermKeyCode::Esc && self.leader_deadline.is_some() {
            self.clear_leader();
        }
        if self.kill_armed() {
            if key.code == CrosstermKeyCode::Char('y') && key.modifiers.is_empty() {
                let (id, _) = self.confirm_kill.take().expect("armed");
                let name = self.agent_name(&id);
                let work = self.stop_work(id, StopMode::Kill);
                self.queue_lifecycle(work, format!("Killing {name}…"));
            } else {
                self.cancel_kill();
            }
            return None;
        }
        if self.picker.is_some() {
            self.picker_key(key);
            return None;
        }
        // Pi's alt+up: take the queued messages back into the draft; the
        // running turn continues.
        if key.modifiers == KeyModifiers::ALT
            && key.code == CrosstermKeyCode::Up
            && self.focus != Focus::Inbox
        {
            let owners = |a: &&AgentRow| a.queued.iter().any(owner_queued);
            match self.selected.clone() {
                // Nothing of the owner's queued: clearing would only requeue the rest.
                Some(id)
                    if !self
                        .agents
                        .iter()
                        .filter(|a| a.id == id)
                        .any(|a| owners(&a)) =>
                {
                    self.status =
                        format!("Nothing of yours is queued for {}", self.agent_name(&id));
                }
                Some(id) => {
                    let status = format!("Taking back {}'s queued messages…", self.agent_name(&id));
                    self.queue_lifecycle(Work::Dequeue(id), status);
                }
                None => self.status = "No focused agent".into(),
            }
            return None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == CrosstermKeyCode::Char('c')
        {
            let target = if self.focus == Focus::Inbox {
                self.requests
                    .get(self.inbox_index)
                    .map(|r| r.agent_id.clone())
            } else {
                self.selected.clone()
            };
            if let Some(id) = target {
                if !self.mutation_pending {
                    self.interrupt_during_attach = self.action.is_some();
                }
                self.queue(Work::Interrupt(id));
            } else {
                self.status = "No focused agent to interrupt".into();
            }
            return None;
        }

        if self.help {
            match key.code {
                CrosstermKeyCode::Esc
                | CrosstermKeyCode::Enter
                | CrosstermKeyCode::Char('?' | 'q') => {
                    self.help = false;
                    self.help_scroll = 0;
                }
                // The narrow overlay is one scrolling column.
                CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                    self.help_scroll = self.help_scroll.saturating_add(1);
                }
                CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => {
                    self.help_scroll = self.help_scroll.saturating_sub(1);
                }
                _ => {}
            }
            return None;
        }

        // A pending leader takes the next key in every pane, the inbox
        // included, so `space x` can never reach an inbox form as `x`.
        if self.leader_deadline.is_some() && !self.expire_leader(Instant::now()) {
            self.clear_leader();
            return self.leader_key(key);
        }

        if self.focus == Focus::Inbox {
            self.inbox_key(key, worker);
            return None;
        }

        if self.focus != Focus::Input && self.shared_key(key) {
            return None;
        }

        match self.focus {
            Focus::Tree => self.tree_key(key),
            Focus::Transcript => self.transcript_key(key),
            Focus::Input => self.input_key(key, worker),
            Focus::Inbox => unreachable!(),
        }
    }

    fn picker_key(&mut self, key: KeyEvent) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let count = match picker.kind {
            PickerKind::Model => picker.models.models.len(),
            PickerKind::Thinking => picker.models.thinking_levels.len(),
        };
        match key.code {
            CrosstermKeyCode::Esc => {
                self.picker = None;
                self.status = "Picker closed; draft retained".into();
            }
            CrosstermKeyCode::Up | CrosstermKeyCode::Char('k') => {
                picker.index = picker.index.saturating_sub(1);
            }
            CrosstermKeyCode::Down | CrosstermKeyCode::Char('j') => {
                picker.index = picker.index.saturating_add(1).min(count.saturating_sub(1));
            }
            CrosstermKeyCode::Enter => {
                let picker = self.picker.take().expect("picker open");
                let (model, thinking, label) = match picker.kind {
                    PickerKind::Model => {
                        let selected = &picker.models.models[picker.index];
                        (
                            Some(format!("{}/{}", selected.provider, selected.id)),
                            None,
                            selected.name.as_deref().unwrap_or(&selected.id).to_owned(),
                        )
                    }
                    PickerKind::Thinking => {
                        let level = picker.models.thinking_levels[picker.index].clone();
                        (None, Some(level.clone()), level)
                    }
                };
                let status = match picker.kind {
                    PickerKind::Model => {
                        format!(
                            "Switching model for {} to {label}…",
                            self.agent_name(&picker.agent)
                        )
                    }
                    PickerKind::Thinking => format!(
                        "Setting {} thinking to {label}…",
                        self.agent_name(&picker.agent)
                    ),
                };
                self.queue_lifecycle(
                    Work::Configure {
                        id: picker.agent,
                        model,
                        thinking,
                        revision: picker.revision,
                    },
                    status,
                );
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn shared_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            CrosstermKeyCode::Tab => self.cycle_focus(),
            CrosstermKeyCode::BackTab => self.cycle_thinking(),
            CrosstermKeyCode::Char(' ') => {
                self.leader_deadline = Some(Instant::now() + LEADER_TIMEOUT);
            }
            CrosstermKeyCode::Char('?') => self.help = true,
            CrosstermKeyCode::Char('i') => self.focus_input(),
            CrosstermKeyCode::Char('r') if self.focus != Focus::Inbox => self.open_inbox(),
            CrosstermKeyCode::Char('q') if self.focus == Focus::Tree => self.quit = true,
            _ => return false,
        }
        true
    }

    fn clear_leader(&mut self) {
        self.leader_deadline = None;
        self.dirty = true;
    }

    /// Expire a pending leader prefix. The event loop calls this while idle,
    /// and key handling checks it too so the first post-timeout key is normal.
    fn expire_leader(&mut self, now: Instant) -> bool {
        if self.leader_deadline.is_some_and(|deadline| now >= deadline) {
            self.clear_leader();
            true
        } else {
            false
        }
    }

    fn leader_key(&mut self, key: KeyEvent) -> Option<HostAction> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == CrosstermKeyCode::Char('r') {
                self.resume_all();
            } else {
                self.status = "Unknown leader key".into();
            }
            return None;
        }
        let selected = self.selected.clone();
        match (key.code, selected) {
            (CrosstermKeyCode::Char('s' | 'x' | 'R'), None) => {
                self.status = "No agent selected".into();
                return None;
            }
            (CrosstermKeyCode::Char('s'), Some(id)) => {
                let status = format!("Parking {}…", self.agent_name(&id));
                let work = self.stop_work(id, StopMode::Park);
                self.queue_lifecycle(work, status);
                return None;
            }
            (CrosstermKeyCode::Char('x'), Some(id)) => {
                self.status = format!(
                    "Kill {}? It ends the process now. y confirms; any other key cancels",
                    self.agent_name(&id)
                );
                self.confirm_kill = Some((id, self.status.clone()));
                return None;
            }
            (CrosstermKeyCode::Char('R'), Some(id)) => {
                let status = format!("Resuming {}…", self.agent_name(&id));
                self.queue_lifecycle(Work::Resume(vec![id]), status);
                return None;
            }
            _ => {}
        }
        match key.code {
            CrosstermKeyCode::Char('a') => {
                self.selected.clone().map(HostAction::Attach).or_else(|| {
                    self.status = "No agent selected".into();
                    None
                })
            }
            CrosstermKeyCode::Char('r') => {
                if self.focus != Focus::Inbox {
                    self.open_inbox();
                }
                None
            }
            CrosstermKeyCode::Char('?') => {
                self.help = true;
                None
            }
            _ => {
                self.status = "Unknown leader key".into();
                None
            }
        }
    }

    /// Whether a kill still waits for `y`. Any other status message
    /// replaced the prompt, so the owner no longer sees it: disarm.
    fn kill_armed(&mut self) -> bool {
        match &self.confirm_kill {
            Some((_, prompt)) if *prompt == self.status => true,
            Some(_) => {
                self.confirm_kill = None;
                false
            }
            None => false,
        }
    }

    fn cancel_kill(&mut self) {
        if self.kill_armed() {
            let (id, _) = self.confirm_kill.take().expect("armed");
            self.status = format!("Kill {} cancelled", self.agent_name(&id));
            self.dirty = true;
        }
    }

    fn stop_work(&self, id: AgentId, mode: StopMode) -> Work {
        let before = self
            .agents
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.lifecycle.clone());
        Work::Stop { id, mode, before }
    }

    /// Resume every `interrupted` agent; only ever on the owner's request.
    fn resume_all(&mut self) {
        let ids = resume_all_order(&self.agents);
        if ids.is_empty() {
            self.status = "No interrupted agents to resume".into();
            return;
        }
        let status = format!("Resuming {} interrupted agent(s)…", ids.len());
        self.queue_lifecycle(Work::Resume(ids), status);
    }

    fn tree_key(&mut self, key: KeyEvent) -> Option<HostAction> {
        match key.code {
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => self.move_tree(1),
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => self.move_tree(-1),
            CrosstermKeyCode::Char('J') => self.jump_needing_input(true),
            CrosstermKeyCode::Char('K') => self.jump_needing_input(false),
            CrosstermKeyCode::Enter => {
                // Narrow terminals show one pane at a time: Enter opens the
                // selected agent's transcript; h/l fold there.
                if self.narrow {
                    if self.selected.is_some() {
                        self.focus = Focus::Transcript;
                    }
                } else {
                    self.toggle_tree_row();
                }
            }
            CrosstermKeyCode::Char('h') | CrosstermKeyCode::Left => self.fold_tree_row(true),
            CrosstermKeyCode::Char('l') | CrosstermKeyCode::Right => self.fold_tree_row(false),
            CrosstermKeyCode::PageUp => self.move_tree(-10),
            CrosstermKeyCode::PageDown => self.move_tree(10),
            CrosstermKeyCode::Char('g') => self.focus_director(),
            _ => {}
        }
        None
    }

    fn transcript_key(&mut self, key: KeyEvent) -> Option<HostAction> {
        match key.code {
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                self.transcript.scroll = self.transcript.scroll.saturating_add(1)
            }
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => self.scroll_up(1),
            CrosstermKeyCode::PageDown => self.transcript.scroll += 10,
            CrosstermKeyCode::PageUp => self.scroll_up(10),
            CrosstermKeyCode::Char('.') => {
                let h = self.transcript_inner.height.saturating_sub(2) as usize;
                self.transcript.focus_step(true, h);
            }
            CrosstermKeyCode::Char(',') => {
                let h = self.transcript_inner.height.saturating_sub(2) as usize;
                self.transcript.focus_step(false, h);
            }
            CrosstermKeyCode::Enter => self.transcript.toggle_focused(),
            CrosstermKeyCode::Char('i') => self.focus_input(),
            // Narrow terminals hide the tree behind the transcript.
            CrosstermKeyCode::Esc if self.narrow => self.focus = Focus::Tree,
            _ => {}
        }
        None
    }

    fn input_key(&mut self, event: KeyEvent, worker: Option<&Worker>) -> Option<HostAction> {
        if event.code == CrosstermKeyCode::BackTab {
            self.cycle_thinking();
            return None;
        }
        if event.modifiers.is_empty()
            && matches!(event.code, CrosstermKeyCode::Up | CrosstermKeyCode::Down)
            && self.recall_history(event.code == CrosstermKeyCode::Up)
        {
            return None;
        }
        let plain = event.modifiers.is_empty() || event.modifiers == KeyModifiers::SHIFT;
        if self.status == PATH_CHOICE || self.status == PATH_WAITING {
            self.status.clear();
        }
        if plain && let Some((token, query, state)) = self.at_matches() {
            let matches = match state {
                AtState::Ready(matches) if !matches.is_empty() => matches,
                // Nothing to choose yet: Enter sends the text as typed.
                _ if event.code == CrosstermKeyCode::Tab => {
                    self.status = PATH_WAITING.into();
                    return None;
                }
                _ => Vec::new(),
            };
            let count = matches.len();
            match event.code {
                CrosstermKeyCode::Esc => {
                    self.at_dismissed = Some((self.selected.clone(), self.editor_revision));
                    return None;
                }
                CrosstermKeyCode::Up if count > 0 => {
                    self.slash_index = self.slash_index.min(count - 1).saturating_sub(1);
                    self.slash_chosen = true;
                    return None;
                }
                CrosstermKeyCode::Down if count > 0 => {
                    self.slash_index = (self.slash_index + 1).min(count - 1);
                    self.slash_chosen = true;
                    return None;
                }
                CrosstermKeyCode::Enter | CrosstermKeyCode::Tab
                    if count > 0 && event.modifiers.is_empty() =>
                {
                    self.accept_path(token, query, matches);
                    return None;
                }
                _ => {}
            }
        }
        if plain && let Some(count) = self.slash_matches().map(|m| m.len()).filter(|&n| n > 0) {
            match event.code {
                CrosstermKeyCode::Up => {
                    self.slash_index = self.slash_index.min(count - 1).saturating_sub(1);
                    self.slash_chosen = true;
                    return None;
                }
                CrosstermKeyCode::Down => {
                    self.slash_index = (self.slash_index + 1).min(count - 1);
                    self.slash_chosen = true;
                    return None;
                }
                // Enter runs the exact, only or chosen command; an ambiguous
                // prefix (or a bare `/`) waits for a choice instead of guessing.
                CrosstermKeyCode::Enter
                    if event.modifiers.is_empty() && !self.accept_slash_match(false) =>
                {
                    self.dirty = true;
                    return None;
                }
                _ => {}
            }
        }
        if event.code == CrosstermKeyCode::Tab
            && event.modifiers.is_empty()
            && self.complete_slash_command()
        {
            return None;
        }
        let before = self.editor.text();
        let outcome = editor_key(event).map_or(Outcome::Ignored, |key| self.editor.handle_key(key));
        let text = self.editor.text();
        if text != before {
            self.editor_revision += 1;
            self.slash_index = 0;
            self.slash_chosen = false;
            if let Some(id) = self.selected.clone() {
                if text.starts_with('/') && !self.commands.contains_key(&id) {
                    self.commands_due = true;
                }
                // `/model ` or `/thinking `: open the picker as soon as the
                // space is typed; esc keeps the draft for typed arguments.
                if text.strip_suffix(' ') == Some(before.as_str())
                    && self.editor.mode() == demi_editor::Mode::Insert
                    && let Some(name) = text.strip_prefix('/').and_then(|t| t.strip_suffix(' '))
                    && !name.contains(char::is_whitespace)
                    && let Some(command) = self
                        .commands
                        .get(&id)
                        .and_then(|commands| commands.iter().find(|c| c.name == name))
                        .filter(|c| {
                            matches!(c.action, CommandAction::Model | CommandAction::Thinking)
                        })
                        .cloned()
                {
                    let revision = self.editor_revision;
                    self.run_slash_command(id, text, SendMode::Auto, revision, command, "");
                    if self.mutation_pending {
                        self.picker_load = Some(revision);
                    }
                    return None;
                }
            }
        }
        match outcome {
            Outcome::Submit(kind) => {
                let Some(id) = self.selected.clone() else {
                    self.status = "No focused agent".into();
                    return None;
                };
                let mode = match kind {
                    SubmitKind::Default => SendMode::Auto,
                    SubmitKind::FollowUp => SendMode::FollowUp,
                };
                let text = self.editor.text();
                if text.trim().is_empty() {
                    self.status = "Message is empty".into();
                } else if self.picker_load.is_some() && self.mutation_pending {
                    // Typed straight through `/thinking high`: run it once the
                    // picker's load returns, rather than refusing it.
                    self.submit_after_picker = Some((id, text, mode, self.editor_revision));
                } else {
                    self.submit_input(id, text, mode, self.editor_revision);
                }
            }
            Outcome::Escape => self.focus = Focus::Tree,
            Outcome::ExternalEditor => {
                self.redraw_after_external = true;
                let original = self.editor.text();
                match self.run_external_editor(&original, worker) {
                    Ok(text) => {
                        self.editor.set_text(&text);
                        self.editor_revision += 1;
                    }
                    Err(error) => self.status = error,
                }
            }
            Outcome::Yank(text) => match self.clipboard.set_text(text) {
                Ok(()) => self.status = "Copied to clipboard".into(),
                Err(error) => self.status = format!("Clipboard unavailable: {error}"),
            },
            Outcome::Handled => {}
            Outcome::Ignored => {
                self.shared_key(event);
            }
        }
        None
    }

    fn complete_slash_command(&mut self) -> bool {
        let text = self.editor.text();
        let Some(body) = text.strip_prefix('/') else {
            return false;
        };
        if body.chars().any(char::is_whitespace) {
            return false;
        }
        let Some(id) = self.selected.clone() else {
            self.status = "No focused agent".into();
            return true;
        };
        let Some(commands) = self.commands.get(&id) else {
            self.commands_due = true;
            self.status = "Loading slash commands…".into();
            self.dirty = true;
            return true;
        };
        if !commands
            .iter()
            .any(|command| command.name.starts_with(body))
        {
            self.status = format!("No slash command starts with /{body}");
        } else if self.accept_slash_match(true) {
            self.status = format!("Completed {}", self.editor.text());
        }
        self.dirty = true;
        true
    }

    fn submit_input(&mut self, id: AgentId, text: String, mode: SendMode, revision: u64) {
        if text.trim_start().starts_with('!') {
            self.status = "Pi shell commands are attach-only; use `space a`".into();
            self.dirty = true;
            return;
        }
        let history = self.history.entry(id.clone()).or_default();
        if history.last() != Some(&text) {
            history.push(text.clone());
            if history.len() > HISTORY {
                history.remove(0);
            }
        }
        self.history_pos = None;
        if slash_parts(&text).is_some() && !self.commands.contains_key(&id) {
            self.deferred_slash = Some((id, text, mode, revision));
            self.commands_due = true;
            self.status = SLASH_WAITING.into();
            self.dirty = true;
            return;
        }
        if let Some((name, arguments)) = slash_parts(&text)
            && let Some(command) = self
                .commands
                .get(&id)
                .and_then(|commands| commands.iter().find(|command| command.name == name))
                .cloned()
        {
            let arguments = arguments.to_owned();
            self.run_slash_command(id, text, mode, revision, command, &arguments);
            return;
        }
        self.queue(Work::Send {
            id,
            text,
            mode,
            revision,
        });
    }

    fn run_slash_command(
        &mut self,
        id: AgentId,
        text: String,
        mode: SendMode,
        revision: u64,
        command: AgentCommand,
        arguments: &str,
    ) {
        let name = self.agent_name(&id);
        match command.action {
            CommandAction::Prompt => {
                self.queue(Work::Send {
                    id,
                    text,
                    mode,
                    revision,
                });
            }
            CommandAction::AttachOnly => {
                self.status = format!(
                    "Pi command `/{}` needs Pi's TUI; attach with `space a`",
                    command.name
                );
                self.dirty = true;
            }
            CommandAction::Compact => {
                let instructions = (!arguments.is_empty()).then(|| arguments.to_owned());
                self.queue_lifecycle(
                    Work::Compact {
                        id,
                        instructions,
                        revision,
                    },
                    format!("Compacting {name}…"),
                );
            }
            CommandAction::Model if arguments.is_empty() => {
                self.queue_lifecycle(
                    Work::Models {
                        id,
                        kind: PickerKind::Model,
                        revision,
                        cycle: false,
                    },
                    format!("Loading models for {name}…"),
                );
            }
            CommandAction::Model => self.queue_lifecycle(
                Work::Configure {
                    id,
                    model: Some(arguments.to_owned()),
                    thinking: None,
                    revision,
                },
                format!("Switching {name}'s model…"),
            ),
            CommandAction::Thinking if arguments.is_empty() => {
                self.queue_lifecycle(
                    Work::Models {
                        id,
                        kind: PickerKind::Thinking,
                        revision,
                        cycle: false,
                    },
                    format!("Loading thinking levels for {name}…"),
                );
            }
            CommandAction::Thinking => self.queue_lifecycle(
                Work::Configure {
                    id,
                    model: None,
                    thinking: Some(arguments.to_owned()),
                    revision,
                },
                format!("Changing {name}'s thinking level…"),
            ),
            CommandAction::Name => {
                let action = if arguments.is_empty() {
                    AgentControl::GetSessionName
                } else {
                    AgentControl::SetSessionName {
                        name: arguments.to_owned(),
                    }
                };
                self.queue_lifecycle(
                    Work::Control {
                        id,
                        action,
                        revision,
                    },
                    format!("Updating {name}'s session name…"),
                );
            }
            CommandAction::Session | CommandAction::Export | CommandAction::Copy => {
                let action = match command.action {
                    CommandAction::Session if arguments.is_empty() => AgentControl::SessionStats,
                    CommandAction::Export => AgentControl::ExportHtml {
                        output_path: (!arguments.is_empty())
                            .then(|| unquote_path(arguments).to_owned()),
                    },
                    CommandAction::Copy if arguments.is_empty() => AgentControl::CopyAssistantText,
                    _ => {
                        self.status = format!("`/{}` takes no arguments", command.name);
                        self.dirty = true;
                        return;
                    }
                };
                self.queue_lifecycle(
                    Work::Control {
                        id,
                        action,
                        revision,
                    },
                    format!("Running /{} for {name}…", command.name),
                );
            }
        }
    }

    fn paste(&mut self, text: &str) {
        self.transcript_drag = None;
        if self.kill_armed() {
            self.cancel_kill();
            return;
        }
        self.sync_editor_agent();
        if self.help {
            return;
        }
        if self.focus == Focus::Input {
            self.editor.paste(text);
            self.editor_revision += 1;
        } else if self.focus == Focus::Inbox
            && self.inbox_editor_active()
            && (!self.narrow || self.inbox_detail_open)
        {
            self.inbox_editor.paste(text);
            self.inbox_revision += 1;
        }
    }

    fn mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) {
        if self.kill_armed() {
            self.transcript_drag = None;
            self.cancel_kill();
            return;
        }
        // Modal overlays own the screen; clicks never reach the panes behind.
        if self.help || self.picker.is_some() {
            self.transcript_drag = None;
            return;
        }
        if self.drag_mouse(kind, x, y, Instant::now()) {
            return;
        }
        if self.focus == Focus::Inbox
            && let MouseEventKind::Down(crossterm::event::MouseButton::Left) = kind
            && self.inbox_list_rect.contains(Position::new(x, y))
        {
            let index = self.inbox_scroll + y.saturating_sub(self.inbox_list_rect.y) as usize;
            if index < self.requests.len() {
                if index != self.inbox_index {
                    self.inbox_index = index;
                    self.reset_inbox_editor();
                } else {
                    self.inbox_free_scroll = false;
                }
                self.dirty = true;
            }
            return;
        }
        if self.focus == Focus::Inbox
            && kind == MouseEventKind::ScrollDown
            && self.inbox_list_rect.contains(Position::new(x, y))
        {
            self.inbox_scroll = self.inbox_scroll.saturating_add(3);
            self.inbox_free_scroll = true;
            self.dirty = true;
            return;
        }
        if self.focus == Focus::Inbox
            && kind == MouseEventKind::ScrollUp
            && self.inbox_list_rect.contains(Position::new(x, y))
        {
            self.inbox_scroll = self.inbox_scroll.saturating_sub(3);
            self.inbox_free_scroll = true;
            self.dirty = true;
            return;
        }
        if let MouseEventKind::Down(crossterm::event::MouseButton::Left) = kind
            && let Some((popup, start)) = self.slash_popup
            && popup.contains(Position::new(x, y))
        {
            let row = y.saturating_sub(popup.y + 1) as usize;
            let count = match self.at_matches() {
                Some((_, _, AtState::Ready(matches))) => matches.len(),
                _ => self.slash_matches().map_or(0, |m| m.len()),
            };
            if row < popup.height.saturating_sub(2) as usize && start + row < count {
                self.slash_index = start + row;
                self.slash_chosen = true;
            }
            return;
        }
        if matches!(kind, MouseEventKind::Down(_)) {
            self.tree_free_scroll = false;
        }
        match kind {
            MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                if self.tree_rect.contains(Position::new(x, y)) {
                    let row = self.tree_scroll + y.saturating_sub(self.tree_rect.y + 1) as usize;
                    if let Some(agent) = self.visible_agents().get(row) {
                        self.selected = Some(agent.id.clone());
                        // On a narrow terminal a tap opens the agent: only one
                        // pane shows, so selecting alone would change nothing.
                        self.focus = if self.narrow {
                            Focus::Transcript
                        } else {
                            Focus::Tree
                        };
                    } else {
                        self.focus = Focus::Tree;
                    }
                } else if self.transcript_visible(x, y) {
                    // The toast is chrome, not transcript text. A new drag dismisses it.
                    if self.copied_until.take().is_some()
                        && y == self.transcript_inner.y
                        && self.transcript_inner.width >= 7
                        && x >= self.transcript_inner.right() - 7
                    {
                        return;
                    }
                    let row = y.saturating_sub(self.transcript_inner.y) as usize;
                    let rows = self
                        .transcript
                        .visible_copy_rows(self.transcript_inner.height as usize)
                        .to_vec();
                    let column = usize::from(x - self.transcript_inner.x);
                    let selectable = rows.get(row).is_some_and(|r| r.contains(column));
                    self.transcript_drag = Some(TranscriptDrag {
                        rows,
                        rect: self.transcript_inner,
                        scroll: self.transcript.scroll,
                        agent: self.selected.clone(),
                        anchor: (row, column),
                        end: (row, column),
                        selectable,
                        moved: false,
                    });
                    self.focus = Focus::Transcript;
                } else if self.input_rect.contains(Position::new(x, y)) {
                    self.focus = Focus::Input;
                }
            }
            MouseEventKind::ScrollDown if self.tree_rect.contains(Position::new(x, y)) => {
                self.tree_scroll = self.tree_scroll.saturating_add(3);
                self.tree_free_scroll = true;
            }
            MouseEventKind::ScrollUp if self.tree_rect.contains(Position::new(x, y)) => {
                self.tree_scroll = self.tree_scroll.saturating_sub(3);
                self.tree_free_scroll = true;
            }
            MouseEventKind::ScrollDown if self.transcript_visible(x, y) => {
                self.transcript.scroll += 3;
            }
            MouseEventKind::ScrollUp if self.transcript_visible(x, y) => {
                self.scroll_up(3);
            }
            _ => {}
        }
    }

    /// Drag/release is captured even outside the transcript, never activating another pane.
    fn drag_mouse(&mut self, kind: MouseEventKind, x: u16, y: u16, now: Instant) -> bool {
        use crossterm::event::MouseButton::Left;
        if !matches!(kind, MouseEventKind::Drag(Left) | MouseEventKind::Up(Left)) {
            if !matches!(kind, MouseEventKind::Moved) {
                self.transcript_drag = None;
            }
            return false;
        }
        let Some(mut drag) = self.transcript_drag.take() else {
            return false;
        };
        if !self.drag_matches(&drag) {
            return true;
        }
        drag.end = drag.endpoint(x, y);
        drag.moved |= drag.end != drag.anchor;
        if kind == MouseEventKind::Up(Left) {
            if drag.moved && drag.selectable {
                let text = selected_text(&drag.rows, drag.anchor, drag.end);
                if !text.is_empty() {
                    self.copied_until = None;
                    match self.clipboard.set_text(text) {
                        Ok(()) => self.copied_until = Some(now + COPY_TOAST_DURATION),
                        Err(error) => self.status = format!("Clipboard unavailable: {error}"),
                    }
                }
            } else if !drag.moved && self.transcript_visible(x, y) {
                // Defer a click until release: expanding on press would reflow a selection.
                self.transcript.click(drag.anchor.0);
            }
        } else {
            self.transcript_drag = Some(drag);
        }
        self.dirty = true;
        true
    }

    fn drag_matches(&self, drag: &TranscriptDrag) -> bool {
        !self.transcript_hidden
            && drag.rect == self.transcript_inner
            && drag.scroll == self.transcript.scroll
            && drag.agent == self.selected
            && drag.rows
                == self
                    .transcript
                    .visible_copy_rows(self.transcript_inner.height as usize)
    }

    fn transcript_visible(&self, x: u16, y: u16) -> bool {
        !self.transcript_hidden && self.transcript_inner.contains(Position::new(x, y))
    }

    /// Scrolling up past the top fetches the preceding page.
    fn scroll_up(&mut self, rows: usize) {
        if self.transcript.scroll == 0 && self.older.is_some() {
            self.older_due = true;
            self.status = "Loading older history…".into();
        }
        self.transcript.scroll = self.transcript.scroll.saturating_sub(rows);
    }

    /// Tab: tree → transcript → inbox → input. The inbox is skipped while it
    /// has no requests; entering it remembers the pane Esc returns to.
    fn cycle_focus(&mut self) {
        self.focus = match self.focus {
            Focus::Tree => Focus::Transcript,
            Focus::Transcript if self.requests.is_empty() => Focus::Input,
            Focus::Transcript => {
                self.prior_focus = Focus::Transcript;
                self.inbox_detail_open = false;
                self.clamp_inbox();
                Focus::Inbox
            }
            Focus::Inbox => Focus::Input,
            Focus::Input => Focus::Tree,
        };
    }

    /// Focus the input ready to type, as `i` promises: an input left in
    /// Normal or Select mode is put back in Insert, as Helix's `i` would.
    fn focus_input(&mut self) {
        self.focus = Focus::Input;
        if self.editor.mode() != demi_editor::Mode::Insert
            && let Some(key) = editor_key(KeyEvent::new(
                CrosstermKeyCode::Char('i'),
                KeyModifiers::NONE,
            ))
        {
            self.editor.handle_key(key);
        }
    }

    /// Up on an empty input recalls the last message sent to this agent;
    /// while a recalled entry is unedited, Up/Down step through the rest and
    /// Down past the newest clears the input. Otherwise the keys edit.
    fn recall_history(&mut self, older: bool) -> bool {
        if self.editor.mode() != demi_editor::Mode::Insert {
            return false;
        }
        let Some(id) = self.selected.clone() else {
            return false;
        };
        let Some(history) = self.history.get(&id).filter(|h| !h.is_empty()) else {
            return false;
        };
        let text = self.editor.text();
        let browsing = self
            .history_pos
            .as_ref()
            .filter(|(agent, pos)| agent == &id && history.get(*pos) == Some(&text))
            .map(|(_, pos)| *pos);
        let next = match (browsing, older) {
            (None, true) if text.is_empty() => Some(history.len() - 1),
            (Some(pos), true) => Some(pos.saturating_sub(1)),
            (Some(pos), false) if pos + 1 < history.len() => Some(pos + 1),
            (Some(_), false) => None,
            (None, _) => return false,
        };
        let recalled = next.map_or_else(String::new, |pos| history[pos].clone());
        self.editor.set_text(&recalled);
        self.editor_revision += 1;
        self.history_pos = next.map(|pos| (id, pos));
        self.dirty = true;
        true
    }

    /// Shift+tab, as in Pi: move the selected agent to its next thinking level.
    fn cycle_thinking(&mut self) {
        let Some(id) = self.selected.clone() else {
            self.status = "No agent selected".into();
            return;
        };
        let status = format!("Cycling {}'s thinking level…", self.agent_name(&id));
        self.queue_lifecycle(
            Work::Models {
                id,
                kind: PickerKind::Thinking,
                revision: NO_DRAFT,
                cycle: true,
            },
            status,
        );
    }

    fn apply_next_thinking(&mut self, id: AgentId, result: Result<ModelsResult, String>) {
        let models = match result {
            Ok(models) => models,
            Err(error) => return self.report(Err(error)),
        };
        let levels = &models.thinking_levels;
        if levels.is_empty() {
            self.status = "No thinking levels are available".into();
            return;
        }
        let next = models
            .thinking
            .as_deref()
            .and_then(|current| levels.iter().position(|level| level == current))
            .map_or(0, |index| (index + 1) % levels.len());
        let level = levels[next].clone();
        let status = format!("Setting {} thinking to {level}…", self.agent_name(&id));
        self.queue_lifecycle(
            Work::Configure {
                id,
                model: None,
                thinking: Some(level),
                revision: NO_DRAFT,
            },
            status,
        );
    }

    /// The selected agent's commands matching a `/prefix` draft, or `None`
    /// when the draft is not a bare command name or the catalog is unloaded.
    /// An exact name comes first; the rest keep the catalog's order.
    fn slash_matches(&self) -> Option<Vec<&AgentCommand>> {
        if self.focus != Focus::Input || self.editor.mode() != demi_editor::Mode::Insert {
            return None;
        }
        let text = self.editor.text();
        let body = text.strip_prefix('/')?;
        if body.chars().any(char::is_whitespace) {
            return None;
        }
        let commands = self.commands.get(self.selected.as_ref()?)?;
        let mut matches: Vec<_> = commands
            .iter()
            .filter(|command| command.name.starts_with(body))
            .collect();
        matches.sort_by_key(|command| command.name != body);
        Some(matches)
    }

    /// Complete a `/prefix` draft: to an exact name, a single match or the
    /// owner's chosen row; when several match and none was chosen, `extend`
    /// (Tab) completes their shared prefix. False when nothing was decided.
    fn accept_slash_match(&mut self, extend: bool) -> bool {
        let Some(matches) = self
            .slash_matches()
            .filter(|m| !m.is_empty())
            .map(|m| m.iter().map(|c| c.name.clone()).collect::<Vec<_>>())
        else {
            return false;
        };
        let body = self.editor.text()[1..].to_owned();
        let index = self.slash_index.min(matches.len() - 1);
        let name = if matches[0] == body && !self.slash_chosen {
            matches[0].clone()
        } else if matches.len() == 1 || self.slash_chosen {
            matches[index].clone()
        } else {
            let mut prefix = matches[0].clone();
            for name in &matches[1..] {
                let shared = prefix
                    .char_indices()
                    .zip(name.chars())
                    .find(|((_, a), b)| a != b)
                    .map_or(prefix.len().min(name.len()), |((i, _), _)| i);
                prefix.truncate(shared);
            }
            if !extend || prefix.len() <= body.len() {
                self.status = format!(
                    "{} commands start with /{body}; choose with ↑/↓",
                    matches.len()
                );
                return false;
            }
            prefix
        };
        let completed = format!("/{name}");
        if self.editor.text() != completed {
            self.editor.set_text(&completed);
            self.editor_revision += 1;
        }
        self.slash_index = 0;
        self.slash_chosen = false;
        true
    }

    /// The `@` query at the cursor while the popup may show: Insert mode in
    /// the input, not a slash command, and not closed with Esc since.
    fn at_query(&self) -> Option<(AtToken, Query)> {
        if self.focus != Focus::Input
            || self.editor.mode() != demi_editor::Mode::Insert
            || self.at_dismissed.as_ref() == Some(&(self.selected.clone(), self.editor_revision))
        {
            return None;
        }
        let selected = self.selected.as_ref()?;
        let agent = self.agents.iter().find(|a| &a.id == selected)?;
        // The director's tools resolve relative paths against its empty
        // private cwd, so it completes from the launch directory and gets
        // `~/` or absolute paths.
        let launch = self
            .launch_dir
            .as_deref()
            .filter(|_| agent.role == Role::Director);
        let cwd = launch.unwrap_or(&agent.cwd);
        let text = self.editor.text();
        if text.starts_with('/') && !text.contains(char::is_whitespace) {
            return None;
        }
        // A recalled message is resent as it was until the owner edits it.
        if let Some((agent, pos)) = &self.history_pos
            && agent == selected
            && self.history.get(agent).and_then(|h| h.get(*pos)) == Some(&text)
        {
            return None;
        }
        let token = files::at_token(&text, self.editor.cursor_offset())?;
        let mut query = files::parse_query(&token.query, cwd, self.home.as_deref());
        if let Some(launch) = launch {
            query.anchor(launch, self.home.as_deref());
        }
        Some((token, query))
    }

    /// Start the listing the open `@` popup needs and collect finished ones;
    /// a closed popup drops them all, so a stale result is never shown.
    fn refresh_listings(&mut self) {
        let Some((_, query)) = self.at_query() else {
            self.listings.clear();
            self.at_ranked = None;
            return;
        };
        let source = query.source;
        self.listings
            .entry(source.clone())
            .or_insert_with(|| match spawn_listing(source) {
                Ok(listing) => Listing::Loading(listing),
                Err(error) => Listing::Failed(error),
            });
        for listing in self.listings.values_mut() {
            if let Listing::Loading(rx) = listing {
                *listing = match rx.try_recv() {
                    Ok(Ok(entries)) => Listing::Ready(entries),
                    Ok(Err(error)) => Listing::Failed(error),
                    Err(TryRecvError::Empty) => continue,
                    Err(TryRecvError::Disconnected) => Listing::Failed("listing stopped".into()),
                };
                self.dirty = true;
            }
        }
    }

    /// The open `@` popup: its token, query and ranked matches.
    fn at_matches(&mut self) -> Option<(AtToken, Query, AtState)> {
        let (token, query) = self.at_query()?;
        let state = match self.listings.get(&query.source) {
            None | Some(Listing::Loading(_)) => AtState::Loading,
            Some(Listing::Failed(error)) => AtState::Failed(error.clone()),
            Some(Listing::Ready(entries)) => match &self.at_ranked {
                Some((ranked_for, ranked)) if ranked_for == &query => {
                    AtState::Ready(ranked.clone())
                }
                _ => {
                    let ranked = query.matches(entries);
                    self.at_ranked = Some((query.clone(), ranked.clone()));
                    AtState::Ready(ranked)
                }
            },
        };
        Some((token, query, state))
    }

    /// Insert the highlighted path; a bare `@` (or `@dir/`) with several
    /// candidates waits for a choice instead of guessing.
    fn accept_path(&mut self, token: AtToken, query: Query, matches: Vec<Entry>) {
        if matches.len() > 1 && !self.slash_chosen && query.needle.is_empty() {
            self.status = PATH_CHOICE.into();
            return;
        }
        let entry = &matches[self.slash_index.min(matches.len() - 1)];
        let (text, cursor) = files::insertion(&format!("{}{}", query.base, query.prefix), entry);
        // Whitespace already after the token: consume it rather than
        // doubling it, and step past the inserted space as usual.
        let end = token.end
            + usize::from(
                text.ends_with(' ')
                    && self
                        .editor
                        .text()
                        .chars()
                        .nth(token.end)
                        .is_some_and(|c| c == ' '),
            );
        self.editor.replace(token.start, end, &text, cursor);
        self.editor_revision += 1;
        self.slash_index = 0;
        self.slash_chosen = false;
    }

    fn move_tree(&mut self, step: isize) {
        let visible = self.visible_agents();
        if visible.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|id| visible.iter().position(|r| &r.id == id))
            .unwrap_or(0);
        let next = if step < 0 {
            current.saturating_sub(step.unsigned_abs())
        } else {
            current.saturating_add(step as usize).min(visible.len() - 1)
        };
        self.selected = Some(visible[next].id.clone());
        self.clamp_tree_scroll();
    }

    fn jump_needing_input(&mut self, forward: bool) {
        let visible = self.visible_agents();
        let candidates: Vec<_> = visible
            .iter()
            .filter(|r| r.open_requests > 0 || r.status == RunStatus::WaitingInput)
            .collect();
        if candidates.is_empty() {
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|id| candidates.iter().position(|r| &r.id == id));
        let next = match (current, forward) {
            (None, _) => 0,
            (Some(i), true) => (i + 1) % candidates.len(),
            (Some(i), false) => (i + candidates.len() - 1) % candidates.len(),
        };
        self.selected = Some(candidates[next].id.clone());
    }

    fn focus_director(&mut self) {
        if let Some(a) = self.agents.iter().find(|a| a.role == Role::Director) {
            self.selected = Some(a.id.clone());
        }
    }

    fn selected_has_children(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|id| self.agents.iter().any(|a| a.parent_id.as_ref() == Some(id)))
    }

    fn fold_tree_row(&mut self, fold: bool) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        if !self.selected_has_children() {
            return;
        }
        if fold {
            self.collapsed.insert(id);
        } else {
            self.collapsed.remove(&id);
        }
    }

    fn toggle_tree_row(&mut self) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        if self.selected_has_children() && !self.collapsed.remove(&id) {
            self.collapsed.insert(id);
        }
    }

    fn open_inbox(&mut self) {
        self.prior_focus = self.focus;
        self.focus = Focus::Inbox;
        self.inbox_detail_open = false;
        self.clamp_inbox();
    }

    fn clamp_inbox(&mut self) {
        self.inbox_index = self
            .inbox_request
            .as_ref()
            .and_then(|id| self.requests.iter().position(|r| &r.id == id))
            .unwrap_or(0);
        let identity = self.requests.get(self.inbox_index).map(|r| r.id.clone());
        if identity != self.inbox_request {
            self.reset_inbox_editor();
        }
        self.choice_index = self.selected_form().map_or(0, |form| {
            self.choice_index.min(form.choices.len().saturating_sub(1))
        });
    }

    fn change_request(&mut self, step: isize) {
        if self.requests.is_empty() {
            return;
        }
        let n = self.requests.len();
        self.inbox_index = if step < 0 {
            (self.inbox_index + n - 1) % n
        } else {
            (self.inbox_index + 1) % n
        };
        self.choice_index = 0;
        self.reset_inbox_editor();
    }

    fn reset_inbox_editor(&mut self) {
        self.inbox_request = self.requests.get(self.inbox_index).map(|r| r.id.clone());
        self.inbox_free_scroll = false;
        self.inbox_revision += 1;
        self.choice_index = 0;
        self.choice_scroll = 0;
        self.prompt_scroll = 0;
        self.inbox_editor = self
            .selected_form()
            .and_then(|form| form.initial_text)
            .as_deref()
            .map(Editor::new)
            .unwrap_or_default();
    }

    fn inbox_key(&mut self, key: KeyEvent, worker: Option<&Worker>) {
        if matches!(key.code, CrosstermKeyCode::Tab | CrosstermKeyCode::BackTab)
            && self.shared_key(key)
        {
            return;
        }
        if self.narrow && !self.inbox_detail_open {
            if (key.modifiers.contains(KeyModifiers::ALT) && key.code == CrosstermKeyCode::Left)
                || key.code == CrosstermKeyCode::Char('k')
                || key.code == CrosstermKeyCode::Up
            {
                self.change_request(-1);
                return;
            }
            if (key.modifiers.contains(KeyModifiers::ALT) && key.code == CrosstermKeyCode::Right)
                || key.code == CrosstermKeyCode::Char('j')
                || key.code == CrosstermKeyCode::Down
            {
                self.change_request(1);
                return;
            }
            match key.code {
                CrosstermKeyCode::Enter if !self.requests.is_empty() => {
                    self.inbox_detail_open = true;
                }
                CrosstermKeyCode::Esc => self.focus = self.prior_focus,
                CrosstermKeyCode::Char('?') => self.help = true,
                _ => {}
            }
            return;
        }
        if self.narrow
            && self.inbox_detail_open
            && key.code == CrosstermKeyCode::Esc
            && (!self.inbox_editor_active()
                || self.inbox_editor.mode() != demi_editor::Mode::Insert)
        {
            self.inbox_detail_open = false;
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == CrosstermKeyCode::Char('x')
        {
            self.answer_inbox(true);
            return;
        }
        if key.code == CrosstermKeyCode::PageDown {
            self.prompt_scroll = self.prompt_scroll.saturating_add(3);
            return;
        }
        if key.code == CrosstermKeyCode::PageUp {
            self.prompt_scroll = self.prompt_scroll.saturating_sub(3);
            return;
        }
        let text_form = self.inbox_editor_active();
        if (key.modifiers.contains(KeyModifiers::ALT) && key.code == CrosstermKeyCode::Left)
            || (!text_form && key.code == CrosstermKeyCode::Char('['))
        {
            self.change_request(-1);
            return;
        }
        if (key.modifiers.contains(KeyModifiers::ALT) && key.code == CrosstermKeyCode::Right)
            || (!text_form && key.code == CrosstermKeyCode::Char(']'))
        {
            self.change_request(1);
            return;
        }
        if !text_form && self.shared_key(key) {
            return;
        }
        let Some(form) = self.selected_form() else {
            match key.code {
                CrosstermKeyCode::Esc => self.focus = self.prior_focus,
                CrosstermKeyCode::Char('?') => self.help = true,
                _ => {}
            }
            return;
        };

        if self.inbox_editor_active() {
            let Some(editor_key) = editor_key(key) else {
                return;
            };
            let before = self.inbox_editor.text();
            let outcome = self.inbox_editor.handle_key(editor_key);
            if before != self.inbox_editor.text() {
                self.inbox_revision += 1;
            }
            match outcome {
                Outcome::Submit(_) => self.answer_inbox(false),
                Outcome::Escape => {
                    if self.narrow && self.inbox_detail_open {
                        self.inbox_detail_open = false;
                    } else {
                        self.focus = self.prior_focus;
                    }
                }
                Outcome::ExternalEditor => {
                    self.redraw_after_external = true;
                    let original = self.inbox_editor.text();
                    match self.run_external_editor(&original, worker) {
                        Ok(text) => {
                            self.inbox_editor.set_text(&text);
                            self.inbox_revision += 1;
                        }
                        Err(error) => self.status = error,
                    }
                }
                Outcome::Yank(text) => match self.clipboard.set_text(text) {
                    Ok(()) => self.status = "Copied to clipboard".into(),
                    Err(error) => self.status = format!("Clipboard unavailable: {error}"),
                },
                Outcome::Handled => {}
                Outcome::Ignored => {
                    self.shared_key(key);
                }
            }
            return;
        }

        match key.code {
            CrosstermKeyCode::Esc if self.narrow && self.inbox_detail_open => {
                self.inbox_detail_open = false;
            }
            CrosstermKeyCode::Esc => self.focus = self.prior_focus,
            CrosstermKeyCode::Char('x') => self.answer_inbox(true),
            CrosstermKeyCode::Char('j') | CrosstermKeyCode::Down => {
                if !form.choices.is_empty() {
                    self.choice_index = (self.choice_index + 1) % form.choices.len();
                }
            }
            CrosstermKeyCode::Char('k') | CrosstermKeyCode::Up => {
                if !form.choices.is_empty() {
                    self.choice_index =
                        (self.choice_index + form.choices.len() - 1) % form.choices.len();
                }
            }
            CrosstermKeyCode::Char('y') if form.boolean => {
                self.choice_index = 0;
                self.answer_inbox(false);
            }
            CrosstermKeyCode::Char('n') if form.boolean => {
                self.choice_index = 1;
                self.answer_inbox(false);
            }
            CrosstermKeyCode::Char('?') => self.help = true,
            CrosstermKeyCode::Enter => self.answer_inbox(false),
            _ => {}
        }
    }

    fn answer_inbox(&mut self, cancel: bool) {
        let Some(request) = self.requests.get(self.inbox_index) else {
            return;
        };
        let Some(form) = self.selected_form() else {
            self.status = "This request kind is not supported here; cancel with x".into();
            return;
        };
        if !cancel && !form.is_text && form.choices.is_empty() {
            self.status = "This request kind is not supported here; cancel with x".into();
            return;
        }
        let answer = if form.is_text {
            json!(self.inbox_editor.text())
        } else {
            form.choices
                .get(self.choice_index)
                .map(|c| c.value.clone())
                .unwrap_or(Value::Null)
        };
        match response_for(request, answer, cancel) {
            Ok(response) => {
                let request_id = request.id.clone();
                self.queue(Work::Respond {
                    id: request_id,
                    response,
                    revision: self.inbox_revision,
                });
            }
            Err(error) => self.status = format!("Cannot encode inbox response: {error}"),
        }
    }

    fn selected_form(&self) -> Option<RequestForm> {
        self.requests
            .get(self.inbox_index)
            .map(RequestForm::from_request)
    }

    fn inbox_editor_active(&self) -> bool {
        self.selected_form().is_some_and(|form| form.is_text)
    }

    /// How deep a row sits in the tree as drawn: the parents shown above it.
    /// Dispatch depth differs: a worker the owner dispatched has depth 1 but
    /// no parent row, so it is a top-level row like the director.
    fn tree_level(&self, agent: &AgentRow) -> usize {
        let mut level = 0;
        let mut parent = agent.parent_id.as_ref();
        while let Some(id) = parent
            && level < self.agents.len()
        {
            let Some(row) = self.agents.iter().find(|a| &a.id == id) else {
                break;
            };
            level += 1;
            parent = row.parent_id.as_ref();
        }
        level
    }

    fn visible_agents(&self) -> Vec<&AgentRow> {
        let mut children: HashMap<Option<AgentId>, Vec<&AgentRow>> = HashMap::new();
        for agent in &self.agents {
            children
                .entry(agent.parent_id.clone())
                .or_default()
                .push(agent);
        }
        for agents in children.values_mut() {
            agents.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        }
        let mut out = Vec::with_capacity(self.agents.len());
        let mut visited = HashSet::new();
        fn append<'a>(
            parent: Option<&AgentId>,
            children: &HashMap<Option<AgentId>, Vec<&'a AgentRow>>,
            collapsed: &HashSet<AgentId>,
            visited: &mut HashSet<AgentId>,
            out: &mut Vec<&'a AgentRow>,
        ) {
            if let Some(rows) = children.get(&parent.cloned()) {
                for row in rows {
                    if !visited.insert(row.id.clone()) {
                        continue;
                    }
                    out.push(row);
                    if !collapsed.contains(&row.id) {
                        append(Some(&row.id), children, collapsed, visited, out);
                    }
                }
            }
        }
        append(None, &children, &self.collapsed, &mut visited, &mut out);
        fn hidden_by_collapsed_ancestor(
            row: &AgentRow,
            agents: &[AgentRow],
            collapsed: &HashSet<AgentId>,
        ) -> bool {
            let mut parent = row.parent_id.as_ref();
            let mut seen = HashSet::new();
            while let Some(id) = parent {
                if collapsed.contains(id) {
                    return true;
                }
                if !seen.insert(id.clone()) {
                    return false;
                }
                parent = agents
                    .iter()
                    .find(|candidate| &candidate.id == id)
                    .and_then(|candidate| candidate.parent_id.as_ref());
            }
            false
        }
        // Invalid/orphan parents and cycles remain visible at the root, but a
        // row hidden under a collapsed ancestor stays hidden in this pass.
        for row in &self.agents {
            if !visited.contains(&row.id)
                && !hidden_by_collapsed_ancestor(row, &self.agents, &self.collapsed)
            {
                visited.insert(row.id.clone());
                out.push(row);
                if !self.collapsed.contains(&row.id) {
                    append(
                        Some(&row.id),
                        &children,
                        &self.collapsed,
                        &mut visited,
                        &mut out,
                    );
                }
            }
        }
        out
    }

    fn clamp_tree_scroll(&mut self) {
        let len = self.visible_agents().len();
        self.tree_scroll = self.tree_scroll.min(len.saturating_sub(1));
    }

    fn report(&mut self, result: Result<String, String>) {
        self.status = match result {
            Ok(message) => message,
            Err(error) => {
                format!("Error: {error}. Not retried; draft retained; verify before resending.")
            }
        };
        self.dirty = true;
    }

    fn draw(&mut self, frame: &mut ratatui::Frame<'_>) {
        let area = frame.area();
        let body = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
        let footer = Rect::new(area.x, area.y.saturating_add(body.height), area.width, 1);
        let narrow = area.width < 92;
        self.narrow = narrow;
        self.transcript_hidden = false;
        self.frame_images.clear();
        self.frame_live = None;
        self.tree_rect = Rect::default();
        self.inbox_list_rect = Rect::default();
        self.inbox_detail_rect = Rect::default();
        let (tree_area, right_area) = if narrow {
            (Rect::default(), body)
        } else {
            let split = (area.width / 3).clamp(25, 42);
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(split), Constraint::Min(1)])
                .split(body);
            (cols[0], cols[1])
        };
        if !narrow {
            self.tree_rect = tree_area;
            self.draw_tree(frame, tree_area);
        }
        self.draw_agent(frame, right_area);
        // The throbber and the inbox glyph lead the footer at every width.
        let mut lead = Vec::new();
        if let Some(glyph) = self.spinner_glyph() {
            lead.push(Span::styled(
                format!("{glyph} "),
                Style::default().fg(Color::Cyan),
            ));
        }
        lead.push(Span::styled("✉", self.mail_style()));
        let mut footer_line = self.status.clone();
        let typing = match self.focus {
            Focus::Input => self.editor.mode() == demi_editor::Mode::Insert,
            Focus::Inbox => {
                self.inbox_editor_active() && self.inbox_editor.mode() == demi_editor::Mode::Insert
            }
            _ => false,
        };
        // Hints follow the status; with no status they lead, without a
        // dangling separator.
        let mut hints = Vec::new();
        if !typing {
            hints.push("? help");
        }
        if self.focus == Focus::Tree {
            hints.push("q quit");
        }
        if !hints.is_empty() {
            if !footer_line.trim().is_empty() {
                footer_line += "  ·  ";
            }
            footer_line += &hints.join(" · ");
        }
        if !footer_line.is_empty() {
            footer_line.insert(0, ' ');
        }
        lead.push(Span::styled(footer_line, MUTED));
        frame.render_widget(Paragraph::new(Line::from(lead)), footer);
        if self.help {
            self.help_scroll = draw_help(frame, area, self.help_scroll);
        }
        if self.picker.is_some() {
            self.draw_picker(frame, area);
        } else if self.leader_deadline.is_some() && !self.help {
            draw_leader(frame, area);
        }
    }

    fn draw_tree(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let block = Block::default()
            .title(format!(" Agents · inbox {} ", self.requests.len()))
            .borders(Borders::ALL)
            .border_style(if self.focus == Focus::Tree {
                Style::default().fg(Color::Cyan)
            } else {
                MUTED
            });
        let inner = block.inner(area);
        let rows: Vec<_> = self.visible_agents().into_iter().cloned().collect();
        let max_scroll = rows.len().saturating_sub(inner.height as usize);
        self.tree_scroll = self.tree_scroll.min(max_scroll);
        if !self.tree_free_scroll
            && let Some(selected) = self.selected.as_ref()
            && let Some(index) = rows.iter().position(|a| &a.id == selected)
        {
            if index < self.tree_scroll {
                self.tree_scroll = index;
            } else if index >= self.tree_scroll.saturating_add(inner.height as usize) {
                self.tree_scroll = index + 1 - inner.height as usize;
            }
        }
        let items: Vec<ListItem<'static>> = rows
            .iter()
            .skip(self.tree_scroll)
            .take(inner.height as usize)
            .map(|agent| {
                let has_children = self
                    .agents
                    .iter()
                    .any(|a| a.parent_id.as_ref() == Some(&agent.id));
                let disclosure = if has_children {
                    if self.collapsed.contains(&agent.id) {
                        "▸"
                    } else {
                        "▾"
                    }
                } else {
                    "·"
                };
                let selected = self.selected.as_ref() == Some(&agent.id);
                let tool = if selected {
                    self.transcript.running_tool()
                } else {
                    None
                };
                ListItem::new(tree_row(
                    agent,
                    self.tree_level(agent),
                    disclosure,
                    tool,
                    selected,
                    inner.width as usize,
                ))
            })
            .collect();
        frame.render_widget(List::new(items).block(block), area);
    }

    fn draw_agent(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(agent) = self
            .selected
            .as_ref()
            .and_then(|id| self.agents.iter().find(|a| &a.id == id))
            .cloned()
        else {
            if self.focus == Focus::Inbox {
                self.transcript_hidden = true;
                self.transcript_inner = Rect::default();
                self.input_rect = Rect::default();
                self.slash_popup = None;
                self.draw_inbox(frame, area);
                return;
            }
            if self.narrow && self.focus == Focus::Tree && !self.agents.is_empty() {
                self.tree_rect = area;
                self.transcript_hidden = true;
                self.input_rect = Rect::default();
                self.slash_popup = None;
                self.draw_tree(frame, area);
                return;
            }
            frame.render_widget(
                Paragraph::new("No agents yet. Dispatch one with `demi dispatch`.")
                    .block(Block::bordered().title(" Demi ")),
                area,
            );
            self.transcript_inner = Rect::default();
            self.input_rect = Rect::default();
            self.slash_popup = None;
            return;
        };
        let editor_height = EditorView {
            editor: &self.editor,
            border: input_border(self.focus, &self.editor),
        }
        .desired_height(area.width, 5)
        .min(area.height.saturating_sub(4).max(3));
        let (above, below) = around_input(&agent);
        // Header, a minimal transcript and the input come first; the extras
        // share what is left, so a short pane never squeezes the input.
        let budget = area.height.saturating_sub(4 + editor_height);
        let below_height = (below.len() as u16).min((budget / 3).max(budget.min(1)));
        let above_height = (above.len() as u16).min(budget - below_height);
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Min(2),
                Constraint::Length(above_height),
                Constraint::Length(editor_height),
                Constraint::Length(below_height),
            ])
            .split(area);
        if self.focus == Focus::Inbox {
            // The inbox takes the main panel; the agent input remains visible
            // below it as another independently focusable pane.
            self.transcript_hidden = true;
            self.transcript_inner = Rect::default();
            self.slash_popup = None;
            self.draw_inbox(frame, parts[0].union(parts[1]).union(parts[2]));
        } else if self.narrow && self.focus == Focus::Tree {
            // The tree takes the header's and the transcript's rows; the
            // input stays below it.
            let main = parts[0].union(parts[1]);
            self.tree_rect = main;
            self.transcript_hidden = true;
            self.draw_tree(frame, main);
        } else {
            self.draw_agent_header(frame, parts[0], &agent);
            self.draw_transcript(frame, parts[1]);
        }
        if self.focus != Focus::Inbox {
            // Like Pi: widgets and the queue sit above the input, the newest
            // queued message nearest it; status entries and lower widgets below.
            let skip = above.len().saturating_sub(above_height as usize);
            frame.render_widget(Paragraph::new(above[skip..].to_vec()), parts[2]);
            frame.render_widget(Paragraph::new(below), parts[4]);
        }
        let parts = [parts[0], parts[1], parts[3]];
        self.input_rect = parts[2];
        self.editor
            .set_viewport_width(parts[2].width.saturating_sub(3) as usize);
        let view = EditorView {
            editor: &self.editor,
            border: input_border(self.focus, &self.editor),
        };
        if let Some(cursor) = view.render_with_cursor(parts[2], frame.buffer_mut())
            && self.focus == Focus::Input
        {
            frame.set_cursor_position(cursor);
        }
        if self.focus == Focus::Input {
            self.draw_slash_popup(frame, parts[2]);
        } else {
            self.slash_popup = None;
        }
    }

    /// Commands matching a `/prefix` draft, or paths matching an `@` query,
    /// just above the input.
    fn draw_slash_popup(&mut self, frame: &mut ratatui::Frame<'_>, input: Rect) {
        self.slash_popup = None;
        let mut first = 0;
        let mut title = " Commands · ↑/↓ choose · tab complete · enter run ";
        let lines: Vec<Line<'static>> = if let Some((_, query, state)) = self.at_matches() {
            title = " Files · ↑/↓ choose · tab/enter insert · esc close ";
            match state {
                AtState::Loading => vec![Line::from("  Listing files…")],
                AtState::Failed(error) => vec![Line::from(format!("  {error}"))],
                AtState::Ready(matches) if matches.is_empty() => {
                    vec![Line::from("  no matching path")]
                }
                AtState::Ready(matches) => {
                    let index = self.slash_index.min(matches.len() - 1);
                    first = index.saturating_sub(SLASH_ROWS - 1);
                    matches
                        .iter()
                        .enumerate()
                        .skip(first)
                        .take(SLASH_ROWS)
                        .map(|(row, entry)| {
                            let style = if entry.dir {
                                Style::default().fg(Color::Cyan)
                            } else {
                                Style::default()
                            };
                            let line = Line::from(Span::styled(
                                format!(" {}{} ", query.prefix, entry.path),
                                style,
                            ));
                            if row == index {
                                line.style(Style::default().add_modifier(Modifier::REVERSED))
                            } else {
                                line
                            }
                        })
                        .collect()
                }
            }
        } else {
            match self.slash_matches() {
                Some(matches) if matches.is_empty() => vec![Line::from("  no matching command")],
                Some(matches) => {
                    let index = self.slash_index.min(matches.len() - 1);
                    let start = index.saturating_sub(SLASH_ROWS - 1);
                    first = start;
                    matches
                        .iter()
                        .enumerate()
                        .skip(start)
                        .take(SLASH_ROWS)
                        .map(|(row, command)| {
                            let description = command.description.as_deref().unwrap_or("");
                            let line = Line::from(vec![
                                Span::styled(
                                    format!(" /{} ", command.name),
                                    Style::default().fg(Color::Cyan),
                                ),
                                Span::styled(format!(" {description}"), MUTED),
                            ]);
                            if row == index {
                                line.style(Style::default().add_modifier(Modifier::REVERSED))
                            } else {
                                line
                            }
                        })
                        .collect()
                }
                None if self.focus == Focus::Input
                    && self.editor.mode() == demi_editor::Mode::Insert
                    && self.editor.text().starts_with('/')
                    && !self.editor.text().contains(char::is_whitespace) =>
                {
                    vec![Line::from("  Loading slash commands…")]
                }
                None => return,
            }
        };
        // Cover only the transcript, never the agent header above it.
        let room = input.y.saturating_sub(self.transcript_inner.y);
        let height = (lines.len() as u16 + 2).min(room);
        if height < 3 {
            return;
        }
        let area = Rect::new(input.x, input.y - height, input.width, height);
        self.slash_popup = Some((area, first));
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Color::Cyan);
        frame.render_widget(Clear, area);
        frame.render_widget(Paragraph::new(Text::from(lines)).block(block), area);
    }

    fn draw_agent_header(&self, frame: &mut ratatui::Frame<'_>, area: Rect, agent: &AgentRow) {
        let usage = agent.usage.as_ref();
        let cost = usage
            .and_then(|u| u.cost_usd)
            .map_or_else(|| "—".into(), |c| format!("${c:.4}"));
        let ctx = usage.and_then(|u| u.context.as_ref());
        let percent = ctx
            .and_then(|c| c.percent)
            .map_or_else(|| "—".into(), |p| format!("{p:.0}%"));
        let tokens = usage.map_or_else(
            || "tokens —".into(),
            |u| format!("↓{} ↑{}", compact(u.input), compact(u.output)),
        );
        let harness = match &agent.harness {
            HarnessId::Pi => "Pi".to_owned(),
            HarnessId::Claude => "Claude".to_owned(),
            HarnessId::Acp(name) => format!("ACP:{name}"),
        };
        let model = model_label(agent);
        let workspace = match (&agent.workspace_id, &agent.jj_workspace) {
            (Some(_), Some(jj)) => format!("ws:{jj}@"),
            (Some(w), None) => format!("ws:{w}"),
            (None, _) => "shared".into(),
        };
        let diff = agent.diffstat.map_or_else(
            || "diff —".into(),
            |d| format!("diff {} files +{} -{}", d.files, d.added, d.removed),
        );
        // The director has no project directory or workspace of its own.
        let director = agent.role == Role::Director;
        let place = if director {
            String::new()
        } else {
            format!(" · {workspace} · {}", agent.cwd.display())
        };
        let first = Line::from(vec![
            Span::styled(
                agent.name.clone(),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD | Modifier::REVERSED),
            ),
            Span::raw(format!(" {harness} · {model}{place}")),
        ]);
        // Cache counters remain in usage telemetry; omit them here so the
        // worker's diff and workspace warnings are not crowded off this row.
        let mut second = vec![Span::styled(
            format!("{} · {percent} · {cost} · {tokens}", status_label(agent)),
            MUTED,
        )];
        if !director {
            second.push(Span::raw(format!(" · {diff}")));
        }
        if agent.workspace_stale {
            second.push(Span::styled(" · stale", Style::default().fg(Color::Yellow)));
        }
        if let Some(notice) = &agent.workspace_notice {
            second.push(Span::styled(
                format!(" · {notice}"),
                Style::default().fg(Color::Yellow),
            ));
        }
        let second = Line::from(second);
        frame.render_widget(Paragraph::new(vec![first, second]), area);
    }

    fn draw_transcript(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        // Keep a one-cell gutter on either side without spending rows on a frame.
        let inner = Rect::new(
            area.x.saturating_add(1),
            area.y,
            area.width.saturating_sub(2),
            area.height,
        );
        self.transcript_inner = inner;
        let height = inner.height as usize;
        self.transcript.graphics = self.kitty;
        let was_at_bottom = self.transcript.scroll >= self.previous_transcript_max;
        let _lines = self.transcript.layout(inner.width as usize);
        let max_scroll = self.transcript.max_scroll(height);
        if was_at_bottom {
            self.transcript.scroll = max_scroll;
        } else {
            self.transcript.scroll = self.transcript.scroll.min(max_scroll);
        }
        self.previous_transcript_max = max_scroll;
        if self.kitty.is_some() {
            self.frame_images = self.transcript.visible_images(height);
            self.frame_live = Some(self.transcript.image_ids());
        }
        let visible = self.transcript.visible(height).to_vec();
        frame.render_widget(Paragraph::new(Text::from(visible)), inner);
        if self
            .transcript_drag
            .as_ref()
            .is_some_and(|drag| !self.drag_matches(drag))
        {
            self.transcript_drag = None;
        }
        if let Some(drag) = &self.transcript_drag
            && drag.moved
            && drag.selectable
        {
            for (y, columns) in selected_cells(&drag.rows, drag.anchor, drag.end) {
                for x in columns.take(inner.width as usize) {
                    if x < inner.width as usize {
                        frame.buffer_mut()[(inner.x + x as u16, inner.y + y as u16)]
                            .set_style(Style::new().reversed());
                    }
                }
            }
        }
        if self.copied_until.is_some() && inner.height > 0 && inner.width >= 7 {
            let toast = Rect::new(inner.right() - 7, inner.y, 7, 1);
            frame.render_widget(Clear, toast);
            frame.render_widget(
                Paragraph::new("Copied!").style(Style::new().green().bold()),
                toast,
            );
        }
    }

    fn draw_picker(&self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(picker) = &self.picker else {
            return;
        };
        let modal = centered_rect(76, 70, area);
        frame.render_widget(Clear, modal);
        let (title, count) = match picker.kind {
            PickerKind::Model => (
                " Choose model · ↑/↓ move · enter select · esc cancel ",
                picker.models.models.len(),
            ),
            PickerKind::Thinking => (
                " Choose thinking level · ↑/↓ move · enter select · esc cancel ",
                picker.models.thinking_levels.len(),
            ),
        };
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Color::Cyan);
        let inner = block.inner(modal);
        frame.render_widget(block, modal);
        if count == 0 || inner.height == 0 {
            return;
        }
        let visible = inner.height as usize;
        let start = picker
            .index
            .saturating_sub(visible / 2)
            .min(count.saturating_sub(visible));
        let lines = (start..count.min(start.saturating_add(visible)))
            .map(|index| {
                let (label, detail) = match picker.kind {
                    PickerKind::Model => {
                        let model = &picker.models.models[index];
                        let label = format!("{}/{}", model.provider, model.id);
                        let detail = model.name.clone().unwrap_or_default();
                        (label, detail)
                    }
                    PickerKind::Thinking => {
                        (picker.models.thinking_levels[index].clone(), String::new())
                    }
                };
                let marker = if index == picker.index { "› " } else { "  " };
                let style = if index == picker.index {
                    Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
                } else {
                    Style::default()
                };
                Line::from(format!("{marker}{label}  {detail}")).style(style)
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(Text::from(lines)), inner);
    }

    fn draw_inbox(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let title = if self.narrow && !self.inbox_detail_open {
            format!(
                " Inbox {}/{} · j/k select · Enter open · Esc back ",
                self.inbox_index.saturating_add(1).min(self.requests.len()),
                self.requests.len()
            )
        } else if self.narrow {
            format!(
                " Request {}/{} · Esc list ",
                self.inbox_index.saturating_add(1).min(self.requests.len()),
                self.requests.len()
            )
        } else {
            format!(
                " Inbox {}/{} · alt+←/→ request · ctrl+x cancel · esc back ",
                self.inbox_index.saturating_add(1).min(self.requests.len()),
                self.requests.len()
            )
        };
        let outer = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(Color::Yellow);
        let inner = outer.inner(area);
        frame.render_widget(outer, area);
        let parts = if self.narrow && self.inbox_detail_open {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(0), Constraint::Min(1)])
                .split(inner)
        } else if self.narrow {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(0)])
                .split(inner)
        } else {
            Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(35), Constraint::Percentage(65)])
                .split(inner)
        };
        let list_block = if self.narrow {
            Block::default()
        } else {
            Block::bordered().title(" Requests ")
        };
        self.inbox_list_rect = if self.narrow && self.inbox_detail_open {
            Rect::default()
        } else if self.narrow {
            inner
        } else {
            list_block.inner(parts[0])
        };
        let detail_block = if self.narrow {
            Block::default()
        } else {
            Block::bordered().title(" Request ")
        };
        let detail = if self.narrow {
            parts[1]
        } else {
            detail_block.inner(parts[1])
        };
        self.inbox_detail_rect = if self.narrow && !self.inbox_detail_open {
            inner
        } else {
            detail
        };
        if !self.narrow {
            frame.render_widget(detail_block, parts[1]);
        }

        let list_height = self.inbox_list_rect.height as usize;
        let max_scroll = self.requests.len().saturating_sub(list_height);
        self.inbox_scroll = self.inbox_scroll.min(max_scroll);
        if !self.inbox_free_scroll && list_height > 0 {
            if self.inbox_index < self.inbox_scroll {
                self.inbox_scroll = self.inbox_index;
            } else if self.inbox_index >= self.inbox_scroll.saturating_add(list_height) {
                self.inbox_scroll = self
                    .inbox_index
                    .saturating_add(1)
                    .saturating_sub(list_height);
            }
        }
        let list_items = self
            .requests
            .iter()
            .enumerate()
            .skip(self.inbox_scroll)
            .map(|(i, request)| {
                let agent = self
                    .agents
                    .iter()
                    .find(|a| a.id == request.agent_id)
                    .map_or("?", |a| a.name.as_str());
                let message = request_message(request).replace('\n', " ");
                let line = Line::from(vec![
                    Span::styled(format!("{agent} "), Style::default().fg(Color::Cyan)),
                    Span::raw(message),
                ]);
                let style = if i == self.inbox_index {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                ListItem::new(line.style(style))
            })
            .collect::<Vec<_>>();
        if !self.narrow || !self.inbox_detail_open {
            frame.render_widget(List::new(list_items).block(list_block), parts[0]);
        }
        if self.narrow && !self.inbox_detail_open {
            return;
        }
        let Some(form) = self.selected_form() else {
            frame.render_widget(Paragraph::new("No open requests"), detail);
            return;
        };
        let content = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(40),
                Constraint::Length(1),
                Constraint::Min(3),
            ])
            .split(detail);
        let mut detail_lines: Vec<_> = Vec::new();
        if self.narrow && self.inbox_detail_open {
            let asker = self
                .requests
                .get(self.inbox_index)
                .and_then(|request| {
                    self.agents
                        .iter()
                        .find(|agent| agent.id == request.agent_id)
                })
                .map_or("?", |agent| agent.name.as_str());
            detail_lines.push(Line::from(format!("From {asker}")).dim());
        }
        detail_lines.extend(
            form.message
                .lines()
                .map(|l| Line::from(l.to_owned()).bold()),
        );
        if let Some(hint) = &form.hint {
            detail_lines.extend(hint.lines().map(|l| Line::from(l.to_owned()).dim()));
        }
        detail_lines.push(Line::from("PgUp/PgDn scroll prompt").dim());
        let prompt_rows: Vec<_> = detail_lines
            .into_iter()
            .flat_map(|line| demi_render::wrap::wrap_line(line, content[0].width as usize))
            .collect();
        let max_scroll = prompt_rows
            .len()
            .saturating_sub(content[0].height as usize)
            .min(u16::MAX as usize) as u16;
        self.prompt_scroll = self.prompt_scroll.min(max_scroll);
        frame.render_widget(
            Paragraph::new(
                prompt_rows
                    .into_iter()
                    .skip(self.prompt_scroll as usize)
                    .take(content[0].height as usize)
                    .collect::<Vec<_>>(),
            ),
            content[0],
        );
        // How to answer this form; ctrl+x cancels every kind (the status
        // stays in the footer).
        let hint = if form.is_text {
            "enter submit · ctrl+x cancel"
        } else {
            "j/k choose · enter answer · ctrl+x cancel"
        };
        frame.render_widget(Paragraph::new(hint).style(MUTED), content[1]);
        if form.is_text {
            self.inbox_editor
                .set_viewport_width(content[2].width.saturating_sub(3) as usize);
            let editor = EditorView {
                editor: &self.inbox_editor,
                border: Color::Yellow,
            };
            if let Some(cursor) = editor.render_with_cursor(content[2], frame.buffer_mut()) {
                frame.set_cursor_position(cursor);
            }
        } else {
            let choices_area = content[2];
            let mut lines = Vec::new();
            let mut selected_row = 0;
            for (i, choice) in form.choices.iter().enumerate() {
                let selected = i == self.choice_index;
                if selected {
                    selected_row = lines.len();
                }
                let style = if selected {
                    Style::default().fg(Color::Yellow).bold()
                } else {
                    Style::default()
                };
                let mark = if selected { "›" } else { " " };
                lines.extend(demi_render::wrap::wrap_line(
                    Line::styled(format!("{mark} {}. {}", i + 1, choice.label), style),
                    choices_area.width as usize,
                ));
                if let Some(description) = &choice.description {
                    lines.extend(demi_render::wrap::wrap_line(
                        Line::from(description.clone()).dim(),
                        choices_area.width as usize,
                    ));
                }
            }
            let height = choices_area.height as usize;
            if selected_row < self.choice_scroll {
                self.choice_scroll = selected_row;
            }
            if selected_row >= self.choice_scroll.saturating_add(height) {
                self.choice_scroll = selected_row.saturating_add(1).saturating_sub(height);
            }
            frame.render_widget(
                Paragraph::new(
                    lines
                        .into_iter()
                        .skip(self.choice_scroll)
                        .take(height)
                        .collect::<Vec<_>>(),
                ),
                choices_area,
            );
        }
    }
}

/// The model and thinking level in Pi's own `--model` notation,
/// `provider/id:<thinking>`, so a bare level never reads as something else.
fn model_label(agent: &AgentRow) -> String {
    let model = agent.model.as_deref().unwrap_or("default model");
    match agent.thinking.as_deref() {
        Some(thinking) => format!("{model}:{thinking}"),
        None => model.to_owned(),
    }
}

fn editor_key(event: KeyEvent) -> Option<Key> {
    let code = match event.code {
        CrosstermKeyCode::Char(c) => KeyCode::Char(c),
        CrosstermKeyCode::Enter => KeyCode::Enter,
        CrosstermKeyCode::Esc => KeyCode::Esc,
        CrosstermKeyCode::Backspace => KeyCode::Backspace,
        CrosstermKeyCode::Delete => KeyCode::Delete,
        CrosstermKeyCode::Tab | CrosstermKeyCode::BackTab => KeyCode::Tab,
        CrosstermKeyCode::Left => KeyCode::Left,
        CrosstermKeyCode::Right => KeyCode::Right,
        CrosstermKeyCode::Up => KeyCode::Up,
        CrosstermKeyCode::Down => KeyCode::Down,
        CrosstermKeyCode::Home => KeyCode::Home,
        CrosstermKeyCode::End => KeyCode::End,
        _ => return None,
    };
    Some(Key {
        code,
        ctrl: event.modifiers.contains(KeyModifiers::CONTROL),
        alt: event.modifiers.contains(KeyModifiers::ALT),
        shift: event.modifiers.contains(KeyModifiers::SHIFT),
    })
}

#[derive(Clone, Debug)]
struct Choice {
    value: Value,
    label: String,
    description: Option<String>,
}

#[derive(Clone, Debug)]
struct RequestForm {
    message: String,
    hint: Option<String>,
    choices: Vec<Choice>,
    initial_text: Option<String>,
    is_text: bool,
    boolean: bool,
}

impl RequestForm {
    fn from_request(request: &InteractionRequest) -> RequestForm {
        match &request.body {
            RequestBody::Permission(permission) => {
                let wire = serde_json::to_value(permission).unwrap_or_default();
                let choices = wire["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|o| Choice {
                        value: o["optionId"].clone(),
                        label: o["name"].as_str().unwrap_or("permission").to_owned(),
                        description: Some(o["kind"].as_str().unwrap_or_default().replace('_', " ")),
                    })
                    .collect();
                RequestForm {
                    message: format!(
                        "Allow {}?",
                        wire["toolCall"]["title"]
                            .as_str()
                            .unwrap_or("tool operation")
                    ),
                    hint: (!wire["toolCall"]["rawInput"].is_null())
                        .then(|| wire["toolCall"]["rawInput"].to_string()),
                    choices,
                    initial_text: None,
                    is_text: false,
                    boolean: false,
                }
            }
            RequestBody::Elicitation(elicitation) => {
                let wire = serde_json::to_value(elicitation).unwrap_or_default();
                let message = wire["message"]
                    .as_str()
                    .unwrap_or("Input requested")
                    .to_owned();
                let schema = &wire["requestedSchema"];
                let property = &schema["properties"]["answer"];
                let mut choices = Vec::new();
                let mut initial_text = None;
                let mut is_text = false;
                let mut boolean = false;
                if let Some(values) = property["enum"].as_array() {
                    choices = values
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|value| Choice {
                            value: json!(value),
                            label: value.into(),
                            description: None,
                        })
                        .collect();
                } else if let Some(values) = property["oneOf"].as_array() {
                    choices = values
                        .iter()
                        .map(|v| Choice {
                            value: v["const"].clone(),
                            label: v["title"].as_str().unwrap_or("Option").to_owned(),
                            description: v["description"].as_str().map(str::to_owned),
                        })
                        .collect();
                } else if property["type"] == "boolean" {
                    boolean = true;
                    choices = vec![
                        Choice {
                            value: json!(true),
                            label: "Yes".into(),
                            description: None,
                        },
                        Choice {
                            value: json!(false),
                            label: "No".into(),
                            description: None,
                        },
                    ];
                } else if property["type"] == "string" {
                    is_text = true;
                    initial_text = property["default"].as_str().map(str::to_owned);
                }
                RequestForm {
                    message,
                    hint: property["description"].as_str().map(str::to_owned),
                    choices,
                    initial_text,
                    is_text,
                    boolean,
                }
            }
        }
    }
}

fn request_message(request: &InteractionRequest) -> String {
    RequestForm::from_request(request).message
}

fn response_for(
    request: &InteractionRequest,
    answer: Value,
    cancel: bool,
) -> Result<InteractionResponse, serde_json::Error> {
    let wire = match &request.body {
        RequestBody::Elicitation(_) if cancel => {
            json!({"kind":"elicitation","response":{"action":"cancel"}})
        }
        RequestBody::Elicitation(_) => {
            json!({"kind":"elicitation","response":{"action":"accept","content":{"answer":answer}}})
        }
        RequestBody::Permission(_) if cancel => {
            json!({"kind":"permission","response":{"outcome":{"outcome":"cancelled"}}})
        }
        RequestBody::Permission(_) => {
            json!({"kind":"permission","response":{"outcome":{"outcome":"selected","optionId":answer}}})
        }
    };
    serde_json::from_value(wire)
}

fn external_edit(text: &str) -> Result<String, String> {
    let editor =
        std::env::var("EDITOR").map_err(|_| "Set $EDITOR to edit this input".to_owned())?;
    let mut args = shlex::split(&editor).ok_or_else(|| "$EDITOR has invalid quoting".to_owned())?;
    if args.is_empty() {
        return Err("$EDITOR is empty".into());
    }
    let program = args.remove(0);
    let mut file =
        tempfile::NamedTempFile::new().map_err(|e| format!("create editor file: {e}"))?;
    file.write_all(text.as_bytes())
        .map_err(|e| format!("write editor file: {e}"))?;
    file.flush()
        .map_err(|e| format!("flush editor file: {e}"))?;
    let path = file.path().to_owned();
    let result = with_terminal_suspended(|| Command::new(program).args(args).arg(path).status())
        .map_err(|e| format!("suspend terminal for $EDITOR: {e}"))?
        .map_err(|e| format!("run $EDITOR: {e}"))?;
    if !result.success() {
        return Err(format!("$EDITOR exited with {result}"));
    }
    let edited =
        std::fs::read_to_string(file.path()).map_err(|e| format!("read editor result: {e}"))?;
    Ok(drop_added_newline(text, edited))
}

/// Editors end a saved file with a newline; drop it unless the draft already had one.
fn drop_added_newline(original: &str, mut edited: String) -> String {
    if !original.ends_with('\n') && edited.ends_with('\n') {
        edited.pop();
        if edited.ends_with('\r') {
            edited.pop();
        }
    }
    edited
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - height) / 2),
            Constraint::Percentage(height),
            Constraint::Percentage((100 - height) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - width) / 2),
            Constraint::Percentage(width),
            Constraint::Percentage((100 - width) / 2),
        ])
        .split(vertical[1])[1]
}

fn input_border(focus: Focus, editor: &Editor) -> Color {
    if focus == Focus::Input {
        if editor.mode() == demi_editor::Mode::Insert {
            Color::Green
        } else {
            Color::Cyan
        }
    } else {
        // The theme's own foreground: ANSI dark gray is near-white on some
        // light themes.
        Color::Reset
    }
}

/// The agent is launching or mid-turn: the footer spinner animates for it.
fn working(row: &AgentRow) -> bool {
    match row.lifecycle {
        Lifecycle::Starting => true,
        Lifecycle::Running => matches!(
            row.status,
            RunStatus::Starting
                | RunStatus::Thinking
                | RunStatus::Tool
                | RunStatus::Compacting
                | RunStatus::Retrying
        ),
        _ => false,
    }
}

fn status_glyph(row: &AgentRow) -> &'static str {
    match row.status {
        RunStatus::Starting => "◌",
        RunStatus::Idle => "○",
        RunStatus::Thinking => "◐",
        RunStatus::Tool => "⚙",
        RunStatus::WaitingInput => "?",
        RunStatus::Compacting => "↻",
        RunStatus::Retrying => "…",
        RunStatus::RateLimited => "⏸",
        RunStatus::Error => "!",
    }
}

/// The status shown for an agent: a failed agent never ran a turn, so it
/// reads `failed` rather than its initial turn status.
fn status_label(agent: &AgentRow) -> &'static str {
    match agent.lifecycle {
        Lifecycle::Failed { .. } => "failed",
        _ => status_name(agent.status),
    }
}

fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Starting => "starting",
        RunStatus::Idle => "idle",
        RunStatus::Thinking => "thinking",
        RunStatus::Tool => "tool",
        RunStatus::WaitingInput => "waiting input",
        RunStatus::Compacting => "compacting",
        RunStatus::Retrying => "retrying",
        RunStatus::RateLimited => "rate limited",
        RunStatus::Error => "error",
    }
}

/// One tree row: keep a recognizable name and selection before optional
/// activity detail. Open questions, cost and context are retained before a
/// long status/tool name is allowed to consume their space.
fn tree_row(
    agent: &AgentRow,
    level: usize,
    disclosure: &str,
    tool: Option<&str>,
    selected: bool,
    width: usize,
) -> Line<'static> {
    let live = matches!(agent.lifecycle, Lifecycle::Running | Lifecycle::Starting);
    let (word, word_style) = if live {
        let word = match (agent.status, tool, &agent.last_activity) {
            (RunStatus::Tool, Some(tool), _) => tool.to_owned(),
            (RunStatus::Thinking | RunStatus::Tool, _, Some(activity)) => activity.summary.clone(),
            (status, _, _) => status_name(status).to_owned(),
        };
        (word, status_style(agent.status))
    } else {
        (
            lifecycle_name(&agent.lifecycle),
            lifecycle_style(&agent.lifecycle),
        )
    };
    // M3-02: the working copy was rewritten elsewhere; Demi updates it
    // before the next turn.
    let word = if agent.workspace_stale {
        format!("{word} stale")
    } else {
        word
    };
    let usage = agent.usage.as_ref();
    let percent = usage
        .and_then(|u| u.context.as_ref()?.percent)
        .map(|p| Span::styled(format!(" {p:.0}%"), Style::default().dim()));
    let cost = usage
        .and_then(|u| u.cost_usd)
        .map(|cost| Span::styled(format!(" {}", dollars(cost)), Style::default().dim()));
    let requests = (agent.open_requests > 0).then(|| {
        Span::styled(
            format!(" ?{}", agent.open_requests),
            Style::default().fg(Color::Yellow).bold(),
        )
    });

    // Identity wins over optional metadata; keep the glyph and question badge
    // alongside it, reducing indentation first when the row is tight.
    let name_width = Line::from(agent.name.as_str()).width();
    let fixed_width = 6 + requests.as_ref().map_or(0, Span::width);
    let min_name_width = name_width.min(width.saturating_sub(fixed_width)).max(1);
    let indent_width = level
        .saturating_mul(2)
        .min(width.saturating_sub(min_name_width.saturating_add(fixed_width)));
    let director_mark = if agent.role == Role::Director {
        "D"
    } else {
        " "
    };
    let prefix = format!(
        "{}{} {director_mark} ",
        " ".repeat(indent_width),
        disclosure
    );
    let full_name = format!("{prefix}{}", agent.name);
    let name_floor = Span::raw(prefix.clone()).width() + min_name_width;
    let meta_budget = width.saturating_sub(name_floor.saturating_add(1));

    // After the name, prioritize questions, cost and context over activity
    // prose. The glyph still conveys state when its word does not fit.
    let glyph = Span::raw(status_glyph(agent).to_owned());
    let mut used = glyph.width();
    let include_requests = requests
        .as_ref()
        .is_some_and(|span| used + span.width() <= meta_budget);
    if include_requests {
        used += requests.as_ref().unwrap().width();
    }
    let include_cost = cost
        .as_ref()
        .is_some_and(|span| used + span.width() <= meta_budget);
    if include_cost {
        used += cost.as_ref().unwrap().width();
    }
    let include_percent = percent
        .as_ref()
        .is_some_and(|span| used + span.width() <= meta_budget);
    if include_percent {
        used += percent.as_ref().unwrap().width();
    }
    let word_budget = meta_budget.saturating_sub(used.saturating_add(1));
    let word = (word_budget >= 3).then(|| {
        demi_render::wrap::truncate(Line::from(Span::styled(word, word_style)), word_budget)
    });

    let mut meta_spans = vec![glyph];
    if let Some(word) = word {
        meta_spans.push(Span::raw(" "));
        meta_spans.extend(word.spans);
    }
    if include_percent {
        meta_spans.push(percent.unwrap());
    }
    if include_cost {
        meta_spans.push(cost.unwrap());
    }
    if include_requests {
        meta_spans.push(requests.unwrap());
    }
    let meta = Line::from(meta_spans);
    let name_room = width.saturating_sub(meta.width().saturating_add(1));
    let name = demi_render::wrap::truncate(Line::from(full_name), name_room);
    let name_style = if selected {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else if live {
        Style::default()
    } else {
        Style::default().dim()
    };
    let pad = width.saturating_sub(name.width() + meta.width()).max(1);
    let mut spans: Vec<Span<'static>> = name
        .spans
        .into_iter()
        .map(|s| s.patch_style(name_style))
        .collect();
    spans.push(Span::raw(" ".repeat(pad)));
    spans.extend(meta.spans);
    demi_render::wrap::truncate(Line::from(spans), width)
}

fn dollars(cost: f64) -> String {
    if cost < 10.0 {
        format!("${cost:.2}")
    } else {
        format!("${cost:.0}")
    }
}

/// Orders names with digit runs compared as numbers: `w2` before `w10`.
fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(x), Some(y)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len());
        };
        let ord = if x.is_ascii_digit() && y.is_ascii_digit() {
            let run = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let (na, nb) = (run(a), run(b));
            let (da, db) = (
                a[..na].trim_start_matches('0'),
                b[..nb].trim_start_matches('0'),
            );
            let ord = da.len().cmp(&db.len()).then_with(|| da.cmp(db));
            a = &a[na..];
            b = &b[nb..];
            ord
        } else {
            a = &a[x.len_utf8()..];
            b = &b[y.len_utf8()..];
            x.cmp(&y)
        };
        if ord.is_ne() {
            return ord;
        }
    }
}

const HELP: &[(&str, &[(&str, &str)])] = &[
    (
        "Anywhere (outside typing)",
        &[
            ("tab, click", "next pane / focus pane"),
            ("shift+tab", "cycle thinking level"),
            ("i", "type a message"),
            ("r", "focus inbox pane"),
            ("?", "this help"),
            ("ctrl+c", "interrupt agent"),
            ("q", "quit (agents pane)"),
        ],
    ),
    (
        "Agents",
        &[
            ("j/k", "next/prev agent"),
            ("J/K", "next/prev needing input"),
            ("pgup/pgdn", "move 10 agents"),
            ("enter", "fold (narrow: open transcript)"),
            ("h/l, ←/→", "fold/unfold subagents"),
            ("g", "the director"),
        ],
    ),
    (
        "Transcript",
        &[
            ("j/k, pgup/pgdn", "scroll"),
            (",/.", "prev/next expandable row"),
            ("enter/click", "expand/collapse"),
            ("esc", "back to agents (narrow)"),
        ],
    ),
    (
        "Message",
        &[
            ("enter", "send"),
            ("alt+enter", "send follow-up"),
            ("shift+enter, ctrl+j", "new line"),
            ("esc", "normal mode / leave input"),
            ("ctrl+g", "edit in $EDITOR"),
            ("/", "slash commands: ↑/↓ choose, tab complete"),
            ("@", "paths: ↑/↓ choose, tab/enter insert, esc close"),
            ("/model, /thinking + space", "open the picker"),
        ],
    ),
    (
        "Inbox",
        &[
            ("j/k, enter", "choose/answer"),
            ("y/n", "yes/no"),
            ("x, ctrl+x", "decline"),
            ("alt+←/→", "prev/next request"),
            ("wheel/click", "scroll/select request"),
            ("esc", "return to previous pane"),
        ],
    ),
];

/// Draws the pending space leader's available actions in a floating pane.
fn draw_leader(frame: &mut ratatui::Frame<'_>, area: Rect) {
    let width = 62.min(area.width);
    let height = 7.min(area.height);
    if width < 3 || height < 3 {
        return;
    }
    let popup = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + area.height.saturating_sub(height + 1),
        width,
        height,
    );
    let block = Block::bordered().title(" Leader ");
    let lines = vec![
        Line::from(vec![
            Span::styled(" a ", Style::default().fg(Color::Cyan)),
            Span::raw("attach   "),
            Span::styled(" r ", Style::default().fg(Color::Cyan)),
            Span::raw("inbox"),
        ]),
        Line::from(vec![
            Span::styled(" s ", Style::default().fg(Color::Cyan)),
            Span::raw("park     "),
            Span::styled(" x ", Style::default().fg(Color::Cyan)),
            Span::raw("kill"),
        ]),
        Line::from(vec![
            Span::styled(" R ", Style::default().fg(Color::Cyan)),
            Span::raw("resume   "),
            Span::styled("ctrl+r", Style::default().fg(Color::Cyan)),
            Span::raw(" resume all"),
        ]),
        Line::from(vec![
            Span::styled(" ? ", Style::default().fg(Color::Cyan)),
            Span::raw("help"),
        ]),
    ];
    frame.render_widget(Clear, popup);
    frame.render_widget(Paragraph::new(lines).block(block).style(MUTED), popup);
}

/// Draws the help overlay and returns the scroll it used: two columns when
/// they fit, otherwise one column that j/k scroll.
fn draw_help(frame: &mut ratatui::Frame<'_>, area: Rect, scroll: u16) -> u16 {
    // Two columns sized to their entries when they fit the terminal;
    // otherwise one scrolling column, so no entry is ever clipped.
    let mut lines = [Vec::new(), Vec::new()];
    for (i, (section, keys)) in HELP.iter().enumerate() {
        // Anywhere, Agents and Transcript left; Message and Inbox right.
        let column = usize::from(i >= 3);
        lines[column].push(Line::from(*section).bold());
        for (key, what) in *keys {
            lines[column].push(Line::from(vec![
                Span::styled(format!("  {key}  "), Style::default().fg(Color::Cyan)),
                Span::raw(*what),
            ]));
        }
    }
    let column_width = |lines: &[Line<'_>]| lines.iter().map(Line::width).max().unwrap_or(0);
    let mut widths = [column_width(&lines[0]), column_width(&lines[1])];
    // Borders plus one column of gap between the two columns. When the
    // columns don't fit side by side, each takes half and wraps.
    if widths[0] + widths[1] + 3 > area.width as usize {
        let half = (area.width as usize).saturating_sub(3) / 2;
        widths = [half, half];
        for (column, width) in lines.iter_mut().zip(widths) {
            *column = std::mem::take(column)
                .into_iter()
                .flat_map(|line| {
                    // A wrapped description continues under itself.
                    let indent = (line.spans.len() > 1).then(|| line.spans[0].width());
                    demi_render::wrap::wrap_line_indent(line, width.max(1), indent)
                })
                .collect();
        }
    }
    let width = widths[0] + widths[1] + 3;
    let height = lines[0].len().max(lines[1].len()) + 2;
    if width > area.width as usize || height > area.height as usize {
        let modal = Rect::new(area.x, area.y, area.width, area.height);
        let block = Block::bordered().title(" Keys · j/k scroll · esc closes ");
        let inner = block.inner(modal);
        let mut lines = Vec::new();
        for (section, keys) in HELP {
            lines.push(Line::from(*section).bold());
            for (key, what) in *keys {
                let key = Span::styled(format!(" {key} "), Style::default().fg(Color::Cyan));
                // Too long for one row: the description goes on its own.
                if key.width() + Span::raw(*what).width() > inner.width as usize {
                    lines.push(Line::from(key));
                    lines.push(Line::from(format!("     {what}")));
                } else {
                    lines.push(Line::from(vec![key, Span::raw(*what)]));
                }
            }
        }
        let scroll = scroll.min((lines.len() as u16).saturating_sub(inner.height));
        frame.render_widget(Clear, modal);
        frame.render_widget(
            Paragraph::new(lines)
                .block(block)
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0)),
            modal,
        );
        return scroll;
    }
    let (width, height) = (width as u16, height as u16);
    let modal = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let block = Block::bordered().title(" Keys · esc / ? closes ");
    let inner = block.inner(modal);
    frame.render_widget(Clear, modal);
    frame.render_widget(block, modal);
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(widths[0] as u16 + 1),
            Constraint::Length(widths[1] as u16),
        ])
        .split(inner);
    for (area, lines) in columns.iter().zip(lines) {
        frame.render_widget(Paragraph::new(lines), *area);
    }
    0
}

/// The `interrupted` agents in Resume-all order (DESIGN §4): directors
/// first, then workers by most recent activity.
pub fn resume_all_order(rows: &[AgentRow]) -> Vec<AgentId> {
    let mut rows: Vec<&AgentRow> = rows
        .iter()
        .filter(|r| matches!(r.lifecycle, Lifecycle::Interrupted { .. }))
        .collect();
    rows.sort_by_key(|r| {
        (
            r.role != Role::Director,
            std::cmp::Reverse(r.last_activity.as_ref().map(|a| a.at)),
        )
    });
    rows.into_iter().map(|r| r.id.clone()).collect()
}

/// A queued message the owner sent (or one Demi can't attribute), which
/// alt+↑ gives back; what agents and Demi queued stays queued.
fn owner_queued(queued: &QueuedMessage) -> bool {
    matches!(queued.origin, None | Some(Origin::Human))
}

/// Extension widgets, the queue and extension status entries, as Pi draws
/// them around its input: (lines above, lines below).
fn around_input(agent: &AgentRow) -> (Vec<Line<'static>>, Vec<Line<'static>>) {
    let widget_lines = |placement| {
        agent
            .widgets
            .iter()
            .filter(move |w| w.placement == placement)
            .flat_map(|w| w.lines.iter().map(|l| Line::from(plain_text(l))))
    };
    let mut above: Vec<Line<'static>> = widget_lines(WidgetPlacement::AboveEditor).collect();
    // The owner's own queued messages, one line each as in Pi; what agents,
    // the director or Demi queued folds into one count line.
    for queued in agent.queued.iter().filter(|q| owner_queued(q)) {
        let kind = if queued.follow_up {
            "Follow-up"
        } else {
            "Steering"
        };
        let text = plain_text(queued.text.lines().next().unwrap_or_default());
        above.push(Line::styled(format!("{kind}: {text}"), MUTED));
    }
    let count = |origin| {
        agent
            .queued
            .iter()
            .filter(|q| q.origin == Some(origin))
            .count()
    };
    let others: Vec<String> = [
        (Origin::Agent, "agents"),
        (Origin::Director, "director"),
        (Origin::Demi, "Demi"),
    ]
    .into_iter()
    .filter_map(|(origin, label)| match count(origin) {
        0 => None,
        n => Some(format!("{n} from {label}")),
    })
    .collect();
    if !others.is_empty() {
        above.push(Line::styled(
            format!("Also queued: {}", others.join(", ")),
            MUTED,
        ));
    }
    if agent.queued.iter().any(owner_queued) {
        above.push(Line::styled("↳ alt+↑ to edit your queued messages", MUTED));
    }
    // Messages a stop took out of the capacity queue: delivered with the
    // next send or resume.
    if agent.held > 0 {
        above.push(Line::styled(
            format!("Held: {} until the next send or resume", agent.held),
            MUTED,
        ));
    }
    // The status line first, so a tall lower widget can't push it out.
    let mut below = Vec::new();
    if !agent.extension_status.is_empty() {
        let status = agent
            .extension_status
            .values()
            .map(|text| plain_text(text))
            .collect::<Vec<_>>()
            .join(" · ");
        below.push(Line::styled(status, MUTED));
    }
    below.extend(widget_lines(WidgetPlacement::BelowEditor));
    (above, below)
}

/// Extension text without terminal escapes or control characters; Demi
/// draws with its own styles.
fn plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                // CSI `ESC [ … final` or OSC `ESC ] … BEL/ST`; else one char.
                match chars.next() {
                    Some('[') => {
                        for c in chars.by_ref() {
                            if ('@'..='~').contains(&c) {
                                break;
                            }
                        }
                    }
                    // `ESC ( B` and friends: intermediates, then one final.
                    Some(' '..='/') => {
                        while chars.next_if(|c| (' '..='/').contains(c)).is_some() {}
                        chars.next();
                    }
                    Some(']') => {
                        while let Some(c) = chars.next() {
                            if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some())
                            {
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn slash_parts(text: &str) -> Option<(&str, &str)> {
    let body = text.strip_prefix('/')?;
    let end = body.find(char::is_whitespace).unwrap_or(body.len());
    Some((&body[..end], body[end..].trim_start()))
}

fn unquote_path(path: &str) -> &str {
    if path.len() >= 2
        && matches!(path.as_bytes()[0], b'\'' | b'"')
        && path.as_bytes()[path.len() - 1] == path.as_bytes()[0]
    {
        &path[1..path.len() - 1]
    } else {
        path
    }
}

fn status_style(status: RunStatus) -> Style {
    match status {
        RunStatus::Idle => Style::default().dim(),
        RunStatus::Error => Style::default().fg(Color::Red),
        RunStatus::WaitingInput | RunStatus::RateLimited | RunStatus::Retrying => {
            Style::default().fg(Color::Yellow)
        }
        _ => Style::default().fg(Color::Cyan),
    }
}

fn lifecycle_name(lifecycle: &Lifecycle) -> String {
    match lifecycle {
        Lifecycle::Queued => "queued".into(),
        Lifecycle::Starting => "starting".into(),
        Lifecycle::Running => "running".into(),
        Lifecycle::Parked { auto: Some(info) } => {
            format!("auto-parked: idle {}m", info.idle_minutes)
        }
        Lifecycle::Parked { auto: None } => "parked".into(),
        Lifecycle::Stopped(reason) => format!("stopped:{reason:?}").to_lowercase(),
        Lifecycle::Attached => "attached".into(),
        Lifecycle::Exited => "exited".into(),
        Lifecycle::Interrupted { reason } => reason
            .as_deref()
            .and_then(|r| r.lines().next())
            .map_or("interrupted".into(), |r| format!("interrupted: {r}")),
        Lifecycle::Failed { message } => message
            .lines()
            .next()
            .filter(|m| !m.is_empty())
            .map_or("failed".into(), |m| format!("failed: {m}")),
    }
}

fn session_summary(stats: &SessionStats) -> String {
    let messages = stats.total_messages.unwrap_or(0);
    let tokens = stats
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.total)
        .map_or_else(|| "?".into(), compact);
    let cost = stats
        .cost
        .map_or_else(|| "?".into(), |cost| format!("${cost:.4}"));
    let context = stats.context_usage.as_ref().map_or_else(
        || "?".into(),
        |context| {
            context
                .percent
                .map_or_else(|| "?".into(), |percent| format!("{percent:.0}%"))
        },
    );
    format!("{messages} messages · {tokens} tokens · {context} context · {cost}")
}

fn lifecycle_style(lifecycle: &Lifecycle) -> Style {
    match lifecycle {
        Lifecycle::Failed { .. } => Style::default().fg(Color::Red),
        Lifecycle::Interrupted { .. } | Lifecycle::Stopped(_) => Style::default().fg(Color::Yellow),
        Lifecycle::Running => Style::default().fg(Color::Green),
        Lifecycle::Parked { .. } | Lifecycle::Exited => MUTED,
        _ => Style::default().fg(Color::Blue),
    }
}

fn compact(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}m", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

#[cfg(test)]
#[path = "regressions.rs"]
mod regressions;

#[cfg(test)]
mod tests {
    use super::*;

    fn request(body: Value) -> InteractionRequest {
        serde_json::from_value(json!({
            "id":"req-1", "agentId":"agent-1", "createdAt": 1,
            "nativeId":"native-1", "body": body
        }))
        .unwrap()
    }

    fn defer_slash(app: &mut App, id: &AgentId, text: &str, revision: u64) {
        app.selected = Some(id.clone());
        app.sync_editor_agent();
        app.editor.set_text(text);
        app.editor_revision = revision;
        app.submit_input(id.clone(), text.to_owned(), SendMode::Auto, revision);
    }

    #[test]
    fn delayed_slash_catalog_clears_loading_status_after_agent_switch() {
        let mut app = App::default();
        let source = AgentId::from("source");
        let selected = AgentId::from("selected");
        defer_slash(&mut app, &source, "/custom", 1);
        app.selected = Some(selected.clone());

        app.complete(Completion::Commands {
            id: source.clone(),
            result: Ok(Vec::new()),
        });

        assert_eq!(app.selected.as_ref(), Some(&selected));
        assert_eq!(app.editor_agent.as_ref(), Some(&selected));
        assert_eq!(app.editor.text(), "");
        assert_eq!(
            app.drafts.get(&source).map(|draft| draft.text.as_str()),
            Some("/custom")
        );
        assert!(app.deferred_slash.is_none());
        assert!(app.status.is_empty());
    }

    #[test]
    fn delayed_slash_catalog_keeps_edited_draft_and_loaded_status() {
        let mut app = App::default();
        let id = AgentId::from("agent");
        defer_slash(&mut app, &id, "/custom", 1);
        app.editor.set_text("/custom edited");
        app.editor_revision = 2;

        app.complete(Completion::Commands {
            id,
            result: Ok(Vec::new()),
        });

        assert_eq!(app.editor.text(), "/custom edited");
        assert_eq!(app.status, "Slash commands loaded; press Enter to run");
        assert!(app.deferred_slash.is_none());
    }

    #[test]
    fn delayed_slash_catalog_does_not_replace_a_later_status() {
        let mut app = App::default();
        let id = AgentId::from("agent");
        defer_slash(&mut app, &id, "/custom", 1);
        app.editor.set_text("edited");
        app.editor_revision = 2;
        app.status = "Parked worker".into();

        app.complete(Completion::Commands {
            id,
            result: Ok(Vec::new()),
        });

        assert_eq!(app.editor.text(), "edited");
        assert_eq!(app.status, "Parked worker");
    }

    #[test]
    fn external_edit_drops_only_the_newline_the_editor_added() {
        assert_eq!(drop_added_newline("", "one\ntwo\n".into()), "one\ntwo");
        assert_eq!(drop_added_newline("x", "x\r\n".into()), "x");
        assert_eq!(drop_added_newline("x", "x\n\n".into()), "x\n");
        assert_eq!(drop_added_newline("x\n", "x\n".into()), "x\n");
        assert_eq!(drop_added_newline("x", "x".into()), "x");
    }

    #[test]
    fn inbox_forms_render_select_confirm_input_and_editor_shapes() {
        let select = request(json!({"kind":"elicitation","request":{
            "mode":"form", "sessionId":"s", "message":"Pick", "requestedSchema":{
                "type":"object", "properties":{"answer":{"type":"string","enum":["red","blue"]}}
            }
        }}));
        let form = RequestForm::from_request(&select);
        assert_eq!(form.message, "Pick");
        assert_eq!(
            form.choices
                .iter()
                .map(|c| c.label.as_str())
                .collect::<Vec<_>>(),
            ["red", "blue"]
        );
        assert_eq!(
            serde_json::to_value(response_for(&select, json!("red"), false).unwrap()).unwrap(),
            json!({"kind":"elicitation","response":{"action":"accept","content":{"answer":"red"}}})
        );
        assert_eq!(
            serde_json::to_value(response_for(&select, Value::Null, true).unwrap()).unwrap(),
            json!({"kind":"elicitation","response":{"action":"cancel"}})
        );

        let confirm = request(json!({"kind":"elicitation","request":{
            "mode":"form", "sessionId":"s", "message":"Continue?", "requestedSchema":{
                "type":"object", "properties":{"answer":{"type":"boolean"}}
            }
        }}));
        let form = RequestForm::from_request(&confirm);
        assert!(form.boolean);
        assert_eq!(form.choices[0].value, json!(true));
        assert_eq!(form.choices[1].value, json!(false));
        assert_eq!(
            serde_json::to_value(response_for(&confirm, json!(false), false).unwrap()).unwrap(),
            json!({"kind":"elicitation","response":{"action":"accept","content":{"answer":false}}})
        );

        let input = request(json!({"kind":"elicitation","request":{
            "mode":"form", "sessionId":"s", "message":"Name", "requestedSchema":{
                "type":"object", "properties":{"answer":{"type":"string","description":"Your name"}}
            }
        }}));
        assert!(RequestForm::from_request(&input).is_text);
        assert_eq!(
            serde_json::to_value(response_for(&input, json!("__cancel__"), false).unwrap())
                .unwrap(),
            json!({"kind":"elicitation","response":{"action":"accept","content":{"answer":"__cancel__"}}})
        );

        let editor = request(json!({"kind":"elicitation","request":{
            "mode":"form", "sessionId":"s", "message":"Compose", "_meta":{"demi":{"multiline":true}}, "requestedSchema":{
                "type":"object", "properties":{"answer":{"type":"string","default":"draft"}}
            }
        }}));
        assert_eq!(
            RequestForm::from_request(&editor).initial_text.as_deref(),
            Some("draft")
        );
    }

    #[test]
    fn tree_orders_children_and_keeps_orphans_visible() {
        let mut app = App::default();
        let root: AgentRow = serde_json::from_value(json!({
            "id":"root", "name":"director", "role":"director", "depth":0,
            "harness":"pi", "cwd":"/tmp", "lifecycle":{"state":"running"}, "status":"idle",
            "openRequests":0,"subagentsRunning":1
        }))
        .unwrap();
        let child: AgentRow = serde_json::from_value(json!({
            "id":"child", "name":"worker", "role":"worker", "parentId":"root", "depth":1,
            "harness":"pi", "cwd":"/tmp", "lifecycle":{"state":"running"}, "status":"idle",
            "openRequests":0,"subagentsRunning":0
        }))
        .unwrap();
        let orphan: AgentRow = serde_json::from_value(json!({
            "id":"orphan", "name":"orphan", "role":"worker", "parentId":"missing", "depth":1,
            "harness":"pi", "cwd":"/tmp", "lifecycle":{"state":"running"}, "status":"idle",
            "openRequests":0,"subagentsRunning":0
        }))
        .unwrap();
        app.agents = vec![child, root, orphan];
        let names: Vec<_> = app
            .visible_agents()
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(names, ["director", "worker", "orphan"]);
        app.collapsed.insert(AgentId::from("root"));
        assert_eq!(app.visible_agents().len(), 2);
    }

    #[test]
    fn permission_responses_use_option_ids_and_cancellation_shape() {
        let req = request(json!({"kind":"permission","request":{
            "sessionId":"s", "toolCall":{"toolCallId":"t","title":"bash"},
            "options":[{"optionId":"allow-once","name":"Allow","kind":"allow_once"}]
        }}));
        let form = RequestForm::from_request(&req);
        assert_eq!(form.choices[0].value, json!("allow-once"));
        assert_eq!(form.message, "Allow bash?");
        assert_eq!(
            serde_json::to_value(response_for(&req, json!("allow-once"), false).unwrap()).unwrap(),
            json!({"kind":"permission","response":{"outcome":{"outcome":"selected","optionId":"allow-once"}}})
        );
        assert_eq!(
            serde_json::to_value(response_for(&req, Value::Null, true).unwrap()).unwrap(),
            json!({"kind":"permission","response":{"outcome":{"outcome":"cancelled"}}})
        );
    }
}
