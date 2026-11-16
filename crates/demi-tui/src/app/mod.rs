mod help;
mod host;
mod inbox;
mod keys;
mod mouse;
mod sync;
mod text;
mod tree;

pub use host::{ActionJob, ForegroundAction, Host, HostAction, Snapshot, Subscription};
pub use tree::resume_all_order;

use help::{HelpSection, LEADER, LeaderAction, draw_help, draw_leader};
use inbox::SelectedFormCache;
#[cfg(test)]
use inbox::{RequestForm, request_message, response_for};
use keys::editor_key;
use text::{compact, dollars, plain_text, session_summary, slash_parts, unquote_path};
use tree::{lifecycle_name, status_label, working};
#[cfg(test)]
use tree::{natural_cmp, status_glyph};

#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, TrySendError};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use crossterm::event::{
    self, Event, KeyCode as CrosstermKeyCode, KeyEvent, KeyModifiers, MouseEventKind,
};
use demi_editor::widget::EditorView;
use demi_editor::{Editor, EditorStyles, Key, KeyCode, Outcome, SubmitKind};
use demi_protocol::agent::{AgentRow, HarnessId, Lifecycle, Role, RunStatus, StopReason};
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
use demi_render::theme;
use demi_render::{Kitty, TranscriptView};
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, CrosstermBackend};
use ratatui::layout::{Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use serde_json::{Value, json};

use crate::clipboard::{SystemClipboard, TextClipboard};
use crate::files::{self, AtToken, Entry, Query, Source};
use crate::graphics::{self, Images};
use crate::terminal::{TerminalGuard, input_key, set_title, with_terminal_suspended};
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
/// Submitted messages remembered per agent for Up/Down recall.
const HISTORY: usize = 100;
/// Rows either completion popup shows at once.
const POPUP_ROWS: usize = 8;
const NARROW_LAYOUT_BREAKPOINT: u16 = 92;
const TREE_MIN_WIDTH: u16 = 25;
const TREE_MAX_WIDTH: u16 = 42;
const AGENT_HEADER_HEIGHT: u16 = 2;
const AGENT_LAYOUT_BASE_HEIGHT: u16 = 4;
const EDITOR_MAX_CONTENT_ROWS: u16 = 5;
const EDITOR_MIN_HEIGHT: u16 = 3;
const PICKER_WIDTH_PERCENT: u16 = 76;
const PICKER_HEIGHT_PERCENT: u16 = 70;
const INBOX_LIST_WIDTH_PERCENT: u16 = 35;
const INBOX_DETAIL_WIDTH_PERCENT: u16 = 65;
const INBOX_PROMPT_HEIGHT_PERCENT: u16 = 40;
const LEADER_POPUP_WIDTH: u16 = 62;
const LEADER_POPUP_HEIGHT: u16 = 7;
const TRANSCRIPT_FOCUS_STEP_RESERVED_ROWS: u16 = 2;
const PAGE_ROWS: usize = 10;
const WHEEL_ROWS: usize = 3;
const SLASH_LOADING: &str = "Loading slash commands…";
/// Shown while a slash input waits for the agent's command catalog.
const SLASH_WAITING: &str = "Loading slash commands…; the command runs once they arrive";
const UNKNOWN_LEADER_KEY: &str = "Unknown leader key";
const NO_FOCUSED_AGENT: &str = "No focused agent";
const NO_AGENT_SELECTED: &str = "No agent selected";
const NO_THINKING_LEVELS: &str = "No thinking levels are available";
/// `@` popup hints; they clear once the popup moves on.
const PATH_CHOICE: &str = "Several paths; type to filter or choose with ↑/↓";
const PATH_WAITING: &str = "No path to complete yet";

fn is_slash_command_prefix(text: &str) -> bool {
    text.starts_with('/') && !text.contains(char::is_whitespace)
}

fn disconnected_status(error: impl std::fmt::Display) -> String {
    format!("Disconnected: {error}; reconnecting…")
}

fn yank_status<E: std::fmt::Display>(result: Result<(), E>) -> String {
    match result {
        Ok(()) => "Copied to clipboard".into(),
        Err(error) => format!("Clipboard unavailable: {error}"),
    }
}

/// Reveal a selected row without imposing the caller's clamp or scroll policy.
fn scroll_into_view(scroll: &mut usize, selected_row: usize, height: usize) {
    if selected_row < *scroll {
        *scroll = selected_row;
    } else if selected_row >= scroll.saturating_add(height) {
        *scroll = selected_row.saturating_add(1).saturating_sub(height);
    }
}

/// Step within a nonempty popup, preserving the behavior for stale indices.
fn step_popup(index: usize, count: usize, up: bool) -> usize {
    if up {
        index.min(count - 1).saturating_sub(1)
    } else {
        (index + 1).min(count - 1)
    }
}

/// Window a nonempty popup's matches, preserving their order and span styles.
fn popup_rows<T>(
    matches: &[T],
    selected: usize,
    mut row: impl FnMut(&T) -> Line<'static>,
) -> (usize, Vec<Line<'static>>) {
    let index = selected.min(matches.len() - 1);
    let first = index.saturating_sub(POPUP_ROWS - 1);
    let lines = matches
        .iter()
        .enumerate()
        .skip(first)
        .take(POPUP_ROWS)
        .map(|(i, entry)| {
            let line = row(entry);
            if i == index {
                line.style(theme::HIGHLIGHT)
            } else {
                line
            }
        })
        .collect();
    (first, lines)
}

/// Draw either completion popup and return the unchanged click-coordinate map.
fn draw_popup(
    frame: &mut ratatui::Frame<'_>,
    input: Rect,
    transcript_top: u16,
    title: &str,
    (first, lines): (usize, Vec<Line<'static>>),
) -> Option<(Rect, usize)> {
    // Cover only the transcript, never the agent header above it. A short
    // transcript clips the rows; it does not change the match window's start.
    let room = input.y.saturating_sub(transcript_top);
    let height = (lines.len() as u16 + 2).min(room);
    if height < 3 {
        return None;
    }
    let area = Rect::new(input.x, input.y - height, input.width, height);
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(theme::ACCENT);
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(Text::from(lines)).block(block), area);
    Some((area, first))
}

/// Schedule an active periodic tick. Returns true only when the deadline is due.
fn periodic_tick_due(next_tick: &mut Option<Instant>, now: Instant, interval: Duration) -> bool {
    let Some(next) = next_tick else {
        *next_tick = Some(now + interval);
        return false;
    };
    if now < *next {
        return false;
    }
    *next_tick = Some(now + interval);
    true
}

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

impl Default for Hydration {
    fn default() -> Self {
        Self::Loading(Vec::new())
    }
}

/// The push connection.
#[derive(Debug, PartialEq)]
enum Link {
    /// Subscribe at this instant.
    Down(Instant),
    Subscribing,
    Up,
}

impl Default for Link {
    fn default() -> Self {
        Self::Down(Instant::now())
    }
}

#[derive(Default)]
struct AgentDraft {
    text: String,
    revision: u64,
}

/// A submitted command waiting for an asynchronous command or picker result.
struct PendingSubmit {
    agent: AgentId,
    text: String,
    mode: SendMode,
    revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Tree,
    Transcript,
    Input,
    Inbox,
}

#[derive(Clone, Copy)]
enum ExternalEditorTarget {
    Input,
    Inbox,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickerKind {
    Model,
    Thinking,
}

struct PickerOption {
    value: String,
    label: String,
    detail: Option<String>,
}

struct Picker {
    agent: AgentId,
    kind: PickerKind,
    options: Vec<PickerOption>,
    index: usize,
    revision: u64,
}

impl Picker {
    fn new(agent: AgentId, kind: PickerKind, models: ModelsResult, revision: u64) -> Self {
        let (options, current): (Vec<PickerOption>, _) = match kind {
            PickerKind::Model => (
                models
                    .models
                    .into_iter()
                    .map(|model| {
                        let value = format!("{}/{}", model.provider, model.id);
                        PickerOption {
                            label: value.clone(),
                            value,
                            detail: model.name,
                        }
                    })
                    .collect(),
                models.current_model,
            ),
            PickerKind::Thinking => (
                models
                    .thinking_levels
                    .into_iter()
                    .map(|level| PickerOption {
                        value: level.clone(),
                        label: level,
                        detail: None,
                    })
                    .collect(),
                models.thinking,
            ),
        };
        let index = current
            .as_deref()
            .and_then(|current| options.iter().position(|option| option.value == current))
            .unwrap_or(0);
        Self {
            agent,
            kind,
            options,
            index,
            revision,
        }
    }
}

/// Behavior attached to the footer, independent of its displayed wording.
#[derive(Clone, Debug, PartialEq, Eq)]
enum StatusKind {
    Message,
    Connecting,
    Disconnected,
    /// Any replacement status, key other than `y`, click or paste disarms it.
    ConfirmKill(AgentId),
    SlashWaiting,
    PathChoice,
    PathWaiting,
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

#[derive(Default)]
struct InboxState {
    requests: Vec<InteractionRequest>,
    selected_form_cache: SelectedFormCache,
    inbox_editor: Editor,
    inbox_index: usize,
    inbox_request: Option<RequestId>,
    inbox_scroll: usize,
    /// The wheel moved the inbox list without changing its selection.
    inbox_free_scroll: bool,
    inbox_detail_open: bool,
    prompt_scroll: u16,
    choice_index: usize,
    choice_scroll: usize,
    inbox_revision: u64,
    /// Open requests already seen; `None` until the first snapshot, so
    /// questions that were open at startup do not ring.
    known_requests: Option<HashSet<RequestId>>,
    bell: bool,
    bell_enabled: bool,
}

#[derive(Default)]
struct TranscriptState {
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
    previous_transcript_max: usize,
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

#[derive(Default)]
struct PopupState {
    commands: HashMap<AgentId, Vec<AgentCommand>>,
    commands_due: bool,
    /// A slash input submitted before its agent's catalog arrived. It runs
    /// against the catalog once loaded if the draft is still unchanged, so a
    /// built-in never reaches the model as prompt text.
    deferred_slash: Option<PendingSubmit>,
    picker: Option<Picker>,
    help: bool,
    /// First row of the single-column help overlay on narrow terminals.
    help_scroll: u16,
    /// The highlighted row of the slash-command popup, and whether the
    /// owner chose it (↑/↓ or a click) rather than it being the default.
    slash_index: usize,
    slash_chosen: bool,
    /// The draft revision of a picker load started by typing a space.
    picker_load: Option<u64>,
    /// A command submitted while that load was in flight; it runs instead.
    submit_after_picker: Option<PendingSubmit>,
    /// `@` completion: the home `~/` means, the directory the TUI started in
    /// (the director's own cwd is empty, so it completes from here), listings
    /// by source (kept only while the popup is open), the last ranking, and
    /// the agent and draft revision Esc closed the popup at.
    home: Option<PathBuf>,
    launch_dir: Option<PathBuf>,
    listings: HashMap<Source, Listing>,
    at_ranked: Option<(Query, Vec<Entry>)>,
    at_dismissed: Option<(Option<AgentId>, u64)>,
}

#[derive(Default)]
struct HitRects {
    tree_rect: Rect,
    inbox_list_rect: Rect,
    /// The last draw used the narrow layout, where one main pane shows at a
    /// time: the agent tree or inbox when focused, otherwise the transcript.
    narrow: bool,
    /// The last draw hid the transcript behind another narrow pane, so
    /// `transcript_inner` is stale and must not take clicks.
    transcript_hidden: bool,
    transcript_inner: Rect,
    input_rect: Rect,
    /// Where the popup was drawn and its first row's match index.
    slash_popup: Option<(Rect, usize)>,
}

#[derive(Default)]
struct LinkState {
    link: Link,
    feed: Option<Receiver<Feed>>,
    lists_due: bool,
    /// The list RPC is in flight; pushes wait until its baseline is installed.
    snapshot_inflight: bool,
    snapshot_notifications: Vec<Notification>,
    reported_presence: Option<TuiPresenceParams>,
    connected: bool,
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
    selected: Option<AgentId>,
    editor_agent: Option<AgentId>,
    drafts: HashMap<AgentId, AgentDraft>,
    focus: Focus,
    prior_focus: Focus,
    editor: Editor,
    inbox: InboxState,
    transcript_state: TranscriptState,
    transcript_drag: Option<TranscriptDrag>,
    copied_until: Option<Instant>,
    clipboard: Box<dyn TextClipboard>,
    popup: PopupState,
    hit_rects: HitRects,
    link_state: LinkState,
    collapsed: HashSet<AgentId>,
    tree_scroll: usize,
    editor_revision: u64,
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
    /// The wheel moved the tree's viewport on its own: drawing leaves it
    /// there instead of snapping back to the selection until the next key
    /// or click.
    tree_free_scroll: bool,
    visible: bool,
    title_request_count: Option<usize>,
    status: String,
    status_kind: StatusKind,
    history: HashMap<AgentId, Vec<String>>,
    history_pos: Option<(AgentId, usize)>,
    quit: bool,
    redraw_after_external: bool,
}

impl Default for App {
    fn default() -> Self {
        let inbox = InboxState {
            bell_enabled: true,
            ..InboxState::default()
        };
        let transcript_state = TranscriptState::default();
        let link_state = LinkState::default();
        let popup = PopupState {
            home: std::env::var_os("HOME").map(PathBuf::from),
            launch_dir: std::env::current_dir().ok(),
            ..PopupState::default()
        };

        Self {
            agents: Vec::new(),
            selected: None,
            editor_agent: None,
            drafts: HashMap::new(),
            focus: Focus::Tree,
            prior_focus: Focus::Tree,
            editor: Editor::default(),
            inbox,
            transcript_state,
            transcript_drag: None,
            copied_until: None,
            clipboard: Box::<SystemClipboard>::default(),
            popup,
            hit_rects: HitRects::default(),
            link_state,
            collapsed: HashSet::new(),
            tree_scroll: 0,
            editor_revision: 0,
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
            tree_free_scroll: false,
            visible: true,
            title_request_count: None,
            status: "Connecting to demid…".into(),
            status_kind: StatusKind::Connecting,
            history: HashMap::new(),
            history_pos: None,
            quit: false,
            redraw_after_external: false,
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
        let mut app = App::default();
        app.transcript_state.kitty = kitty;
        app.event_loop(&mut terminal, &worker, late_reply)?;
        app.exit_notice()
    };
    if let Some(notice) = notice {
        eprintln!("{notice}");
    }
    Ok(())
}

impl App {
    /// All footer replacements go through here, including clearing the text,
    /// so a new message cannot leave an old prompt or hint active.
    fn set_status(&mut self, text: String) {
        self.set_status_kind(StatusKind::Message, text);
    }

    fn yank(&mut self, text: String) {
        let result = self.clipboard.set_text(text);
        self.set_status(yank_status(result));
    }

    fn set_status_kind(&mut self, kind: StatusKind, text: String) {
        self.status_kind = kind;
        self.status = text;
    }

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
            self.link_state.reported_presence = Some(presence);
        }
    }

    /// Caller-specific title invalidation and terminal error handling stay at
    /// the call sites; only visibility/presence and image bookkeeping is shared.
    fn begin_terminal_handoff(&mut self, worker: Option<&Worker>) {
        self.visible = false;
        self.link_state.reported_presence = None;
        if let Some(worker) = worker {
            self.send_presence_now(worker);
        }
    }

    fn finish_terminal_handoff(&mut self) {
        self.transcript_state.images.forget();
        self.visible = true;
        self.link_state.reported_presence = None;
    }

    fn external_editor_target(&mut self, target: ExternalEditorTarget) -> (&mut Editor, &mut u64) {
        match target {
            ExternalEditorTarget::Input => (&mut self.editor, &mut self.editor_revision),
            ExternalEditorTarget::Inbox => {
                (&mut self.inbox.inbox_editor, &mut self.inbox.inbox_revision)
            }
        }
    }

    fn edit_externally(&mut self, target: ExternalEditorTarget, worker: Option<&Worker>) {
        self.redraw_after_external = true;
        let original = self.external_editor_target(target).0.text();
        match self.run_external_editor(&original, worker) {
            Ok(text) => {
                let (editor, revision) = self.external_editor_target(target);
                editor.set_text(&text);
                // A successful editor invocation invalidates pending work even
                // when the editor returns the same text.
                *revision += 1;
            }
            Err(error) => self.set_status(error),
        }
    }

    fn run_external_editor(
        &mut self,
        text: &str,
        worker: Option<&Worker>,
    ) -> Result<String, String> {
        self.title_request_count = None;
        self.begin_terminal_handoff(worker);
        #[cfg(test)]
        let result =
            regressions::external_editor_result(self, text).unwrap_or_else(|| external_edit(text));
        #[cfg(not(test))]
        let result = external_edit(text);
        self.finish_terminal_handoff();
        result
    }

    /// Writes the image transmissions and deletions the last drawn frame
    /// needs; a no-op unless the terminal confirmed kitty graphics.
    fn flush_images(&mut self, out: &mut impl Write) -> io::Result<()> {
        let visible = std::mem::take(&mut self.transcript_state.frame_images);
        let live = self.transcript_state.frame_live.take();
        if self.transcript_state.kitty.is_none() {
            return Ok(());
        }
        self.transcript_state
            .images
            .sync(&visible, live.as_ref(), out)
    }

    fn update_title(&mut self, backend: &mut CrosstermBackend<io::Stdout>) -> Result<(), String> {
        let count = self.inbox.requests.len();
        if self.title_request_count == Some(count) {
            return Ok(());
        }
        set_title(backend, &format!("demi ({count})"))
            .and_then(|()| Write::flush(backend))
            .map_err(|e| format!("set terminal title: {e}"))?;
        self.title_request_count = Some(count);
        Ok(())
    }

    fn should_ring_for(&self, agent: &AgentId) -> bool {
        self.inbox.bell_enabled && self.visible && self.selected.as_ref() != Some(agent)
    }

    /// The footer spinner runs while a TUI request is pending, or while the
    /// focused agent or a director is working. Rows count only while
    /// connected and after the reconnect snapshot, so stale rows never spin.
    fn spinner_active(&self) -> bool {
        let pending = self.mutation_pending || self.action.as_ref().is_some_and(|a| !a.ready);
        let fresh = self.link_state.connected
            && !self.link_state.lists_due
            && !self.link_state.snapshot_inflight;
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
        if !periodic_tick_due(&mut self.spinner_next_tick, now, SPINNER_INTERVAL) {
            return false;
        }
        self.spinner_frame = (self.spinner_frame + 1) % SPINNER_FRAMES.len();
        true
    }

    fn spinner_glyph(&self) -> Option<&'static str> {
        self.spinner_active()
            .then(|| SPINNER_FRAMES[self.spinner_frame])
    }

    fn mail_pulse_active(&self) -> bool {
        !self.inbox.requests.is_empty()
            && self.link_state.link == Link::Up
            && self.link_state.connected
            && !self.link_state.lists_due
            && !self.link_state.snapshot_inflight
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
        if !periodic_tick_due(&mut self.mail_pulse_next_tick, now, MAIL_PULSE_INTERVAL) {
            return false;
        }
        self.mail_pulse_frame = !self.mail_pulse_frame;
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
        if self.inbox.requests.is_empty() {
            theme::MUTED
        } else if self.mail_pulse_frame {
            theme::MAIL_PULSE
        } else {
            theme::ATTENTION_BOLD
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
                self.begin_terminal_handoff(Some(worker));
                let result = with_terminal_suspended(foreground.action)
                    .map_err(|e| format!("suspend terminal: {e}"))?;
                let _ = foreground.done.send(result);
                self.finish_terminal_handoff();
                self.title_request_count = None;
                self.set_status("Foreground command returned; confirming with demid…".into());
                self.dirty = true;
                repaint_all(terminal).map_err(|e| format!("redraw after host action: {e}"))?;
            }
            self.drain_feed();
            self.update_title(terminal.backend_mut())?;
            if std::mem::take(&mut self.inbox.bell) {
                let backend = terminal.backend_mut();
                backend
                    .write_all(b"\x07")
                    .and_then(|()| Write::flush(backend))
                    .map_err(|e| format!("ring bell: {e}"))?;
            }
            if std::mem::take(&mut self.transcript_state.model_changed) {
                self.transcript_state
                    .transcript
                    .sync(self.transcript_state.model.entries());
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
                    Event::Resize(_, _) if self.transcript_state.kitty.is_some() => {
                        self.transcript_drag = None;
                        self.transcript_state.kitty = Some(graphics::kitty_cells());
                        self.transcript_state.images.forget();
                    }
                    Event::Resize(_, _) => self.transcript_drag = None,
                    _ => {}
                }
            }
        }
    }

    fn start_action(&mut self, action: HostAction) {
        self.transcript_drag = None;
        let HostAction::Attach(agent) = &action;
        if let Some(pending) = &self.action {
            self.set_status(format!(
                "attach: {} is already pending; not started again",
                self.agent_name(&pending.agent)
            ));
            return;
        }
        self.set_status(format!(
            "attach: waiting for {}'s turn to settle — ctrl+c interrupts it",
            self.agent_name(agent)
        ));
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
    fn report(&mut self, result: Result<String, String>) {
        self.set_status(match result {
            Ok(message) => message,
            Err(error) => {
                format!("Error: {error}. Not retried; draft retained; verify before resending.")
            }
        });
        self.dirty = true;
    }

    fn draw(&mut self, frame: &mut ratatui::Frame<'_>) {
        let area = frame.area();
        let body = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
        let footer = Rect::new(area.x, area.y.saturating_add(body.height), area.width, 1);
        let narrow = area.width < NARROW_LAYOUT_BREAKPOINT;
        self.hit_rects.narrow = narrow;
        self.hit_rects.transcript_hidden = false;
        self.transcript_state.frame_images.clear();
        self.transcript_state.frame_live = None;
        self.hit_rects.tree_rect = Rect::default();
        self.hit_rects.inbox_list_rect = Rect::default();
        let (tree_area, right_area) = if narrow {
            (Rect::default(), body)
        } else {
            let split = (area.width / 3).clamp(TREE_MIN_WIDTH, TREE_MAX_WIDTH);
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(split), Constraint::Min(1)])
                .split(body);
            (cols[0], cols[1])
        };
        if !narrow {
            self.hit_rects.tree_rect = tree_area;
            self.draw_tree(frame, tree_area);
        }
        self.draw_agent(frame, right_area);
        // The throbber and the inbox glyph lead the footer at every width.
        let mut lead = Vec::new();
        if let Some(glyph) = self.spinner_glyph() {
            lead.push(Span::styled(format!("{glyph} "), theme::ACCENT));
        }
        lead.push(Span::styled("✉", self.mail_style()));
        let mut footer_line = self.status.clone();
        let typing = match self.focus {
            Focus::Input => self.editor.is_inserting(),
            Focus::Inbox => self.inbox_editor_active() && self.inbox.inbox_editor.is_inserting(),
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
        lead.push(Span::styled(footer_line, theme::MUTED));
        frame.render_widget(Paragraph::new(Line::from(lead)), footer);
        if self.popup.help {
            self.popup.help_scroll = draw_help(frame, area, self.popup.help_scroll);
        }
        if self.popup.picker.is_some() {
            self.draw_picker(frame, area);
        } else if self.leader_deadline.is_some() && !self.popup.help {
            draw_leader(frame, area);
        }
    }

    fn draw_agent(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(agent) = self
            .selected
            .as_ref()
            .and_then(|id| self.agents.iter().find(|a| &a.id == id))
            .cloned()
        else {
            if self.focus == Focus::Inbox {
                self.hit_rects.transcript_hidden = true;
                self.hit_rects.transcript_inner = Rect::default();
                self.hit_rects.input_rect = Rect::default();
                self.hit_rects.slash_popup = None;
                self.draw_inbox(frame, area);
                return;
            }
            if self.hit_rects.narrow && self.focus == Focus::Tree && !self.agents.is_empty() {
                self.hit_rects.tree_rect = area;
                self.hit_rects.transcript_hidden = true;
                self.hit_rects.input_rect = Rect::default();
                self.hit_rects.slash_popup = None;
                self.draw_tree(frame, area);
                return;
            }
            frame.render_widget(
                Paragraph::new("No agents yet. Dispatch one with `demi dispatch`.")
                    .block(Block::bordered().title(" Demi ")),
                area,
            );
            self.hit_rects.transcript_inner = Rect::default();
            self.hit_rects.input_rect = Rect::default();
            self.hit_rects.slash_popup = None;
            return;
        };
        let input_styles = editor_styles(input_border(self.focus, &self.editor));
        // All vertical slices share the pane width, so set the viewport before
        // constructing the one view used for both sizing and rendering.
        self.editor
            .set_viewport_width(EditorView::content_width(area.width));
        let editor_view = EditorView {
            editor: &self.editor,
            styles: input_styles,
        };
        let editor_height = editor_view
            .desired_height(area.width, EDITOR_MAX_CONTENT_ROWS)
            .min(
                area.height
                    .saturating_sub(AGENT_LAYOUT_BASE_HEIGHT)
                    .max(EDITOR_MIN_HEIGHT),
            );
        let (above, below) = around_input(&agent);
        // Header, a minimal transcript and the input come first; the extras
        // share what is left, so a short pane never squeezes the input.
        let budget = area
            .height
            .saturating_sub(AGENT_LAYOUT_BASE_HEIGHT + editor_height);
        let below_height = (below.len() as u16).min((budget / 3).max(budget.min(1)));
        let above_height = (above.len() as u16).min(budget - below_height);
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(AGENT_HEADER_HEIGHT),
                Constraint::Min(2),
                Constraint::Length(above_height),
                Constraint::Length(editor_height),
                Constraint::Length(below_height),
            ])
            .split(area);
        let &[
            header_area,
            transcript_area,
            above_area,
            input_area,
            below_area,
        ] = parts.as_ref()
        else {
            unreachable!("agent layout has five vertical areas");
        };

        // Draw the editor before mutably borrowing App for its other panes;
        // the split areas do not overlap, and overlays are still drawn after it.
        self.hit_rects.input_rect = input_area;
        let cursor = editor_view.render_with_cursor(input_area, frame.buffer_mut());
        if self.focus == Focus::Inbox {
            // The inbox takes the main panel; the agent input remains visible
            // below it as another independently focusable pane.
            self.hit_rects.transcript_hidden = true;
            self.hit_rects.transcript_inner = Rect::default();
            self.hit_rects.slash_popup = None;
            self.draw_inbox(frame, header_area.union(transcript_area).union(above_area));
        } else if self.hit_rects.narrow && self.focus == Focus::Tree {
            // The tree takes the header's and the transcript's rows; the
            // input stays below it.
            let main = header_area.union(transcript_area);
            self.hit_rects.tree_rect = main;
            self.hit_rects.transcript_hidden = true;
            self.draw_tree(frame, main);
        } else {
            self.draw_agent_header(frame, header_area, &agent);
            self.draw_transcript(frame, transcript_area);
        }
        if self.focus != Focus::Inbox {
            // Like Pi: widgets and the queue sit above the input, the newest
            // queued message nearest it; status entries and lower widgets below.
            let skip = above.len().saturating_sub(above_height as usize);
            frame.render_widget(Paragraph::new(above[skip..].to_vec()), above_area);
            frame.render_widget(Paragraph::new(below), below_area);
        }
        if let Some(cursor) = cursor
            && self.focus == Focus::Input
        {
            frame.set_cursor_position(cursor);
        }
        if self.focus == Focus::Input {
            self.draw_slash_popup(frame, input_area);
        } else {
            self.hit_rects.slash_popup = None;
        }
    }

    /// Commands matching a `/prefix` draft, or paths matching an `@` query,
    /// just above the input.
    fn draw_slash_popup(&mut self, frame: &mut ratatui::Frame<'_>, input: Rect) {
        self.hit_rects.slash_popup = None;
        let mut title = " Commands · ↑/↓ choose · tab complete · enter run ";
        let rows = if let Some((_, query, state)) = self.at_matches() {
            title = " Files · ↑/↓ choose · tab/enter insert · esc close ";
            match state {
                AtState::Loading => (0, vec![Line::from("  Listing files…")]),
                AtState::Failed(error) => (0, vec![Line::from(format!("  {error}"))]),
                AtState::Ready(matches) if matches.is_empty() => {
                    (0, vec![Line::from("  no matching path")])
                }
                AtState::Ready(matches) => popup_rows(&matches, self.popup.slash_index, |entry| {
                    let style = if entry.is_dir() {
                        theme::ACCENT
                    } else {
                        Style::default()
                    };
                    Line::from(Span::styled(
                        format!(" {}{} ", query.prefix, entry.path),
                        style,
                    ))
                }),
            }
        } else {
            match self.slash_matches() {
                Some(matches) if matches.is_empty() => {
                    (0, vec![Line::from("  no matching command")])
                }
                Some(matches) => popup_rows(&matches, self.popup.slash_index, |command| {
                    let description = command.description.as_deref().unwrap_or("");
                    Line::from(vec![
                        Span::styled(format!(" /{} ", command.name), theme::ACCENT),
                        Span::styled(format!(" {description}"), theme::MUTED),
                    ])
                }),
                None if self.focus == Focus::Input
                    && self.editor.is_inserting()
                    && is_slash_command_prefix(&self.editor.text()) =>
                {
                    (0, vec![Line::from(format!("  {SLASH_LOADING}"))])
                }
                None => return,
            }
        };
        self.hit_rects.slash_popup =
            draw_popup(frame, input, self.hit_rects.transcript_inner.y, title, rows);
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
            Span::styled(agent.name.clone(), theme::SELECTED),
            Span::raw(format!(" {harness} · {model}{place}")),
        ]);
        // Cache counters remain in usage telemetry; omit them here so the
        // worker's diff and workspace warnings are not crowded off this row.
        let mut second = vec![Span::styled(
            format!("{} · {percent} · {cost} · {tokens}", status_label(agent)),
            theme::MUTED,
        )];
        if !director {
            second.push(Span::raw(format!(" · {diff}")));
        }
        if agent.workspace_stale {
            second.push(Span::styled(" · stale", theme::ATTENTION));
        }
        if let Some(notice) = &agent.workspace_notice {
            second.push(Span::styled(format!(" · {notice}"), theme::ATTENTION));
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
        self.hit_rects.transcript_inner = inner;
        let height = inner.height as usize;
        self.transcript_state.transcript.graphics = self.transcript_state.kitty;
        let was_at_bottom = self.transcript_state.transcript.scroll
            >= self.transcript_state.previous_transcript_max;
        // Warm the layout cache before reading scroll bounds, visible rows and images.
        self.transcript_state
            .transcript
            .layout(inner.width as usize);
        let max_scroll = self.transcript_state.transcript.max_scroll(height);
        if was_at_bottom {
            self.transcript_state.transcript.scroll = max_scroll;
        } else {
            self.transcript_state.transcript.scroll =
                self.transcript_state.transcript.scroll.min(max_scroll);
        }
        self.transcript_state.previous_transcript_max = max_scroll;
        if self.transcript_state.kitty.is_some() {
            self.transcript_state.frame_images =
                self.transcript_state.transcript.visible_images(height);
            self.transcript_state.frame_live = Some(self.transcript_state.transcript.image_ids());
        }
        let visible = self.transcript_state.transcript.visible(height).to_vec();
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
        let Some(picker) = &self.popup.picker else {
            return;
        };
        let modal = centered_rect(PICKER_WIDTH_PERCENT, PICKER_HEIGHT_PERCENT, area);
        frame.render_widget(Clear, modal);
        let title = match picker.kind {
            PickerKind::Model => " Choose model · ↑/↓ move · enter select · esc cancel ",
            PickerKind::Thinking => {
                " Choose thinking level · ↑/↓ move · enter select · esc cancel "
            }
        };
        let count = picker.options.len();
        let block = Block::default()
            .title(title)
            .borders(Borders::ALL)
            .border_style(theme::ACCENT);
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
                let option = &picker.options[index];
                let label = &option.label;
                let detail = option.detail.as_deref().unwrap_or_default();
                let marker = if index == picker.index {
                    theme::SELECTED_GLYPH
                } else {
                    " "
                };
                let style = if index == picker.index {
                    theme::HIGHLIGHT_BOLD
                } else {
                    Style::default()
                };
                Line::from(format!("{marker} {label}  {detail}")).style(style)
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(Text::from(lines)), inner);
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

fn input_border(focus: Focus, editor: &Editor) -> Style {
    if focus == Focus::Input {
        if editor.is_inserting() {
            theme::OK
        } else {
            theme::ACCENT
        }
    } else {
        theme::INPUT_INACTIVE_BORDER
    }
}

fn editor_styles(border: Style) -> EditorStyles {
    EditorStyles {
        border,
        insert_mode: theme::MUTED,
        normal_mode: theme::EDITOR_NORMAL_MODE,
        select_mode: theme::EDITOR_SELECT_MODE,
        selection: theme::HIGHLIGHT,
        jump_label: theme::EDITOR_JUMP_LABEL,
        cursor: theme::EDITOR_CURSOR,
    }
}

static HELP: LazyLock<[HelpSection; 6]> = LazyLock::new(|| {
    let entries = |keys: &[(&'static str, &str)]| {
        keys.iter()
            .map(|(key, what)| (*key, (*what).to_owned()))
            .collect()
    };
    [
        (
            "Anywhere (outside typing)",
            entries(&[
                ("tab, click", "next pane / focus pane"),
                ("shift+tab", "cycle thinking level"),
                ("i", "type a message"),
                ("r", "focus inbox pane"),
                ("?", "this help"),
                ("ctrl+c", "interrupt agent"),
                ("q", "quit (agents pane)"),
            ]),
        ),
        (
            "Agents",
            entries(&[
                ("j/k", "next/prev agent"),
                ("J/K", "next/prev needing input"),
                ("pgup/pgdn", &format!("move {PAGE_ROWS} agents")),
                ("enter", "fold (narrow: open transcript)"),
                ("h/l, ←/→", "fold/unfold subagents"),
                ("g", "the director"),
            ]),
        ),
        (
            "Transcript",
            entries(&[
                ("j/k, pgup/pgdn", "scroll"),
                (",/.", "prev/next expandable row"),
                ("enter/click", "expand/collapse"),
                ("esc", "back to agents (narrow)"),
            ]),
        ),
        (
            "Message",
            entries(&[
                ("enter", "send"),
                ("alt+enter", "send follow-up"),
                ("shift+enter, ctrl+j", "new line"),
                ("esc", "normal mode / leave input"),
                ("ctrl+g", "edit in $EDITOR"),
                ("/", "slash commands: ↑/↓ choose, tab complete"),
                ("@", "paths: ↑/↓ choose, tab/enter insert, esc close"),
                ("/model, /thinking + space", "open the picker"),
            ]),
        ),
        (
            "Inbox",
            entries(&[
                ("j/k, enter", "choose/answer"),
                ("y/n", "yes/no"),
                ("x, ctrl+x", "decline"),
                ("alt+←/→", "prev/next request"),
                ("wheel/click", "scroll/select request"),
                ("esc", "return to previous pane"),
            ]),
        ),
        (
            "Leader (space + key)",
            LEADER
                .iter()
                .map(|binding| (binding.help_key, binding.help_label.to_owned()))
                .collect(),
        ),
    ]
});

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
        above.push(Line::styled(format!("{kind}: {text}"), theme::MUTED));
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
            theme::MUTED,
        ));
    }
    if agent.queued.iter().any(owner_queued) {
        above.push(Line::styled(
            "↳ alt+↑ to edit your queued messages",
            theme::MUTED,
        ));
    }
    // Messages a stop took out of the capacity queue: delivered with the
    // next send or resume.
    if agent.held > 0 {
        above.push(Line::styled(
            format!("Held: {} until the next send or resume", agent.held),
            theme::MUTED,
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
        below.push(Line::styled(status, theme::MUTED));
    }
    below.extend(widget_lines(WidgetPlacement::BelowEditor));
    (above, below)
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

    #[test]
    fn app_default_preserves_initial_focus_status_and_connection_state() {
        let before = Instant::now();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let launch_dir = std::env::current_dir().ok();
        let app = App::default();
        let after = Instant::now();

        assert_eq!(app.focus, Focus::Tree);
        assert_eq!(app.prior_focus, Focus::Tree);
        assert_eq!(app.status, "Connecting to demid…");
        assert_eq!(app.status_kind, StatusKind::Connecting);
        assert!(app.dirty && app.visible && app.inbox.bell_enabled);
        assert!(!app.link_state.connected);
        assert_eq!(app.popup.home, home);
        assert_eq!(app.popup.launch_dir, launch_dir);
        assert!(matches!(
            &app.transcript_state.hydration,
            Hydration::Loading(events) if events.is_empty()
        ));
        assert!(matches!(
            &app.link_state.link,
            Link::Down(at) if *at >= before && *at <= after
        ));
    }

    #[test]
    fn disconnected_completions_preserve_exact_error_messages() {
        for (reply, expected) in [
            (
                Completion::Snapshot(Err("snapshot unavailable".into())),
                "Disconnected: snapshot unavailable; reconnecting…",
            ),
            (
                Completion::Subscribed(Err("subscription refused".into())),
                "Disconnected: subscription refused; reconnecting…",
            ),
            (
                Completion::Hydrated {
                    id: "agent".into(),
                    before: None,
                    result: Err("history unavailable".into()),
                },
                "Disconnected: transcript: history unavailable; reconnecting…",
            ),
        ] {
            let mut app = App {
                transcript_state: TranscriptState {
                    transcript_agent: Some("agent".into()),
                    ..TranscriptState::default()
                },
                link_state: LinkState {
                    connected: true,
                    link: Link::Up,
                    ..LinkState::default()
                },
                ..App::default()
            };
            app.complete(reply);
            assert_eq!(app.status, expected);
            assert_eq!(app.status_kind, StatusKind::Disconnected);
            assert!(!app.link_state.connected);
            assert!(matches!(app.link_state.link, Link::Down(_)));
        }
    }

    #[test]
    fn disconnected_feed_preserves_exact_error_and_no_error_messages() {
        for (error, expected) in [
            (
                Some("stream closed"),
                "Disconnected: stream closed; reconnecting…",
            ),
            (None, "Disconnected; reconnecting…"),
        ] {
            let (tx, feed) = std::sync::mpsc::sync_channel(1);
            if let Some(error) = error {
                tx.send(Feed::Closed(error.into())).unwrap();
            } else {
                drop(tx);
            }
            let mut app = App {
                link_state: LinkState {
                    feed: Some(feed),
                    connected: true,
                    link: Link::Up,
                    ..LinkState::default()
                },
                ..App::default()
            };
            app.drain_feed();
            assert_eq!(app.status, expected);
            assert_eq!(app.status_kind, StatusKind::Disconnected);
            assert!(!app.link_state.connected);
            assert!(app.link_state.feed.is_none());
            assert!(matches!(app.link_state.link, Link::Down(_)));
        }
    }

    #[test]
    fn yank_status_preserves_success_and_error_messages() {
        assert_eq!(yank_status::<String>(Ok(())), "Copied to clipboard");
        assert_eq!(
            yank_status(Err("clipboard backend unavailable".to_owned())),
            "Clipboard unavailable: clipboard backend unavailable"
        );
    }

    #[test]
    fn periodic_tick_schedules_first_tick_and_advances_only_when_due() {
        let start = Instant::now();
        let interval = Duration::from_millis(100);
        let mut next = None;

        assert!(!periodic_tick_due(&mut next, start, interval));
        assert_eq!(next, Some(start + interval));
        assert!(!periodic_tick_due(
            &mut next,
            start + interval - Duration::from_nanos(1),
            interval
        ));
        assert_eq!(next, Some(start + interval));
        assert!(periodic_tick_due(&mut next, start + interval, interval));
        assert_eq!(next, Some(start + interval * 2));
    }

    #[test]
    fn spinner_inactive_resets_frame_and_active_transition_starts_schedule() {
        let now = Instant::now();
        let mut app = App {
            spinner_frame: 4,
            spinner_next_tick: Some(now),
            ..App::default()
        };
        assert!(!app.tick_spinner(now));
        assert_eq!(app.spinner_frame, 0);
        assert_eq!(app.spinner_next_tick, None);

        app.mutation_pending = true;
        assert!(!app.tick_spinner(now));
        assert_eq!(app.spinner_frame, 0);
        assert_eq!(app.spinner_next_tick, Some(now + SPINNER_INTERVAL));
        assert!(app.tick_spinner(now + SPINNER_INTERVAL));
        assert_eq!(app.spinner_frame, 1);
    }

    #[test]
    fn mail_pulse_inactive_reset_reports_change_and_active_transition_starts_schedule() {
        let now = Instant::now();
        let mut app = App {
            mail_pulse_frame: true,
            mail_pulse_next_tick: Some(now),
            ..App::default()
        };
        assert!(app.tick_mail_pulse(now));
        assert!(!app.mail_pulse_frame);
        assert_eq!(app.mail_pulse_next_tick, None);
        assert!(!app.tick_mail_pulse(now));

        app.inbox.requests.push(request(json!({"kind":"elicitation","request":{
            "mode":"form", "sessionId":"s", "message":"Question", "requestedSchema":{"type":"object"}
        }})));
        app.link_state.link = Link::Up;
        app.link_state.connected = true;
        assert!(!app.tick_mail_pulse(now));
        assert_eq!(app.mail_pulse_next_tick, Some(now + MAIL_PULSE_INTERVAL));
        assert!(app.tick_mail_pulse(now + MAIL_PULSE_INTERVAL));
        assert!(app.mail_pulse_frame);
    }

    #[test]
    fn unknown_control_leader_and_empty_thinking_cycle_report_status() {
        let mut app = App::default();
        app.leader_key(KeyEvent::new(
            CrosstermKeyCode::Char('z'),
            KeyModifiers::CONTROL,
        ));
        assert_eq!(app.status, "Unknown leader key");
        assert_eq!(app.status_kind, StatusKind::Message);
        assert!(app.pending.is_none());

        let models: ModelsResult = serde_json::from_value(json!({
            "models": [], "thinkingLevels": [], "thinking": null
        }))
        .unwrap();
        app.mutation_pending = true;
        app.complete(Completion::Models {
            id: "agent".into(),
            kind: PickerKind::Thinking,
            revision: None,
            cycle: true,
            result: Ok(models),
        });
        assert!(!app.mutation_pending);
        assert_eq!(app.status, "No thinking levels are available");
        assert_eq!(app.status_kind, StatusKind::Message);
        assert!(app.pending.is_none());
        assert!(app.popup.picker.is_none());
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
        assert_eq!(app.status, SLASH_WAITING);
        assert_eq!(app.status_kind, StatusKind::SlashWaiting);
        app.status = "Reworded catalog wait".into();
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
        assert!(app.popup.deferred_slash.is_none());
        assert!(app.status.is_empty());
        assert_eq!(app.status_kind, StatusKind::Message);
    }

    #[test]
    fn delayed_slash_catalog_keeps_edited_draft_and_loaded_status() {
        let mut app = App::default();
        let id = AgentId::from("agent");
        defer_slash(&mut app, &id, "/custom", 1);
        app.status = "Reworded catalog wait".into();
        app.editor.set_text("/custom edited");
        app.editor_revision = 2;

        app.complete(Completion::Commands {
            id,
            result: Ok(Vec::new()),
        });

        assert_eq!(app.editor.text(), "/custom edited");
        assert_eq!(app.status, "Slash commands loaded; press Enter to run");
        assert_eq!(app.status_kind, StatusKind::Message);
        assert!(app.popup.deferred_slash.is_none());
    }

    #[test]
    fn delayed_slash_catalog_does_not_replace_a_later_status() {
        let mut app = App::default();
        let id = AgentId::from("agent");
        defer_slash(&mut app, &id, "/custom", 1);
        app.editor.set_text("edited");
        app.editor_revision = 2;
        app.set_status("Parked worker".into());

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
            .map(|(row, _, _)| row.name.as_str())
            .collect();
        assert_eq!(names, ["director", "worker", "orphan"]);
        app.collapsed.insert(AgentId::from("root"));
        assert_eq!(app.visible_agents().len(), 2);
    }

    #[test]
    fn inbox_row_permission_message_preserves_title_and_fallback_behavior() {
        for (title, expected) in [
            (json!("bash"), "Allow bash?"),
            (json!(17), "Allow tool operation?"),
            (json!(""), "Allow ?"),
        ] {
            let req = request(json!({"kind":"permission","request":{
                "sessionId":"s", "toolCall":{"toolCallId":"t","title":title}, "options":[]
            }}));
            assert_eq!(request_message(&req), expected);
        }

        let missing_title = request(json!({"kind":"permission","request":{
            "sessionId":"s", "toolCall":{"toolCallId":"t"}, "options":[]
        }}));
        assert_eq!(request_message(&missing_title), "Allow tool operation?");
    }

    #[test]
    fn inbox_row_elicitation_message_preserves_text_and_empty_message() {
        let multiline = request(json!({"kind":"elicitation","request":{
            "mode":"form", "sessionId":"s", "message":"Pick\none", "requestedSchema":{
                "type":"object", "properties":{"answer":{"type":"string","default":""}}
            }
        }}));
        assert_eq!(request_message(&multiline), "Pick\none");
        assert_eq!(request_message(&multiline).replace('\n', " "), "Pick one");

        let empty = request(json!({"kind":"elicitation","request":{
            "mode":"form", "sessionId":"s", "message":"", "requestedSchema":{
                "type":"object", "properties":{"answer":{"type":"string","default":""}}
            }
        }}));
        assert_eq!(request_message(&empty), "");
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
