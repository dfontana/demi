mod artifacts;
mod attachments;
mod board;
mod chat_details;
mod chat_header;
mod chat_identity;
mod composer_chrome;
mod copy;
mod dashboard_status;
mod desk;
mod direct;
mod feedback_layout;
mod fresh;
mod general;
mod held_recovery;
mod help;
mod history_step;
mod host;
mod imports;
mod inbox;
mod issue_export;
mod key_integrations;
mod keys;
#[cfg(test)]
mod leader_tests;
mod message;
mod mouse;
mod operations;
mod outbox;
mod panel;
mod program_status;
mod project_attention;
mod project_files;
mod remove;
mod review;
#[cfg(test)]
mod stash_tests;
mod surface;
mod sync;
mod text;
mod tree;
mod tree_ops;

pub(crate) use direct::{ReadAuthority, TransferCommand};
pub use host::{
    ActionJob, ActionOutput, AlertFeed, BoardRead, BoardReadResult, DeskRead, DeskReadResult,
    DeskWrite, DeskWriteResult, ForegroundAction, Host, HostAction, InputReporter, OpenAlertFeed,
    OperationError, OperationResult, PreparedAction, ReceiptTransport, ReviewNotes, Snapshot,
    Subscription, TreeOperation, TreeReceipt,
};
pub(crate) use operations::ResumePlan;
pub(crate) use remove::RemoveChoice;
pub use tree::resume_all_order;
pub(crate) use tree_ops::TreeJob;

use artifacts::Artifacts;
pub(crate) use artifacts::UnpublishPlan;
use board::BoardState;
use feedback_layout::{PaneFeedback, draw_feedback_rows, form_issue, take_rows};
use help::{LeaderAnchor, LeaderState};
use inbox::RequestForm;
#[cfg(test)]
use inbox::{request_message, response_for};
use text::plain_text;
#[cfg(test)]
use tree::status_glyph;

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use crate::editor::{self, Editor};
use crossterm::event::{self, Event, KeyEventKind, MouseEventKind};
use demi_protocol::acp::SessionUpdate;
use demi_protocol::agent::{AgentRow, Role};
use demi_protocol::chat::{ChatBlockKey, ChatBlockKind};
use demi_protocol::control::{AgentCommand, ModelsResult};
use demi_protocol::daemon::{Notification, SendMode};
use demi_protocol::event::{EventEnvelope, QueuedMessage, TranscriptEntry, WidgetPlacement};
use demi_protocol::history::TranscriptPosition;
use demi_protocol::ids::{AgentId, Cursor, RequestId, Timestamp};
use demi_protocol::interaction::InteractionRequest;
use demi_protocol::meta::Origin;
use demi_protocol::transcript::{Key as SourceKey, Transcript, key as source_key};
use demi_render::graphics::Placement;
use demi_render::selection::{CopyRow, selected_cells};
use demi_render::theme;
use demi_render::{Kitty, TranscriptView};
use nix::sys::time::TimeValLike;
use nix::time::{ClockId, clock_gettime};
#[cfg(test)]
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

#[cfg(any(test, feature = "integration-test-support"))]
use crate::clipboard::TextClipboard;
use crate::files::{Entry, Query, Source};
use crate::graphics::{self, Images};
use crate::terminal::{
    Input, PasteRefusal, Screen, TerminalGuard, TerminalPath, with_terminal_suspended,
};
use crate::worker::{ActionEvent, Feed, Receipt, Work, Worker};

const EVENT_POLL: Duration = Duration::from_millis(35);
const INPUT_REPORT_INTERVAL_MS: u64 = 250;

pub(crate) fn monotonic_ms() -> Option<u64> {
    u64::try_from(
        clock_gettime(ClockId::CLOCK_MONOTONIC)
            .ok()?
            .num_milliseconds(),
    )
    .ok()
}

fn deliberate_input(event: &Event) -> bool {
    match event {
        Event::Key(key) => matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat),
        Event::Mouse(mouse) => matches!(
            mouse.kind,
            MouseEventKind::Down(_)
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ),
        Event::Paste(_) => true,
        _ => false,
    }
}
const COPY_TOAST_DURATION: Duration = Duration::from_secs(2);
/// The toast a mouse-selection copy shows.
const COPY_TOAST: &str = "Copied!";
/// The status after `y` copies a row.
const COPIED_STATUS: &str = "Copied to clipboard";

/// The status when the clipboard refuses a copy.
fn clipboard_unavailable(error: impl std::fmt::Display) -> String {
    format!("Clipboard unavailable: {error}")
}
const MCP_STATUS_KEY: &str = "mcp";
/// How soon a lost subscription is retried.
const RECONNECT: Duration = Duration::from_millis(500);
/// Notifications applied per loop turn, so keys stay responsive in a burst.
const NOTES_PER_TURN: usize = 4096;
/// Submitted messages remembered per agent for Up/Down recall.
const HISTORY: usize = 100;
/// Rows either completion popup shows at once.
const POPUP_ROWS: usize = 8;
const AGENT_HEADER_MIN: u16 = 2;

fn workspace_header_label(agent: &AgentRow) -> Option<String> {
    match (&agent.workspace_id, &agent.jj_workspace) {
        (_, Some(jj)) => Some(format!("ws:{jj}@")),
        // An isolated plan has an ID before JJ has created a checkout.
        (Some(_), None) if agent.workspace_creator.as_ref() == Some(&agent.id) => {
            use demi_protocol::agent::{Lifecycle, RunStatus};
            Some(
                match agent.lifecycle {
                    Lifecycle::Queued => "ws:planned",
                    Lifecycle::Starting => "ws:pending",
                    Lifecycle::Running if agent.status == RunStatus::Starting => "ws:pending",
                    _ => "ws:inactive",
                }
                .to_owned(),
            )
        }
        (Some(w), None) => Some(format!("ws:{w}")),
        (None, None) => None,
    }
}

fn has_header_location(agent: &AgentRow) -> bool {
    if agent.lightweight_name_revision.is_some() {
        return true;
    }
    agent.role != Role::Director
        && (agent.workspace_id.is_some()
            || agent.jj_workspace.is_some()
            || !agent.cwd.as_os_str().is_empty())
}
const EDITOR_MAX_CONTENT_ROWS: u16 = 5;
const EDITOR_MIN_HEIGHT: u16 = 2;
const PICKER_WIDTH_PERCENT: u16 = 76;
const PICKER_HEIGHT_PERCENT: u16 = 70;
const PAGE_ROWS: usize = 10;
const WHEEL_ROWS: usize = 3;
/// Shown while a slash input waits for the agent's command catalog.
const NO_AGENT_SELECTED: &str = "No agent selected";
const NO_THINKING_LEVELS: &str = "No thinking levels are available";

fn is_slash_command_prefix(text: &str) -> bool {
    text.starts_with('/') && !text.contains(char::is_whitespace)
}

fn disconnected_status(error: impl std::fmt::Display) -> String {
    format!("Disconnected: {error}; reconnecting…")
}

/// Reveal a selected row without imposing the caller's clamp or scroll policy.
fn scroll_into_view(scroll: &mut usize, selected_row: usize, height: usize) {
    if selected_row < *scroll {
        *scroll = selected_row;
    } else if selected_row >= scroll.saturating_add(height) {
        *scroll = selected_row.saturating_add(1).saturating_sub(height);
    }
}

/// Window a nonempty popup's matches, preserving their order and span styles.
fn popup_rows<T>(
    matches: &[T],
    selected: usize,
    height: usize,
    mut row: impl FnMut(&T) -> Line<'static>,
) -> (usize, Vec<Line<'static>>) {
    let index = selected.min(matches.len() - 1);
    let first = index.saturating_sub(height.saturating_sub(1));
    let lines = matches
        .iter()
        .enumerate()
        .skip(first)
        .take(height)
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
    // Keep the popup between the transcript top and the composer.
    let room = input.y.saturating_sub(transcript_top);
    let height = (lines.len() as u16 + 2).min(room);
    if height < 3 || input.width < 3 {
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

/// A foreground command handed back by the action thread.
struct Foreground {
    action: ForegroundAction,
    done: Sender<Result<(), String>>,
}

/// At most one host action at a time. `request` is not yet sent to the
/// worker; `events` arrive from the action's own thread.
struct PendingAction {
    agent: AgentId,
    attach: bool,
    request: Option<HostAction>,
    events: Option<Receiver<ActionEvent>>,
    ready: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttachPhase {
    Queued,
    Waiting,
    Ready,
}

impl PendingAction {
    fn attach_phase(&self) -> Option<AttachPhase> {
        self.attach.then_some(if self.ready {
            AttachPhase::Ready
        } else if self.request.is_some() {
            AttachPhase::Queued
        } else {
            AttachPhase::Waiting
        })
    }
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
    editor: Editor,
    revision: u64,
}

#[derive(Default)]
struct DirectorCreateDialog {
    name: String,
    issue: Option<(message::Severity, String)>,
    repo_focused: bool,
    repo_cursor: usize,
    repo_request: Option<u64>,
    repo_due: bool,
    repos: Option<Result<Vec<demi_protocol::daemon::DirectorRepo>, String>>,
    checked: std::collections::BTreeSet<String>,
}

#[derive(Clone, Hash, PartialEq, Eq)]
enum NativeSource {
    Keyed(SourceKey),
    // The reducer merges these into ToolCall, but navigation distinguishes
    // both variants if a hydrated page actually contains both.
    ToolUpdate(SourceKey),
    // Unkeyed rows use their full serialized payload, not just their text,
    // kind or a digest. Only those rows take the serialization path.
    Payload(Arc<str>),
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct TranscriptItemKey {
    at: Timestamp,
    source: NativeSource,
    occurrence: usize,
}

fn transcript_item_keys(
    entries: &[TranscriptEntry],
) -> impl Iterator<Item = TranscriptItemKey> + '_ {
    let mut occurrences = HashMap::<(Timestamp, NativeSource), usize>::new();
    entries.iter().map(move |entry| {
        let source = match source_key(&entry.update) {
            Some(key) if matches!(&entry.update, SessionUpdate::ToolCallUpdate(_)) => {
                NativeSource::ToolUpdate(key)
            }
            Some(key) => NativeSource::Keyed(key),
            None => NativeSource::Payload(
                serde_json::to_value(&entry.update)
                    .unwrap_or_default()
                    .to_string()
                    .into(),
            ),
        };
        let occurrence = occurrences.entry((entry.at, source.clone())).or_default();
        let key = TranscriptItemKey {
            at: entry.at,
            source,
            occurrence: *occurrence,
        };
        *occurrence += 1;
        key
    })
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ViewportKey {
    Block(ChatBlockKey),
    Native(TranscriptItemKey),
}

#[derive(Clone)]
struct ViewportFold {
    key: ViewportKey,
    mode_local: bool,
}

#[derive(Clone, Default)]
struct TranscriptContext {
    sender_colors: demi_render::view::SenderColors,
    expanded: Vec<ViewportFold>,
    focused: Option<ViewportKey>,
    scroll: usize,
    anchor: Option<(ViewportKey, isize)>,
    follow_bottom: bool,
    align_heading: bool,
}

impl TranscriptContext {
    fn capture(
        view: &TranscriptView,
        entries: &[TranscriptEntry],
        blocks: &HashMap<u64, ChatBlockKey>,
        previous_max: usize,
    ) -> Self {
        let anchor = view.scroll_anchor().map(|anchor| anchor.parts());
        // Occurrence numbers only depend on earlier rows. Don't scan the tail
        // or touch native rows at all if every saved position is a chat block.
        let prefix_len = view
            .expanded
            .iter()
            .copied()
            .chain(view.focused)
            .chain(anchor.map(|(id, _)| id))
            .filter(|id| !blocks.contains_key(id))
            .filter_map(|id| usize::try_from(id).ok())
            .filter(|&i| i < entries.len())
            .max()
            .map_or(0, |i| i + 1);
        let keys: Vec<_> = transcript_item_keys(&entries[..prefix_len]).collect();
        let key = |id| {
            blocks
                .get(&id)
                .cloned()
                .map(ViewportKey::Block)
                .or_else(|| {
                    keys.get(usize::try_from(id).ok()?)
                        .cloned()
                        .map(ViewportKey::Native)
                })
        };
        Self {
            sender_colors: view.sender_colors().clone(),
            expanded: view
                .expanded
                .iter()
                .copied()
                .filter_map(|id| {
                    // Quiet previews an image; All expands its tool details.
                    // Even a pending read may finish as an image in the new mode.
                    let mode_local = usize::try_from(id)
                        .ok()
                        .and_then(|index| view.items.get(index))
                        .is_some_and(|item| {
                            matches!(&item.body, demi_render::model::ItemBody::Tool(tool)
                                if tool.kind == demi_render::model::ToolKind::Read)
                        });
                    Some(ViewportFold {
                        key: key(id)?,
                        mode_local,
                    })
                })
                .collect(),
            focused: view.focused.and_then(key),
            scroll: view.scroll,
            anchor: anchor.and_then(|(id, offset)| Some((key(id)?, offset))),
            follow_bottom: !view.align_heading && view.scroll == previous_max,
            align_heading: view.align_heading,
        }
    }

    fn waits_for_index(&self) -> bool {
        self.focused.iter().chain(self.anchor.as_ref().map(|(key, _)| key))
            .any(|key| matches!(key, ViewportKey::Block(block) if block.kind == ChatBlockKind::Settlement))
    }

    fn restore(
        self,
        view: &mut TranscriptView,
        entries: &[TranscriptEntry],
        blocks: &HashMap<u64, ChatBlockKey>,
    ) -> (bool, Option<demi_render::view::ScrollAnchor>) {
        let needs_native = self
            .expanded
            .iter()
            .map(|fold| &fold.key)
            .chain(&self.focused)
            .chain(self.anchor.iter().map(|(key, _)| key))
            .any(|key| matches!(key, ViewportKey::Native(_)));
        let native = if needs_native { entries } else { &[] };
        let indices: HashMap<_, _> = transcript_item_keys(native)
            .enumerate()
            .map(|(index, key)| (ViewportKey::Native(key), index as u64))
            .chain(
                blocks
                    .iter()
                    .map(|(index, key)| (ViewportKey::Block(key.clone()), *index)),
            )
            .collect();
        view.expanded = self
            .expanded
            .iter()
            .filter_map(|fold| indices.get(&fold.key).copied())
            .collect();
        view.focused = self
            .focused
            .as_ref()
            .and_then(|key| indices.get(key).copied());
        view.align_heading = self.align_heading && view.focused.is_some();
        view.scroll = self.scroll;
        let had_anchor = self.anchor.is_some();
        let anchor = self.anchor.and_then(|(key, offset)| {
            Some(demi_render::view::ScrollAnchor::from_parts(
                *indices.get(&key)?,
                offset,
            ))
        });
        (
            self.follow_bottom || (had_anchor && anchor.is_none()),
            anchor,
        )
    }
}

/// The originating draft and delivery mode travel together through deferred submission and send.
#[derive(Clone)]
pub(crate) struct Submission {
    pub(crate) id: AgentId,
    pub(crate) text: String,
    pub(crate) mode: SendMode,
    pub(crate) revision: u64,
    pub(crate) authority: Option<demi_protocol::authority::AuthorityFence>,
    authority_checked: bool,
    // Keep the command's original pane while the catalog is loading; a
    // topic is not the director's General draft even at the same revision.
    command_scope: Option<desk::DraftScope>,
    command_send_block: Option<&'static str>,
    held_review: Option<outbox::HeldWitness>,
    topic: Option<(TopicSendRoute, demi_protocol::topics::TopicId, String)>,
    catalogued_prompt: bool,
    attachments: Option<Box<attachments::AttachmentSubmission>>,
}

#[derive(Clone)]
enum TopicSendRoute {
    Legacy(demi_protocol::topics::TopicScope),
    Director {
        // The wire uses director + topic ID; retain the immutable project
        // origin locally for receipt checks if the history API changes.
        scope: demi_protocol::topics::TopicScope,
        create: Option<demi_protocol::topics::DirectorTopicStart>,
    },
}

impl TopicSendRoute {
    fn scope(&self) -> &demi_protocol::topics::TopicScope {
        match self {
            Self::Legacy(scope) | Self::Director { scope, .. } => scope,
        }
    }
}

impl Submission {
    fn new(id: AgentId, text: String, mode: SendMode, revision: u64) -> Self {
        Self {
            id,
            text,
            mode,
            revision,
            authority: None,
            authority_checked: false,
            command_scope: None,
            command_send_block: None,
            held_review: None,
            catalogued_prompt: false,
            attachments: None,
            topic: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Transcript,
    Directors,
    Projects,
    Input,
    Inbox,
    Board,
    Artifacts,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputOwner {
    Confirmation,
    Message,
    Direct,
    DirectorCreate,
    Remove,
    ChatPicker,
    Picker,
    Help,
    Leader,
    Panel,
    Desk,
    Pane,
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

#[derive(Clone)]
struct PickerOption {
    /// What is configured and shown: `provider/id`, or the thinking level.
    value: String,
    /// The model's display name beside the value.
    detail: Option<String>,
    /// How the status line names the choice.
    name: String,
}

enum PickerTarget {
    Chat {
        agent: AgentId,
        revision: u64,
        leader_scope: Option<Box<LeaderAnchor>>,
    },
    NewProject {
        root: AgentId,
        visit: u64,
        revision: u64,
        slash: bool,
        allow_custom: bool,
    },
}

struct Picker {
    target: PickerTarget,
    kind: PickerKind,
    /// Always rank from the full list, including after backspace.
    all_options: Vec<PickerOption>,
    /// The visible choices after filtering.
    options: Vec<PickerOption>,
    query: String,
    index: usize,
    unfiltered_index: usize,
    project_press: Option<(Rect, usize)>,
}

impl Picker {
    fn new(
        agent: AgentId,
        kind: PickerKind,
        models: ModelsResult,
        query: String,
        revision: u64,
    ) -> Self {
        let (all_options, current): (Vec<PickerOption>, _) = match kind {
            PickerKind::Model => (
                models
                    .models
                    .into_iter()
                    .map(|model| PickerOption {
                        value: format!("{}/{}", model.provider, model.id),
                        name: model.name.clone().unwrap_or(model.id),
                        detail: model.name,
                    })
                    .collect(),
                models.current_model,
            ),
            PickerKind::Thinking => (
                models
                    .thinking_levels
                    .into_iter()
                    .map(|level| PickerOption {
                        name: level.clone(),
                        value: level,
                        detail: None,
                    })
                    .collect(),
                models.thinking,
            ),
        };
        Self::for_options(
            PickerTarget::Chat {
                agent,
                revision,
                leader_scope: None,
            },
            kind,
            all_options,
            current.as_deref(),
            query,
        )
    }

    fn for_options(
        target: PickerTarget,
        kind: PickerKind,
        all_options: Vec<PickerOption>,
        current: Option<&str>,
        query: String,
    ) -> Self {
        let unfiltered_index = current
            .and_then(|current| {
                all_options
                    .iter()
                    .position(|option| option.value == current)
            })
            .unwrap_or(0);
        let index = if query.trim().is_empty() {
            unfiltered_index
        } else {
            0
        };
        let mut picker = Self {
            target,
            kind,
            all_options,
            options: Vec::new(),
            query,
            index,
            unfiltered_index,
            project_press: None,
        };
        picker.refresh_options();
        picker
    }

    fn refresh_options(&mut self) {
        self.options = rank_picker_options(&self.all_options, &self.query);
        let exact = self.query.trim();
        if matches!(
            self.target,
            PickerTarget::NewProject {
                allow_custom: true,
                ..
            }
        ) && self.kind == PickerKind::Model
            && demi_protocol::project::valid_project_model(exact)
            && !self.options.iter().any(|option| option.value == exact)
        {
            self.options.insert(
                0,
                PickerOption {
                    value: exact.to_owned(),
                    detail: Some("Custom · not verified".into()),
                    name: exact.to_owned(),
                },
            );
        }
    }

    fn set_query(&mut self, query: String) {
        if self.query == query {
            return;
        }
        self.query = query;
        self.refresh_options();
        self.index = if self.query.trim().is_empty() {
            self.unfiltered_index
        } else {
            0
        };
    }
}

/// Prefer an exact value or id, then id-token prefixes and fuzzy matches.
/// Display names and provider text cannot outrank a model-id token prefix.
fn rank_picker_options(options: &[PickerOption], query: &str) -> Vec<PickerOption> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return options.to_vec();
    }
    let query_chars: Vec<char> = query.chars().collect();
    let mut ranked: Vec<_> = options
        .iter()
        .enumerate()
        .filter_map(|(order, option)| {
            // Inherit clears an override, it isn't a level or model. Keep it
            // searchable by prefix without e.g. matching "hi" in "Inherit".
            if option.value.is_empty() && !option.name.to_lowercase().starts_with(&query) {
                return None;
            }
            let model_id = option
                .value
                .split_once('/')
                .map_or(option.value.as_str(), |(_, id)| id);
            let model_id_lower = model_id.to_lowercase();
            let value_lower = option.value.to_lowercase();
            let score = if value_lower == query {
                (0, 0, 0)
            } else if model_id_lower == query {
                (1, 0, 0)
            } else {
                model_id_lower
                    .split(|ch: char| !ch.is_alphanumeric())
                    .enumerate()
                    .find_map(|(token, part)| {
                        part.starts_with(&query)
                            .then_some((2, token, part.chars().count()))
                    })
                    .or_else(|| {
                        fuzzy_subsequence_score(&model_id_lower, &query_chars)
                            .map(|(gaps, start)| (3, gaps, start))
                    })
                    .or_else(|| {
                        fuzzy_subsequence_score(&value_lower, &query_chars)
                            .map(|(gaps, start)| (4, gaps, start))
                    })
                    .or_else(|| {
                        fuzzy_subsequence_score(&option.name.to_lowercase(), &query_chars)
                            .map(|(gaps, start)| (5, gaps, start))
                    })?
            };
            Some((score, order, option.clone()))
        })
        .collect();
    ranked.sort_by_key(|(score, order, _)| (*score, *order));
    ranked.into_iter().map(|(_, _, option)| option).collect()
}

fn fuzzy_subsequence_score(candidate: &str, query: &[char]) -> Option<(usize, usize)> {
    let candidate: Vec<char> = candidate.chars().collect();
    let mut first = None;
    let mut last = 0;
    let mut next = 0;
    for needle in query {
        let offset = candidate[next..].iter().position(|ch| ch == needle)?;
        let at = next + offset;
        first.get_or_insert(at);
        last = at;
        next = at + 1;
    }
    let Some(first) = first else {
        return Some((0, 0));
    };
    Some((last - first + 1 - query.len(), first))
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
    /// The selected request as a form; rebuilt when its source changes.
    form: Option<Arc<RequestForm>>,
    forms: inbox::FormsState,
    handoffs: inbox::Handoffs,
    editor: Editor,
    index: usize,
    request: Option<RequestId>,
    scroll: usize,
    /// A wheel-selected list row cannot be reviewed until it is shown.
    wheel_unpainted: bool,
    detail_open: bool,
    /// The custom-answer step just sent; only its explicit successor can take focus.
    awaiting_custom_step: Option<(AgentId, RequestId)>,
    prompt_scroll: u16,
    choice_index: usize,
    choice_scroll: usize,
    browse_choices: bool,
    request_issue: Option<(RequestId, String)>,
    /// Text/choice browsing in detail leaves the answer under Enter unchanged.
    selection_hidden: bool,
    revision: u64,
    /// Open requests already seen; `None` until the first snapshot, so
    /// questions that were open at startup do not ring.
    known_requests: Option<HashSet<RequestId>>,
    bell: bool,
    bell_enabled: bool,
}

#[derive(Default)]
struct TranscriptState {
    view: TranscriptView,
    agent: Option<AgentId>,
    /// The focused agent's entries (the protocol reducer over the page
    /// fetched plus pushed events); `transcript` renders them.
    model: Transcript,
    /// Row positions touched by the reducer in this feed batch.
    changed_entries: HashSet<usize>,
    /// Even a non-row update invalidates pending paint/receipt intents.
    model_changed: bool,
    hydration: Hydration,
    hydrate_due: bool,
    /// Where the preceding page ends; `None` when there is no older history.
    older: Option<TranscriptPosition>,
    older_due: bool,
    older_fetch: Option<TranscriptPosition>,
    older_step: Option<history_step::OlderStep>,
    history_gap: bool,
    previous_max: usize,
    restore_follow_bottom: Option<bool>,
    restore_anchor: Option<demi_render::view::ScrollAnchor>,
    /// The terminal confirmed kitty graphics at startup; `None` keeps every
    /// image and diagram as text, and nothing graphical is written.
    kitty: Option<Kitty>,
    /// Web targets captured before covering widgets paint over the transcript.
    frame_links: crate::terminal::links::FrameLinks,
    /// Images the terminal holds, and what the last frame needs: the
    /// transcript's visible images and every id its layout uses (`None` when
    /// the transcript wasn't drawn).
    images: Images,
    frame_images: Vec<Arc<Placement>>,
    frame_live: Option<HashSet<u32>>,
}

impl TranscriptState {
    fn reset_entries(&mut self) {
        self.view.reset_entries(self.model.entries());
        self.changed_entries.clear();
    }

    fn sync_entries(&mut self) {
        self.view
            .sync_entries(self.model.entries(), &self.changed_entries);
        self.changed_entries.clear();
    }
}

struct PendingPicker {
    agent: AgentId,
    /// The revision of the request, not necessarily the live draft revision.
    revision: u64,
    intent: PickerIntent,
}

enum PickerIntent {
    /// After Enter on a bare command, even early typing belongs to the picker.
    Bare(PickerKind, String),
    /// A space or an argument already in the composer starts a live draft query.
    Slash(PickerKind),
    /// A chooser from Space c m never writes the draft as the owner filters.
    LeaderModel(Box<LeaderAnchor>),
}

impl PendingPicker {
    fn kind(&self) -> PickerKind {
        match self.intent {
            PickerIntent::Bare(kind, _) | PickerIntent::Slash(kind) => kind,
            PickerIntent::LeaderModel(_) => PickerKind::Model,
        }
    }
}

#[derive(Default)]
struct PopupState {
    /// A slash input submitted before its agent's catalog arrived. It runs
    /// against the catalog once loaded if the draft is still unchanged, so a
    /// built-in never reaches the model as prompt text.
    deferred_slash: Option<Submission>,
    picker: Option<Picker>,
    pending_picker: Option<PendingPicker>,
    pending_thinking_cycle: Option<(AgentId, LeaderAnchor)>,
    /// The highlighted row of the slash-command popup, and whether the
    /// owner chose it (↑/↓, wheel or click) rather than it being the default.
    slash_index: usize,
    slash_chosen: bool,
    /// `@` completion: the home `~/` means, the directory the TUI started in
    /// (the director's own cwd is empty, so it completes from here), listings
    /// by source (kept only while the popup is open), the last ranking, and
    /// the agent and draft revision Esc closed the popup at.
    home: Option<PathBuf>,
    launch_dir: Option<PathBuf>,
    listings: HashMap<Source, Listing>,
    at_ranked: Option<(Query, Vec<Entry>)>,
    at_dismissed: Option<(Option<desk::DraftScope>, u64)>,
    /// A completion key was pressed before its path listing had a match.
    path_tab_wait: Option<(desk::DraftScope, u64)>,
}

#[derive(Default)]
struct HitRects {
    board_rect: Rect,
    board_content: Rect,
    artifact_rows: Rect,
    /// The last draw hid the transcript behind Inbox or a native panel, so
    /// `transcript_inner` is stale and must not take clicks.
    transcript_hidden: bool,
    /// Transcript bounds before the pager adds its own status row.
    transcript_area: Rect,
    transcript_inner: Rect,
    input_rect: Rect,
    project_input: Option<(AgentId, u64, u64)>,
    /// Where the popup was drawn and its first row's match index.
    slash_popup: Option<(Rect, usize)>,
    project_completion_choice: Option<usize>,
    project_picker_choice: Option<usize>,
    help: Rect,
    help_rows: u16,
    leader: Rect,
    picker: Rect,
    picker_rows: Option<(Rect, usize)>,
    inbox_list: Rect,
    inbox_prompt: Rect,
    inbox_choices: Rect,
    remove_result: Rect,
    director_repos: Rect,
}

#[derive(Default)]
struct LinkState {
    state: Link,
    feed: Option<Receiver<Feed>>,
    lists_due: bool,
    /// The list RPC is in flight; pushes wait until its baseline is installed.
    snapshot_inflight: bool,
    snapshot_notifications: Vec<Notification>,
    last_input_monotonic_ms: Option<u64>,
    reported_input_monotonic_ms: Option<u64>,
    input_reporter: Option<InputReporter>,
    connected: bool,
    problem: Option<String>,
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
    /// Press cell when a click, but not a selection, may take the Insert composer's focus.
    focus_on_click: Option<ratatui::layout::Position>,
    indicator: Option<general::ChatIndicatorPress>,
}

impl TranscriptDrag {
    fn endpoint(&self, x: u16, y: u16) -> (usize, usize) {
        selection_endpoint(self.rect, self.rows.len(), x, y)
    }
}

fn selection_endpoint(rect: Rect, rows: usize, x: u16, y: u16) -> (usize, usize) {
    let last = rows.saturating_sub(1);
    if y < rect.y {
        return (0, 0);
    }
    let row = usize::from(y - rect.y);
    if row > last {
        return (last, usize::MAX);
    }
    (row, usize::from(x.saturating_sub(rect.x)))
}

enum ConfirmationKind {
    Quit(Box<operations::ExitPlan>),
    Agent(operations::AgentPlan),
    Writer(Box<ResumePlan>),
    Tree(tree_ops::TreeJob),
    Artifact(Box<artifacts::UnpublishPlan>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewDisarmed {
    Input,
    State,
}

struct Confirmation {
    kind: ConfirmationKind,
    area: Rect,
    accept: Rect,
    cancel: Rect,
    pressed_accept: bool,
    held_enter_hint: bool,
    disarmed: Option<ReviewDisarmed>,
}

impl Confirmation {
    fn new(kind: ConfirmationKind) -> Self {
        Self {
            kind,
            area: Rect::default(),
            accept: Rect::default(),
            cancel: Rect::default(),
            pressed_accept: false,
            held_enter_hint: false,
            disarmed: None,
        }
    }

    fn clear_hits(&mut self) {
        self.area = Rect::default();
        self.accept = Rect::default();
        self.cancel = Rect::default();
        self.pressed_accept = false;
    }
}

struct App {
    tty: TerminalPath,
    agents: Vec<AgentRow>,
    primary_director_id: Option<AgentId>,
    authoritative_snapshot_received: bool,
    selected: Option<AgentId>,
    editor_agent: Option<AgentId>,
    drafts: HashMap<AgentId, AgentDraft>,
    attachments: attachments::Attachments,
    prompt_stashes: HashMap<AgentId, editor::StashedPrompt>,
    staged_review_notes:
        HashMap<(demi_protocol::ids::WorkspaceId, std::path::PathBuf, String), String>,
    /// The last selected agent in each independent root conversation.
    root_selection: HashMap<AgentId, AgentId>,
    /// A successful create receipt can precede its subscribed row update.
    pending_root_focus: Option<AgentId>,
    /// Viewport and expansion state keyed by transcript owner across switches.
    transcript_context: HashMap<(AgentId, bool), TranscriptContext>,
    last_chat_presentation: HashMap<AgentId, bool>,
    focus: Focus,
    prior_focus: Focus,
    editor: Editor,
    inbox: InboxState,
    direct: direct::DirectWork,
    fresh: fresh::Fresh,
    chat_header: chat_header::ChatHeader,
    desk: desk::Desk,
    project_history_gaps: HashSet<AgentId>,
    terminal_blurred: bool,
    chat: general::Chat,
    board: BoardState,
    artifacts: Artifacts,
    panels: panel::Panels,
    transcript: TranscriptState,
    transcript_drag: Option<TranscriptDrag>,
    copied_until: Option<(Instant, copy::CopyOutcome)>,
    copies: copy::Transfers,
    imports: imports::Imports,
    dashboard: dashboard_status::DashboardStatus,
    #[cfg(any(test, feature = "integration-test-support"))]
    clipboard: Option<Box<dyn TextClipboard>>,
    /// Each agent's slash-command catalog, and whether to fetch the
    /// selected agent's.
    commands: HashMap<AgentId, Vec<AgentCommand>>,
    command_errors: HashMap<AgentId, String>,
    commands_due: bool,
    help: bool,
    /// The `space a d` Delete dialog, from confirmation to result.
    remove: Option<remove::RemoveDialog>,
    director_create: Option<DirectorCreateDialog>,
    director_repo_generation: u64,
    /// First row of the single-column help overlay on narrow terminals.
    help_scroll: u16,
    /// Runs `$EDITOR` on a draft while the terminal is handed over; tests
    /// replace it so no process or terminal work happens.
    external_editor: fn(&App, &str) -> Result<String, String>,
    popup: PopupState,
    hit_rects: HitRects,
    link: LinkState,
    editor_revision: u64,
    pending: Option<Work>,
    pending_epoch: Option<sync::Epoch>,
    command_lane: sync::CommandLane,
    command_epoch: Option<sync::Epoch>,
    send_wait: Option<sync::SendWait>,
    deferred_send_receipt: Option<Receipt>,
    outbox: outbox::Outbox,
    held_recovery: held_recovery::HeldRecovery,
    next_receipt: u64,
    mutation_progress: Option<sync::Progress>,
    compacting: std::collections::BTreeMap<AgentId, sync::CompactionWait>,
    tree_run: Option<tree_ops::TreeRun>,
    queued_operations: Vec<operations::AgentPlan>,
    composer_chrome: composer_chrome::ComposerChrome,
    work_echo: composer_chrome::WorkEcho,
    reduce_motion: bool,
    action: Option<PendingAction>,
    interrupt_during_attach: bool,
    dirty: bool,
    leader: Option<LeaderState>,
    arrow_bursts: Vec<(event::KeyEvent, Instant)>,
    stash_suffix_down: bool,
    review_suffix_down: Option<event::KeyCode>,
    visible: bool,
    message: message::Feedback,
    history: HashMap<AgentId, Vec<String>>,
    history_pos: Option<(AgentId, usize)>,
    // Only the chosen, visibly rendered operation can be accepted.
    quit_confirmation: Option<Confirmation>,
    paste_refusal: Option<PasteRefusal>,
    waiting_for_control: bool,
    quit: bool,
    redraw_after_external: bool,
}

impl Default for App {
    fn default() -> Self {
        let inbox = InboxState {
            bell_enabled: true,
            ..InboxState::default()
        };
        let transcript = TranscriptState::default();
        let link = LinkState::default();
        let popup = PopupState {
            home: std::env::var_os("HOME").map(PathBuf::from),
            launch_dir: std::env::current_dir().ok(),
            ..PopupState::default()
        };

        Self {
            agents: Vec::new(),
            primary_director_id: None,
            authoritative_snapshot_received: false,
            selected: None,
            editor_agent: None,
            tty: TerminalPath::default(),
            drafts: HashMap::new(),
            attachments: Default::default(),
            prompt_stashes: HashMap::new(),
            staged_review_notes: HashMap::new(),
            root_selection: HashMap::new(),
            pending_root_focus: None,
            transcript_context: HashMap::new(),
            last_chat_presentation: HashMap::new(),
            focus: Focus::Transcript,
            prior_focus: Focus::Transcript,
            editor: Editor::default(),
            inbox,
            direct: direct::DirectWork::default(),
            fresh: fresh::Fresh::default(),
            chat_header: chat_header::ChatHeader::default(),
            desk: desk::Desk::default(),
            project_history_gaps: HashSet::new(),
            terminal_blurred: false,
            chat: general::Chat::default(),
            board: BoardState::default(),
            artifacts: Artifacts::default(),
            panels: Default::default(),
            transcript,
            transcript_drag: None,
            copied_until: None,
            copies: copy::Transfers::default(),
            imports: imports::Imports::default(),
            dashboard: Default::default(),
            #[cfg(any(test, feature = "integration-test-support"))]
            clipboard: None,
            commands: HashMap::new(),
            command_errors: HashMap::new(),
            commands_due: false,
            help: false,
            remove: None,
            director_create: None,
            director_repo_generation: 0,
            help_scroll: 0,
            external_editor: |_, text| external_edit(text),
            popup,
            hit_rects: HitRects::default(),
            link,
            editor_revision: 0,
            pending: None,
            pending_epoch: None,
            command_lane: Default::default(),
            command_epoch: None,
            send_wait: None,
            deferred_send_receipt: None,
            outbox: Default::default(),
            held_recovery: Default::default(),
            next_receipt: 0,
            mutation_progress: None,
            compacting: Default::default(),
            tree_run: None,
            queued_operations: Vec::new(),
            composer_chrome: composer_chrome::ComposerChrome::default(),
            work_echo: Default::default(),
            reduce_motion: std::env::var("DEMI_REDUCE_MOTION").is_ok_and(|value| value == "1"),
            action: None,
            interrupt_during_attach: false,
            dirty: true,
            leader: None,
            arrow_bursts: Vec::new(),
            stash_suffix_down: false,
            review_suffix_down: None,
            visible: true,
            message: Default::default(),
            history: HashMap::new(),
            history_pos: None,
            quit_confirmation: None,
            paste_refusal: None,
            waiting_for_control: false,
            quit: false,
            redraw_after_external: false,
        }
    }
}

/// Run the TUI until the owner quits. A normal quit never stops
/// agents; the daemon and shims continue independently.
pub fn run(host: impl Host + Send + 'static) -> Result<(), String> {
    prewarm_common_syntax();
    let notice = {
        let _guard = TerminalGuard::enter().map_err(|e| format!("terminal setup: {e}"))?;
        let mut app = App::default();
        let mut terminal = app
            .tty
            .screen()
            .map_err(|e| format!("terminal backend: {e}"))?;
        app.tty.alerts = crate::terminal::alerts::Alerts::new(host.desktop_alert_source());
        let worker = Worker::start(host)?;
        #[cfg(feature = "integration-test-support")]
        if let Some(clipboard) = test_support::file_clipboard() {
            app.clipboard = Some(clipboard);
        }
        let result = app.event_loop(&mut terminal, &worker);
        app.release_imports();
        app.tty.release();
        result?;
        app.exit_notice()
    };
    if let Some(notice) = notice {
        eprintln!("{notice}");
    }
    Ok(())
}

impl App {
    /// Foreground-to-background paint order. The panel is painted in the
    /// underlying chat pane, but unlike slash/path completion it is modal.
    fn input_owner(&self) -> InputOwner {
        if self.paste_refusal.is_some()
            || self.quit_confirmation.is_some()
            || self.outbox.review_open()
            || self.fresh.review_open()
        {
            InputOwner::Confirmation
        } else if self.message_reader_visible() {
            InputOwner::Message
        } else if self.direct_has_dialog() {
            InputOwner::Direct
        } else if self.director_create.is_some() {
            InputOwner::DirectorCreate
        } else if self
            .remove
            .as_ref()
            .is_some_and(remove::RemoveDialog::is_visible)
        {
            InputOwner::Remove
        } else if self.chat_header.is_open() {
            InputOwner::ChatPicker
        } else if self.popup.picker.is_some() {
            InputOwner::Picker
        } else if self.help {
            InputOwner::Help
        } else if self.leader.is_some() {
            InputOwner::Leader
        } else if self.panels.active() {
            InputOwner::Panel
        } else if self.desk_is_open() {
            InputOwner::Desk
        } else {
            InputOwner::Pane
        }
    }

    fn message_reader_visible(&self) -> bool {
        self.message.is_open() && !self.panels.active()
    }

    fn yank(&mut self, text: String) {
        self.copy_report(text, COPIED_STATUS.into());
    }

    fn composer_owns_input(&self) -> bool {
        self.focus == Focus::Input && self.input_owner() == InputOwner::Pane
    }

    fn can_show_picker(&self) -> bool {
        self.composer_owns_input() && self.action.is_none()
    }

    fn picker_draft_is_current(&self, pending: &PendingPicker) -> bool {
        self.selected.as_ref() == Some(&pending.agent)
            && self.editor_agent == self.selected
            && match &pending.intent {
                PickerIntent::Bare(..) => pending.revision == self.editor_revision,
                PickerIntent::Slash(kind) => kind.query_from_draft(&self.editor.text()).is_some(),
                PickerIntent::LeaderModel(scope) => {
                    self.leader_anchor() == **scope && pending.revision == self.editor_revision
                }
            }
    }

    fn dismiss_pickers(&mut self) {
        self.popup.picker = None;
        self.popup.pending_picker = None;
        self.popup.pending_thinking_cycle = None;
    }

    fn reconcile_pending_picker(&mut self) {
        if let Some(pending) = &self.popup.pending_picker
            && match pending.intent {
                PickerIntent::Bare(..) | PickerIntent::Slash(_) => {
                    !self.can_show_picker() || !self.picker_draft_is_current(pending)
                }
                PickerIntent::LeaderModel(_) => {
                    !self.can_show_leader_model() || !self.picker_draft_is_current(pending)
                }
            }
        {
            // Drop the chooser intent, not its in-flight query.
            self.popup.pending_picker = None;
            self.dirty = true;
        }
    }

    /// Send the first input promptly; coalesce typing bursts, including the
    /// final event in a burst. Resubscribing can send only the original tick.
    fn report_input_if_due(&mut self) {
        if self.link.input_reporter.is_none() || !self.visible || self.link.state != Link::Up {
            return;
        }
        let Some(tick) = self.link.last_input_monotonic_ms else {
            return;
        };
        if self.link.reported_input_monotonic_ms.is_none_or(|old| {
            old != tick
                && monotonic_ms()
                    .is_some_and(|now| now.saturating_sub(old) >= INPUT_REPORT_INTERVAL_MS)
        }) {
            self.report_input(Some(tick));
        }
    }

    fn report_input(&mut self, tick: Option<u64>) {
        if let Some(report) = &mut self.link.input_reporter {
            match report(tick) {
                Ok(()) => self.link.reported_input_monotonic_ms = tick,
                Err(error) => self.lost(format!("Event connection lost: {error}; reconnecting…")),
            }
        }
    }

    fn drop_input_reporter(&mut self) {
        self.link.input_reporter = None;
        self.link.reported_input_monotonic_ms = None;
    }

    /// The terminal guard handles the title; callers handle terminal errors.
    fn begin_terminal_handoff(&mut self) {
        // /copy may still be waiting for the command catalog, not its text.
        // Even a failed editor handoff must retire that gesture, not the draft.
        self.popup.deferred_slash.take_if(|draft| {
            matches!(
                text::classify_input(&draft.text),
                text::ComposerText::Slash("copy", "")
            )
        });
        self.copies.assistant_requested = false;
        self.cancel_copies("Handoff · clipboard unconfirmed");
        self.release_imports();
        self.tty.release();
        self.dashboard = Default::default();
        self.transcript.kitty = None;
        self.cancel_chat_intent();
        self.visible = false;
        self.link.last_input_monotonic_ms = None;
        if self.link.reported_input_monotonic_ms.is_some() {
            self.report_input(None);
        }
    }

    fn finish_terminal_handoff(&mut self) {
        self.transcript.images.forget();
        self.visible = true;
    }

    fn external_editor_target(&mut self, target: ExternalEditorTarget) -> (&mut Editor, &mut u64) {
        match target {
            ExternalEditorTarget::Input => (&mut self.editor, &mut self.editor_revision),
            ExternalEditorTarget::Inbox => (&mut self.inbox.editor, &mut self.inbox.revision),
        }
    }

    fn edit_externally(&mut self, target: ExternalEditorTarget) {
        self.redraw_after_external = true;
        let original = self.external_editor_target(target).0.text();
        match self.run_external_editor(&original) {
            Ok(text) => {
                if matches!(target, ExternalEditorTarget::Input)
                    && self.bound_topic().is_none()
                    && text == original
                    && self.current_draft_send_pending()
                {
                    // Returning unchanged is neither a fresh draft nor consent
                    // to retry a possibly delivered submission.
                    return;
                }
                let (editor, revision) = self.external_editor_target(target);
                editor.set_text(&text);
                // A successful editor invocation invalidates pending work even
                // when the editor returns the same text.
                *revision += 1;
            }
            Err(error) => {
                if matches!(target, ExternalEditorTarget::Inbox)
                    && let Some(id) = self.inbox.request.clone()
                {
                    self.inbox_issue(&id, error);
                } else {
                    self.notice(message::Severity::Error, error);
                }
            }
        }
    }

    fn run_external_editor(&mut self, text: &str) -> Result<String, String> {
        self.begin_terminal_handoff();
        let result = (self.external_editor)(self, text);
        self.finish_terminal_handoff();
        result
    }

    /// Writes the image transmissions and deletions the last drawn frame
    /// needs; a no-op unless the terminal confirmed kitty graphics.
    fn flush_images(&mut self, out: &mut impl Write) -> io::Result<()> {
        let visible = std::mem::take(&mut self.transcript.frame_images);
        let live = self.transcript.frame_live.take();
        if self.transcript.kitty.is_none() {
            return Ok(());
        }
        self.transcript.images.sync(&visible, live.as_ref(), out)
    }

    fn should_ring_for(&self, agent: &AgentId) -> bool {
        self.inbox.bell_enabled && self.visible && self.selected.as_ref() != Some(agent)
    }

    fn work_echo_painted(&self) -> bool {
        self.visible
            && self.composer_chrome.echo_cells > 0
            && self.composer_chrome.recipient == self.selected
    }

    fn work_echo_wait(&self, now: Instant) -> Option<Duration> {
        self.work_echo_painted()
            .then(|| self.work_echo.until_step(now))
            .flatten()
    }

    fn tick_work_echo(&mut self, now: Instant) -> bool {
        let painted = self.work_echo_painted();
        if !painted && !self.work_echo.started() {
            return false;
        }
        // Losing spare cells hides the motion, not the underlying work.
        // Keep this exact recipient's epoch without scheduling paint ticks.
        let active = if !self.reduce_motion
            && self.visible
            && self.confirmed_composer_activity().is_some()
        {
            self.selected.as_ref()
        } else {
            None
        };
        self.work_echo.tick(now, active, painted)
    }

    fn expire_copy_toast(&mut self, now: Instant) -> bool {
        if self.copied_until.is_some_and(|(until, _)| now >= until) {
            self.copied_until = None;
            return true;
        }
        false
    }

    fn tick_visual_deadlines(&mut self, now: Instant) {
        self.dirty |= self.tick_work_echo(now);
        self.dirty |= self.expire_copy_toast(now);
        self.dirty |= self.expire_message(now);
    }

    fn terminal_resized(&mut self) {
        self.cancel_chat_intent();
        self.project_layout_only();
        self.panels.reset_review();
        self.hit_rects = HitRects::default();
        if let Some(picker) = &mut self.popup.picker {
            picker.project_press = None;
        }
        self.transcript_drag = None;
        self.chat_header.clear_buttons();
        self.chat_header.clear_picker_hits();
        self.invalidate_desk_paint();
        self.invalidate_topic_paint();
        self.invalidate_direct_paint();
        self.clear_handoff_paint();
        if let Some(leader) = &mut self.leader {
            leader.quiet_painted = false;
        }
        self.message.invalidate_hits();
        self.outbox.invalidate_paint();
        self.artifacts.invalidate_paint();
        self.fresh.clear_paint();
        if let Some(dialog) = &mut self.remove {
            dialog.clear_hits();
        }
        if let Some(confirm) = &mut self.quit_confirmation {
            confirm.clear_hits();
        }
        // ratatui clears the screen on resize, including kitty images. Refit
        // to the new cell dimensions and transmit visible images again.
        if self.transcript.kitty.is_some() {
            self.transcript.kitty = Some(graphics::kitty_cells());
            self.transcript.images.forget();
        }
    }

    fn event_loop(&mut self, terminal: &mut Screen, worker: &Worker) -> Result<(), String> {
        let mut project_files = project_files::ProjectFiles::default();
        loop {
            self.report_input_if_due();
            if let Some(foreground) = self.pump(worker) {
                self.begin_terminal_handoff();
                let result = with_terminal_suspended(foreground.action)
                    .map_err(|e| format!("suspend terminal: {e}"))?;
                let _ = foreground.done.send(result);
                self.finish_terminal_handoff();
                self.dirty = true;
                repaint_all(terminal).map_err(|e| format!("redraw after host action: {e}"))?;
            }
            self.tty
                .acquire()
                .map_err(|e| format!("terminal negotiation: {e}"))?;
            let caught_up = self.drain_feed();
            self.tty
                .alerts
                .reconcile(
                    self.link.state == Link::Up,
                    caught_up,
                    &mut self.tty.output(),
                )
                .and_then(|()| self.tty.output().flush())
                .map_err(|e| format!("write terminal alert: {e}"))?;
            self.observe_outbox_review();
            self.observe_fresh_review();
            if std::mem::take(&mut self.inbox.bell) {
                let backend = terminal.backend_mut();
                backend
                    .write_all(b"\x07")
                    .and_then(|()| Write::flush(backend))
                    .map_err(|e| format!("ring bell: {e}"))?;
            }
            if std::mem::take(&mut self.transcript.model_changed) {
                self.transcript.sync_entries();
                self.rebuild_chat_keys();
                self.dirty = true;
            }
            let now = Instant::now();
            self.tick_visual_deadlines(now);
            self.tick_artifact_opener();
            let waiting = self.tty.waiting_for_control(now);
            self.dirty |= waiting != self.waiting_for_control;
            self.waiting_for_control = waiting;
            let owner = self.input_owner();
            crate::terminal::report_all_key_events(
                terminal.backend_mut(),
                (self.message.issues_open() && owner == InputOwner::Message)
                    || self.desk_update_keys_active()
                    || owner == InputOwner::Leader
                    || self.review_letter(owner).is_some()
                    || self.review_suffix_down.is_some()
                    || self.fresh.review_open()
                    || self.focus == Focus::Artifacts
                    || self.artifact_review_open(),
            )
            .map_err(|error| format!("set local keyboard mode: {error}"))?;
            if self.dirty {
                // Images go out inside the draw, before ratatui flushes the
                // rows that show them (same stdout, so in order).
                let mut images = Ok(());
                terminal
                    .draw(|frame| {
                        self.draw(frame);
                        images = self.flush_images(&mut self.tty.output());
                        self.transcript.frame_links.encode(frame.buffer_mut());
                    })
                    .map_err(|e| format!("draw TUI: {e}"))?;
                images.map_err(|e| format!("draw images: {e}"))?;
                if self.work_echo_painted()
                    && let Some(recipient) = &self.selected
                {
                    self.work_echo.start(recipient, Instant::now());
                }
                self.dirty = false;
            }

            let now = Instant::now();
            project_files.tick(self, worker);
            self.tick_imports(worker, caught_up, now)
                .map_err(|e| format!("terminal file drop: {e}"))?;
            // Committing the copy can change what Enter sends. Paint the
            // current files before reading another key, even a buffered one.
            if self.dirty && !self.import_pending() {
                continue;
            }
            self.tick_dashboard(caught_up, now)
                .map_err(|e| format!("terminal status: {e}"))?;
            self.tick_copies(now)
                .map_err(|e| format!("terminal paste mode: {e}"))?;
            let wait = self.work_echo_wait(now).unwrap_or(EVENT_POLL);
            let Some(input) = self
                .tty
                .read(EVENT_POLL.min(wait))
                .map_err(|e| format!("read terminal event: {e}"))?
            else {
                continue;
            };
            let event = match input {
                Input::Event(event) => event,
                Input::PasteRefused(reason) => {
                    // A trailing Enter must not send the pre-paste draft,
                    // accept a form, or activate whatever was underneath.
                    self.paste_refusal = Some(reason);
                    self.dirty = true;
                    continue;
                }
                Input::Apc(body) => {
                    self.tty.apc(&body);
                    continue;
                }
                Input::Reply(reply) => {
                    if self.tty.reply(&reply, Instant::now()) {
                        self.transcript.kitty = Some(graphics::kitty_cells());
                        std::thread::spawn(demi_render::mermaid::prewarm);
                        self.dirty = true;
                    }
                    continue;
                }
                // Never reinterpret protocol traffic as input or activity.
                Input::Osc(body) => {
                    self.tty.alerts.reply(&body, Instant::now());
                    self.tty.status.reply(&body, Instant::now());
                    self.drop_frame(worker, &body, Instant::now())
                        .map_err(|e| format!("terminal file drop: {e}"))?;
                    self.clipboard_frame(&body, Instant::now());
                    continue;
                }
                Input::InvalidOsc => {
                    self.drop_frame(worker, b"72;", Instant::now())
                        .map_err(|e| format!("terminal file drop: {e}"))?;
                    self.cancel_copies("Invalid clipboard response");
                    continue;
                }
            };
            if self.link.input_reporter.is_some() && self.visible && deliberate_input(&event) {
                self.link.last_input_monotonic_ms = monotonic_ms();
            }
            self.dirty = true;
            match event {
                Event::Key(key) => {
                    if let Some(action) = self.key(key) {
                        self.start_action(action);
                    }
                    if self.redraw_after_external {
                        self.redraw_after_external = false;
                        repaint_all(terminal)
                            .map_err(|e| format!("redraw after external command: {e}"))?;
                    }
                }
                Event::Mouse(mouse) => {
                    if let Some(confirm) = &mut self.quit_confirmation
                        && !mouse.modifiers.is_empty()
                    {
                        confirm.pressed_accept = false;
                    } else {
                        self.mouse(mouse.kind, mouse.column, mouse.row);
                    }
                }
                Event::Paste(text) if !text.is_empty() => self.paste(&text),
                Event::Paste(_) => {}
                Event::Resize(_, _) => self.terminal_resized(),
                Event::FocusGained => self.project_terminal_focus(true),
                Event::FocusLost => {
                    self.interrupt_desk_update_controls();
                    self.project_terminal_focus(false);
                    self.invalidate_fresh_review();
                }
            }
            if self.quit {
                self.visible = false;
                self.drop_input_reporter();
                return Ok(());
            }
            self.reconcile_pending_picker();
        }
    }

    fn start_action(&mut self, action: HostAction) {
        self.transcript_drag = None;
        let (agent, attach) = match &action {
            HostAction::Attach(agent) => (agent, true),
            HostAction::Review(agent, _) => (agent, false),
        };
        if let Some(pending) = &self.action {
            let verb = if pending.attach { "attach" } else { "review" };
            self.notice(
                message::Severity::Warning,
                format!(
                    "{verb}: {} is already pending; not started again",
                    self.agent_name(&pending.agent)
                ),
            );
            return;
        }
        self.action = Some(PendingAction {
            agent: agent.clone(),
            attach,
            request: Some(action),
            events: None,
            ready: false,
        });
        if !self.command_worker_open() {
            self.action_setup_failed("Host worker unavailable".into());
        }
        self.dirty = true;
    }

    fn agent_name(&self, id: &AgentId) -> String {
        self.agents
            .iter()
            .find(|r| &r.id == id)
            .map_or_else(|| id.0.clone(), |r| r.name.clone())
    }

    /// Printed after the terminal is restored when `q` left an attach behind.
    fn exit_notice(&self) -> Option<String> {
        let mut notes = self.exit_project_create_checks().into_iter().map(|(root, operation)| {
            format!("demi: unconfirmed project start under {root}, operation {operation}. Quit did not cancel or resend it. Exact status checks are local to this TUI; reopening does not restore them. Check the original director’s Desk for a project before starting again. Keep these IDs for diagnosis.")
        }).collect::<Vec<_>>();
        notes.extend(self.exit_held_recovery_checks().into_iter().map(|params| format!(
            "demi: local held recovery check lost for lead {}, batch {}, authority revision {}. Quit did not retry it. If recovery committed and is the latest one, open Recovered input in that lead’s Overview to read it without changing the draft.",
            params.id, params.expected_held_recovery, params.authority.revision,
        )));
        notes.extend(self.exit_attach_notice());
        (!notes.is_empty()).then(|| notes.join("\n"))
    }

    fn exit_attach_notice(&self) -> Option<String> {
        let pending = self.action.as_ref()?;
        let name = self.agent_name(&pending.agent);
        let id = &pending.agent.0;
        Some(match pending.attach_phase()? {
            AttachPhase::Queued => format!(
                "demi: quit before the attach to {name} was sent. Demi did not start this attach."
            ),
            AttachPhase::Waiting => format!(
                "demi: quit while the attach request for {name} was waiting. The lease status is not confirmed; quitting did not cancel the request. Inspect {name} before trying another action. If the handoff became ready, `demi repair attach --id {id}` reaches the interactive session."
            ),
            AttachPhase::Ready => format!(
                "demi: quit before demid confirmed handback from the attach to {name}. Inspect the agent before resuming. If its interactive session is still running, `demi repair attach --id {id}` reconnects."
            ),
        })
    }
}

/// Force the next draw to repaint every cell after the terminal was handed to
/// another program. Unlike `Terminal::clear`, this never queries the cursor
/// position, which can stall or fail on a terminal that does not answer.
fn repaint_all(terminal: &mut Screen) -> io::Result<()> {
    terminal.backend_mut().clear_region(ClearType::All)?;
    // Each swap resets the buffer it makes current, so two reset both.
    terminal.swap_buffers();
    terminal.swap_buffers();
    Ok(())
}

fn prewarm_common_syntax() {
    // Short-lived PTYs can exercise the same renderer with cold grammars.
    // Do not compile four unused languages for every independent session.
    #[cfg(feature = "integration-test-support")]
    if test_support::LAZY_SYNTAX.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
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
        match result {
            Ok(message) => self.notice(message::Severity::Info, message),
            Err(error) => self.notice(message::Severity::Error, error),
        }
    }

    fn draw(&mut self, frame: &mut ratatui::Frame<'_>) {
        self.draw_screen(frame);
        let (title, detail, hint) = if self.waiting_for_control {
            (
                "Waiting for terminal data",
                "Incomplete control string",
                "Ctrl+x cancel (legacy terminal)",
            )
        } else if let Some(reason) = &self.paste_refusal {
            let detail = match reason {
                PasteRefusal::LateOpener => "Late paste after Esc",
                PasteRefusal::TooLarge => "Text exceeds 1 MiB",
                PasteRefusal::InvalidUtf8 => "Invalid UTF-8 text",
            };
            ("Paste refused", detail, "Esc dismiss · check draft")
        } else {
            return;
        };
        let area = frame.area();
        let width = area.width.min(36);
        let height = area.height.min(5);
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let lines = vec![
            Line::styled(title, theme::ATTENTION),
            Line::from(detail),
            Line::from(hint),
        ];
        let mut message = Paragraph::new(lines);
        if width >= 34 && height >= 5 {
            message = message.block(Block::bordered().border_style(theme::ATTENTION));
        }
        frame.render_widget(Clear, popup);
        frame.render_widget(message, popup);
    }

    fn draw_screen(&mut self, frame: &mut ratatui::Frame<'_>) {
        let area = frame.area();
        let body = Rect::new(area.x, area.y, area.width, area.height.saturating_sub(1));
        let footer = Rect::new(area.x, area.y.saturating_add(body.height), area.width, 1);
        self.hit_rects = HitRects::default();
        self.clear_recover_held_paint();
        self.clear_handoff_paint();
        self.direct_clear_composer_paint();
        self.begin_desk_update_frame();
        self.invalidate_chat_paint();
        self.transcript.frame_images.clear();
        self.transcript.frame_live = None;
        self.chat_header.clear_buttons();
        self.chat_header.tags.observe(&self.agents);
        self.composer_chrome = Default::default();
        if self.draw_fresh_review(frame, area) || self.draw_outbox_review(frame, area) {
            return;
        }
        if self.message.issues_open() && self.message_reader_visible() {
            // Issues owns the whole screen, including hints. No underlying
            // editor cursor, stale transcript hits or ordinary chat footer.
            self.discard_indicator_drag();
            self.discard_indicator_intent();
            self.draw_message(frame, area);
            self.draw_quit_confirmation(frame, area);
            return;
        }
        let notice_area = match self.focus {
            Focus::Board => self.draw_board(frame, body),
            Focus::Artifacts => {
                self.draw_artifacts(frame, body);
                // Let transient notices cover the divider, not the exact scope
                // heading or an actionable row on a phone-width terminal.
                Rect::new(
                    body.x,
                    body.y.saturating_add(1),
                    body.width,
                    body.height.saturating_sub(1),
                )
            }
            Focus::Inbox => {
                let feedback = PaneFeedback::collect(self, false, self.inbox.detail_open);
                self.draw_inbox_pane(frame, area, &feedback)
            }
            _ => self.draw_agent(frame, body),
        };
        if self.focus != Focus::Inbox {
            self.draw_shell_footer(frame, footer);
        }
        self.finish_desk_paint();
        self.draw_notice(frame, notice_area);
        // The reader replaces the other overlays, except for confirmation.
        if self.message_reader_visible() {
            self.discard_indicator_drag();
            self.discard_indicator_intent();
            self.draw_message(frame, body);
            self.draw_quit_confirmation(frame, area);
            return;
        }
        if self.help {
            self.draw_current_help(frame, area);
        }
        if self.popup.picker.is_some() {
            self.draw_picker(frame, area);
        } else if !self.help {
            self.draw_current_leader(frame, area);
        }
        let transcript = self.hit_rects.transcript_inner;
        let below_header = self.chat_header.height().unwrap_or(0).min(body.height);
        let chooser = if transcript.height >= 3 {
            transcript
        } else {
            // On a short terminal use the rows below the address; keep the
            // recipient and its workspace line visible even when the composer is tall.
            Rect::new(
                body.x,
                body.y + below_header,
                body.width,
                body.height - below_header,
            )
        };
        self.draw_chat_picker(frame, chooser);
        self.draw_chat_detail(frame, chooser);
        self.draw_remove(frame, area);
        self.draw_director_create(frame, area);
        let direct_pane = Rect::new(
            area.x,
            area.y + below_header,
            area.width,
            area.height - below_header,
        );
        self.draw_direct(frame, direct_pane);
        self.draw_quit_confirmation(frame, area);
        self.capture_chat_selection(frame);
    }

    fn draw_director_create(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(dialog) = &self.director_create else {
            return;
        };
        let original = centered_rect(92, if dialog.repo_focused { 85 } else { 45 }, area);
        let height = original.height.max(6).min(area.height);
        let modal = Rect::new(
            original.x,
            area.y + (area.height - height) / 2,
            original.width,
            height,
        );
        let block = Block::bordered()
            .title(Line::styled(" Create peer director ", theme::ACCENT))
            .border_style(theme::ACCENT);
        let inner = block.inner(modal);
        let name = board::safe_inline(&dialog.name);
        let selected = dialog.checked.len();
        let mut lines = vec![Line::from(vec![
            Span::styled("Name: ", theme::ACCENT),
            Span::styled(name, theme::OWNER),
            Span::styled(if dialog.repo_focused { "" } else { "▏" }, theme::OK),
        ])];
        if let Some((severity, issue)) = &dialog.issue {
            lines.push(form_issue(*severity, issue));
        }
        let progress = self.operation_progress().into_iter().find(|progress| {
            matches!(
                progress.owner,
                sync::ProgressOwner::Dialog(sync::ProgressDialog::DirectorCreate)
            )
        });
        if let Some(progress) = progress {
            lines.push(Line::styled(
                board::safe_inline(&progress.text),
                theme::ACCENT,
            ));
        }
        if dialog.repo_focused {
            match dialog.repos.as_ref() {
                None => lines.push(Line::styled(
                    "Checking verified repositories…",
                    theme::ACCENT,
                )),
                Some(Err(error)) => lines.push(form_issue(message::Severity::Error, error)),
                Some(Ok(repos)) if repos.is_empty() => {
                    lines.push(Line::styled(
                        "No verified repositories available.",
                        theme::MUTED,
                    ));
                }
                Some(Ok(_)) => {}
            }
        }
        if lines.len() < usize::from(inner.height) {
            let room = inner.width >= 27;
            lines.push(Line::from(vec![
                Span::styled("Enter", theme::ACCENT),
                Span::styled(if room { " creates · " } else { " · " }, theme::MUTED),
                Span::styled("Esc", theme::ACCENT),
                Span::styled(if room { " cancels" } else { " back" }, theme::MUTED),
            ]));
        }
        if lines.len() + 2 < usize::from(inner.height) {
            lines.push(Line::from(vec![
                Span::styled("Repository associations: ", theme::ACCENT),
                Span::styled(
                    if selected == 0 {
                        "none".into()
                    } else {
                        format!("{selected} selected")
                    },
                    theme::OWNER,
                ),
            ]));
            lines.push(Line::styled(
                if dialog.repo_focused {
                    "↑/↓ move · Space toggles · Tab name"
                } else {
                    "Tab chooses repositories (optional)"
                },
                theme::MUTED,
            ));
        }
        if dialog.repo_focused
            && let Some(Ok(repos)) = &dialog.repos
            && !repos.is_empty()
        {
            let legend = lines.len() as u16;
            let room = usize::from(inner.height.saturating_sub(legend));
            let start = dialog.repo_cursor.saturating_add(1).saturating_sub(room);
            if room > 0 {
                self.hit_rects.director_repos = Rect::new(
                    inner.x,
                    inner.y + legend,
                    inner.width,
                    repos.len().saturating_sub(start).min(room) as u16,
                );
            }
            for (i, repo) in repos.iter().enumerate().skip(start).take(room) {
                let mark = if dialog.checked.contains(&repo.key) {
                    "[x]"
                } else {
                    "[ ]"
                };
                let mut spans = vec![
                    Span::styled(
                        format!("{mark} "),
                        if dialog.checked.contains(&repo.key) {
                            theme::OK
                        } else {
                            theme::MUTED
                        },
                    ),
                    Span::styled(board::safe_inline(&repo.repo_root), theme::OWNER),
                ];
                if let Some(path) = &repo.workspace_path {
                    spans.push(Span::styled(
                        format!(" · {}", board::safe_inline(path)),
                        theme::MUTED,
                    ));
                }
                let line = Line::from(spans);
                lines.push(if i == dialog.repo_cursor {
                    line.style(theme::HIGHLIGHT)
                } else {
                    line
                });
            }
        }
        frame.render_widget(Clear, modal);
        frame.render_widget(Paragraph::new(lines).block(block), modal);
    }

    fn draw_agent(&mut self, frame: &mut ratatui::Frame<'_>, mut area: Rect) -> Rect {
        let Some(mut agent) = self
            .selected
            .as_ref()
            .and_then(|id| self.agents.iter().find(|a| &a.id == id))
            .cloned()
        else {
            let block = Block::bordered()
                .title(Line::styled(" Demi ", theme::ACCENT))
                .border_style(theme::MUTED);
            let mut inner = block.inner(area);
            frame.render_widget(block, area);
            let feedback = PaneFeedback::collect(self, false, false);
            let notice = feedback.draw_strip(frame, &mut inner, 0);
            frame.render_widget(
                Paragraph::new(demi_render::wrap::wrap_line(
                    Line::from(vec![
                        Span::styled("No agents yet · ", theme::MUTED),
                        Span::styled("demi agent dispatch", theme::ACCENT),
                    ]),
                    usize::from(inner.width),
                )),
                inner,
            );
            return notice;
        };
        if !self.conversation_row_current(&agent.id) {
            // A committed receipt can outrun its Row. Keep the address and
            // draft, not the previous writer's queue, usage or widgets.
            agent.usage = None;
            agent.last_settled_turn = None;
            agent.last_activity = None;
            agent.queued.clear();
            agent.widgets.clear();
            agent.extension_status.clear();
        }
        if self.project_prompt_page() {
            let feedback = PaneFeedback::collect(self, false, false);
            let notice = feedback.draw_strip(frame, &mut area, 5);
            self.draw_project_desk(frame, area, false);
            return notice;
        }
        if self.desk_is_open() {
            let nav = take_rows(&mut area, 1);
            if !nav.is_empty() {
                let line = self.desk_navigation_line(nav, &agent);
                frame.render_widget(Paragraph::new(line), nav);
            }
            let feedback = PaneFeedback::collect(self, false, false);
            let notice = feedback.draw_strip(frame, &mut area, 3);
            self.draw_project_desk(frame, area, !nav.is_empty());
            return notice;
        }
        self.configure_chat(&agent, usize::from(area.width.saturating_sub(2)));
        self.editor
            .set_viewport_width(editor::composer_content_width(area.width));
        let desired_editor_height =
            editor::composer_desired_height(&self.editor, area.width, EDITOR_MAX_CONTENT_ROWS);
        let input_visible = area.width >= 3 && area.height >= 3;
        let mut feedback = PaneFeedback::collect(self, input_visible, false);
        if input_visible {
            self.outbox_composer_hint(&mut feedback);
            self.route_import_feedback(&agent, &mut feedback);
        }

        // On a short terminal keep the address, operation text and one draft
        // row. Metadata and the workspace line use only remaining space.
        let feedback_min = feedback.pane.len().min(2) as u16;
        let viewport_min = if self.panels.active() { 3 } else { 2 };
        let editor_min = if area.height < AGENT_HEADER_MIN + EDITOR_MIN_HEIGHT + feedback_min
            && feedback.input.is_none()
            && feedback.scoped_picker.is_none()
        {
            1
        } else {
            EDITOR_MIN_HEIGHT
        };
        let essential = editor_min + feedback_min + viewport_min + u16::from(feedback.show_notice);
        let available = area.height.saturating_sub(essential);
        let wanted = self.chat_header_metadata_rows(&agent, area.width);
        let location = u16::from(
            has_header_location(&agent)
                && available >= wanted + desired_editor_height.saturating_sub(editor_min) + 3,
        );
        let rule = u16::from(available > wanted + location && area.height >= 20);
        let header_height = (wanted + location + rule).min(available).max(
            if area.height >= AGENT_HEADER_MIN + editor_min + feedback_min {
                AGENT_HEADER_MIN
            } else {
                1
            },
        );
        let header = take_rows(&mut area, header_height);
        if !header.is_empty() {
            self.draw_agent_header(frame, header, &agent);
        }
        if self.topic_read_only() {
            let notice = feedback.draw_strip(frame, &mut area, 3);
            self.draw_topic_transcript(frame, area);
            return notice;
        }
        let protected_transcript = if self.panels.active() || area.height >= 8 {
            viewport_min
        } else {
            0
        };
        let notice = feedback.draw_strip(frame, &mut area, editor_min + protected_transcript);
        let room_for_transcript = viewport_min;
        let editor_height = desired_editor_height.min(
            area.height
                .saturating_sub(room_for_transcript)
                .max(editor_min)
                .min(area.height),
        );
        let (mut above, below) = around_input(&agent);
        let budget = area
            .height
            .saturating_sub(room_for_transcript + editor_height);
        let below_height = (below.len() as u16).min((budget / 3).max(budget.min(1)));
        let above_height = (above.len() as u16).min(budget - below_height);
        let transcript_height = area.height - editor_height - above_height - below_height;
        let transcript = take_rows(&mut area, transcript_height);
        let above_area = take_rows(&mut area, above_height);
        let input = take_rows(&mut area, editor_height);
        if !self.draw_topic_transcript(frame, transcript) {
            self.draw_transcript(frame, transcript);
        }
        if above_height > 0 && self.show_recover_held_hint(&agent.id) {
            let hint = Line::styled(
                if above_area.width >= 44 {
                    format!("Held by Demi: {} · Alt+↑ recover text only", agent.held)
                } else {
                    format!("Held: {} · Alt+↑ recover text only", agent.held)
                },
                theme::ACCENT,
            );
            if hint.width() <= usize::from(above_area.width)
                && let Some(last) = above.last_mut()
            {
                *last = hint;
                self.paint_recover_held(&agent.id);
            }
        }
        let skip = above.len().saturating_sub(usize::from(above_height));
        frame.render_widget(Paragraph::new(above[skip..].to_vec()), above_area);
        frame.render_widget(Paragraph::new(below), area);
        self.draw_composer(frame, input, &agent, &feedback);
        if self.panels.active() {
            self.draw_panel(frame, input, transcript.y);
        }
        notice
    }

    fn draw_composer(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        area: Rect,
        agent: &AgentRow,
        feedback: &PaneFeedback,
    ) {
        if area.is_empty() {
            return;
        }
        self.hit_rects.input_rect = area;
        if self.topic_id().is_none() && !self.direct.live_supported {
            self.direct_paint_composer(&agent.id);
        }
        let border = self.paint_composer_editor(frame, area, false);
        let completion = if self.composer_owns_input() {
            self.draw_slash_popup(frame, area, feedback.scoped_picker.as_ref())
        } else {
            None
        };
        self.draw_composer_rule(frame, area, agent, feedback, completion, border);
    }

    /// Shared editor surface, never confers address, writer, or send authority.
    fn paint_composer_editor(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        area: Rect,
        project: bool,
    ) -> Style {
        let (editor, focus, active) = if project {
            let (editor, _) = self
                .project_repository_field_editor()
                .or_else(|| self.project_draft_editor())
                .expect("editable project draft");
            (editor, Focus::Input, self.input_owner() == InputOwner::Desk)
        } else {
            (&self.editor, self.focus, self.composer_owns_input())
        };
        let border = input_border(focus, editor);
        let cursor = editor::draw_composer(editor, area, frame.buffer_mut(), border);
        if active && let Some(cursor) = cursor {
            frame.set_cursor_position(cursor);
        }
        self.hit_rects.input_rect = area;
        border
    }

    /// Commands matching a `/prefix` draft, or paths matching an `@` query,
    /// just above the input.
    fn draw_slash_popup(
        &mut self,
        frame: &mut ratatui::Frame<'_>,
        input: Rect,
        scoped_picker: Option<&Line<'static>>,
    ) -> Option<Line<'static>> {
        let top = self.hit_rects.transcript_inner.y;
        let height = POPUP_ROWS.min(usize::from(input.y.saturating_sub(top).saturating_sub(2)));
        let project = self.project_prompt_root().is_some();
        let repository = self.project_repository_field_active();
        let mut selectable = true;
        let (title, rows, fallback) = if !project
            && self
                .popup
                .deferred_slash
                .as_ref()
                .is_some_and(|draft| self.command_draft_current(draft))
        {
            let line = Line::styled("Will run once loaded if unchanged", theme::ACCENT);
            (
                " Loading commands · Esc cancels ",
                (0, vec![line.clone()]),
                line,
            )
        } else if let Some(line) = scoped_picker {
            (
                " Picker · Esc cancels ",
                (0, vec![line.clone()]),
                line.clone(),
            )
        } else if let Some((_, query, state)) = self.at_matches() {
            let title = match &state {
                AtState::Ready(matches) if !matches.is_empty() => {
                    if repository {
                        " Paths · ↑/↓ choose · Tab inserts "
                    } else {
                        " Files · ↑/↓ choose · tab/enter insert · esc close "
                    }
                }
                _ => {
                    selectable = false;
                    if repository {
                        " Paths · Esc cancels picker "
                    } else if project && matches!(state, AtState::Loading) {
                        " Files · listing · Esc closes "
                    } else {
                        " Files · Enter as typed · esc close "
                    }
                }
            };
            let (rows, fallback) = match state {
                AtState::Loading => {
                    let text = if repository {
                        "Listing paths…"
                    } else if self.path_tab_waiting() {
                        "No path yet · listing files…"
                    } else if project {
                        "Listing files… · Esc to send as typed"
                    } else {
                        "Listing files… · Enter as typed"
                    };
                    let line = Line::styled(text, theme::ACCENT);
                    ((0, vec![line.clone()]), line)
                }
                AtState::Failed(error) => {
                    let line = form_issue(message::Severity::Error, &error);
                    ((0, vec![line.clone()]), line)
                }
                AtState::Ready(matches) if matches.is_empty() => {
                    let line = Line::raw("No matching path · Enter as typed");
                    ((0, vec![line.clone()]), line)
                }
                AtState::Ready(matches) => (
                    popup_rows(&matches, self.popup.slash_index, height, |entry| {
                        let style = if entry.is_dir() {
                            theme::ACCENT
                        } else {
                            Style::default()
                        };
                        let path = if repository {
                            // Preserve the distinguishing checkout name; the
                            // match and insertion still use the full path.
                            inbox::compact_tail(
                                &format!("{}{}", query.prefix, entry.path),
                                usize::from(input.width.saturating_sub(4)),
                            )
                        } else {
                            format!(
                                "{}{}",
                                board::safe_inline(&query.prefix),
                                board::safe_inline(&entry.path)
                            )
                        };
                        Line::styled(format!(" {path} "), style)
                    }),
                    if project {
                        Line::styled("Files hidden · resize or Esc", theme::ATTENTION)
                    } else {
                        Line::raw("Files · ↑/↓ choose")
                    },
                ),
            };
            (title, rows, fallback)
        } else {
            let mut title = " Commands · ↑/↓ choose · tab complete · enter run ";
            let (rows, fallback) = match self.slash_matches() {
                Some(matches) if matches.is_empty() => {
                    selectable = false;
                    let line = Line::raw("No matching command");
                    ((0, vec![line.clone()]), line)
                }
                Some(matches) => (
                    popup_rows(&matches, self.popup.slash_index, height, |command| {
                        let description =
                            board::safe_inline(command.description.as_deref().unwrap_or(""));
                        let name = board::safe_inline(&command.name);
                        Line::from(vec![
                            Span::styled(format!(" /{name} "), theme::ACCENT),
                            Span::styled(format!(" {description}"), theme::MUTED),
                        ])
                    }),
                    if project {
                        Line::styled("Commands hidden · type exact name", theme::ATTENTION)
                    } else {
                        Line::raw("Commands · ↑/↓ choose")
                    },
                ),
                None if !project
                    && self.editor.is_inserting()
                    && is_slash_command_prefix(&self.editor.text()) =>
                {
                    if let Some(error) = self
                        .live_composer_address()
                        .and_then(|scope| self.slash_catalog_error(scope.writer()?))
                    {
                        let compact = if !self.command_worker_open() {
                            title = " Commands unavailable · Esc closes ";
                            Line::styled("Commands unavailable", theme::ERROR)
                        } else {
                            title = " Commands · Enter retries · Esc closes ";
                            Line::styled("Error: retry ↵", theme::ERROR)
                        };
                        let line = form_issue(message::Severity::Error, error);
                        ((0, vec![line]), compact)
                    } else if !self.link.connected {
                        let line = Line::styled("Catalog needs connection", theme::MUTED);
                        ((0, vec![line.clone()]), line)
                    } else {
                        let line = Line::styled("Loading slash commands…", theme::ACCENT);
                        ((0, vec![line.clone()]), line)
                    }
                }
                None => return None,
            };
            (title, rows, fallback)
        };
        let named_title;
        let title = if matches!(
            self.live_composer_address(),
            Some(desk::DraftScope::Topic(..))
        ) {
            let topic = self.active_topic().expect("topic address");
            named_title = format!(
                " {} · {}",
                self.agent_label(&topic.director, usize::from(input.width / 3)),
                title.trim_start()
            );
            named_title.as_str()
        } else {
            title
        };
        let painted = if height > 0 {
            draw_popup(frame, input, top, title, rows)
        } else {
            None
        };
        if !project || selectable {
            self.hit_rects.slash_popup = painted;
        }
        if project && selectable && painted.is_some() {
            self.hit_rects.project_completion_choice = Some(self.popup.slash_index);
        }
        painted.is_none().then_some(fallback)
    }

    fn draw_agent_header(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect, agent: &AgentRow) {
        let lines = self.chat_header_lines(area, agent);
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn draw_transcript(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        if self.transcript.agent.is_some() && self.transcript.agent != self.selected {
            self.hit_rects.transcript_hidden = true;
            return;
        }
        // Keep a one-cell gutter on either side without spending rows on a frame.
        let mut inner = Rect::new(
            area.x.saturating_add(1),
            area.y,
            area.width.saturating_sub(2),
            area.height,
        );
        self.hit_rects.transcript_area = area;
        self.check_older_step();
        let history = if self.older_history_pending() {
            Some(Line::styled("Loading older history…", theme::ACCENT))
        } else if self.transcript.agent.is_some()
            && self.link.connected
            && matches!(self.transcript.hydration, Hydration::Loading(_))
        {
            Some(Line::styled("Refreshing transcript…", theme::MUTED))
        } else if self.transcript.history_gap {
            Some(Line::styled(
                "History gap · launch logs expired",
                theme::ATTENTION,
            ))
        } else if matches!(self.transcript.hydration, Hydration::Ready(_))
            && self.transcript.model.entries().is_empty()
            && self
                .transcript
                .agent
                .as_ref()
                .is_some_and(|id| self.conversation_generation(id) > 0)
        {
            Some(Line::styled(
                "Fresh conversation · no messages yet",
                theme::MUTED,
            ))
        } else {
            None
        };
        if let Some(history) = history {
            let strip = take_rows(&mut inner, 1);
            draw_feedback_rows(frame, strip, &[history]);
        }
        self.layout_chat_transcript(inner);
        self.hit_rects.transcript_inner = inner;
        let height = usize::from(inner.height);
        if self.transcript.kitty.is_some() && self.input_owner() == InputOwner::Pane {
            self.transcript.frame_images = self.transcript.view.visible_images(height);
            self.transcript.frame_live = Some(self.transcript.view.image_ids());
        }
        let mut visible = self.transcript.view.visible(height);
        if let Some(heading) = self.pending_heading().and_then(|row| visible.get_mut(row)) {
            heading.style = heading.style.not_reversed().underlined();
        }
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
        if self.tty.direct() {
            self.transcript.frame_links.capture(
                frame.buffer_mut(),
                inner,
                self.transcript.view.visible_web_links(height),
            );
        }
        if let Some((_, outcome)) = self.copied_until {
            let (message, style) = match outcome {
                copy::CopyOutcome::Confirmed => (COPY_TOAST, Style::new().green().bold()),
                copy::CopyOutcome::Sent => (copy::SENT, theme::FOOTER_BADGE),
            };
            let width = message.width() as u16;
            if inner.height == 0 || inner.width < width {
                return;
            }
            let toast = Rect::new(inner.right() - width, inner.y, width, 1);
            frame.render_widget(Clear, toast);
            frame.render_widget(Paragraph::new(message).style(style), toast);
        }
    }

    fn layout_chat_transcript(&mut self, inner: Rect) {
        let view = &mut self.transcript.view;
        view.graphics = self.transcript.kitty;
        let was_at_bottom = self.transcript.restore_follow_bottom.take().unwrap_or(
            self.transcript.older_step.is_none() && view.scroll == self.transcript.previous_max,
        );
        let width = usize::from(inner.width);
        // A resize must not move the logical anchor just because earlier
        // rows wrap differently at the new width.
        let anchor = self.transcript.restore_anchor.take().or_else(|| {
            (view.layout_width() != Some(width))
                .then(|| view.scroll_anchor())
                .flatten()
        });
        view.prepare(width);
        let max_scroll = view.max_scroll(usize::from(inner.height));
        // Navigation may leave blank rows below a short final reply. That is
        // not the live tail. Keep its heading even when it coincides with it.
        if let Some(row) = view.focused_row().filter(|_| view.align_heading) {
            view.scroll = row;
        } else if was_at_bottom {
            view.scroll = max_scroll;
        } else {
            let padded = view.scroll > self.transcript.previous_max;
            if let Some(anchor) = anchor {
                view.restore_anchor(anchor);
            }
            // A manual upward step out of trailing space must move one step,
            // not snap backwards by an entire viewport.
            let limit = if padded {
                view.max_scroll(1)
            } else {
                max_scroll
            };
            view.scroll = view.scroll.min(limit);
        }
        self.transcript.previous_max = max_scroll;
    }

    fn draw_picker(&mut self, frame: &mut ratatui::Frame<'_>, area: Rect) {
        let Some(picker) = &self.popup.picker else {
            return;
        };
        let project = matches!(picker.target, PickerTarget::NewProject { .. });
        let count = picker.options.len();
        let width = usize::from(area.width.saturating_sub(2));
        // A clipped list label may collide with another full provider/id.
        // Review the exact value and source before accepting Enter.
        let preview = picker
            .options
            .get(picker.index)
            .filter(|option| {
                project
                    && picker.kind == PickerKind::Model
                    && width > 0
                    && !option.value.is_empty()
                    && option.value.width()
                        + option.detail.as_deref().map_or(0, UnicodeWidthStr::width)
                        + 4
                        > width
            })
            .map(|option| {
                (
                    demi_render::wrap::wrap_line(
                        Line::from(surface::literal(&option.value, theme::OWNER)),
                        width,
                    ),
                    option.detail.as_deref().unwrap_or("Not verified"),
                )
            });
        let modal = if project {
            // The unborn chat uses the same full-width approach as command
            // completion. Clear whole rows, including their old labels.
            let wanted =
                4 + count.max(1) + preview.as_ref().map_or(0, |(lines, _)| lines.len() + 1);
            let top_fence = area.y.saturating_add(3);
            let mut anchor = self.hit_rects.input_rect.y;
            // At phone height a large existing draft needn't make an exact
            // long ID unselectable. Allow the review to cover its editor.
            if preview.as_ref().is_some_and(|(lines, _)| {
                lines.len() + 6 > usize::from(anchor.saturating_sub(top_fence))
            }) {
                anchor = area.bottom().saturating_sub(1);
            }
            let above_input = anchor.saturating_sub(top_fence);
            if above_input >= 4 {
                let height = wanted.min(above_input.into()) as u16;
                Rect::new(area.x, anchor - height, area.width, height)
            } else {
                let height = wanted.min(area.height.into()) as u16;
                Rect::new(
                    area.x,
                    area.y + (area.height - height) / 2,
                    area.width,
                    height,
                )
            }
        } else {
            let original = centered_rect(PICKER_WIDTH_PERCENT, PICKER_HEIGHT_PERCENT, area);
            let height = original.height.max(4).min(area.height);
            Rect::new(
                original.x,
                area.y + (area.height - height) / 2,
                original.width,
                height,
            )
        };
        frame.render_widget(Clear, modal);
        let title: String = match picker.kind {
            PickerKind::Model if project => " Choose launch model · hints ".into(),
            PickerKind::Thinking if project => " Choose launch thinking · request ".into(),
            PickerKind::Model => " Choose model ".into(),
            PickerKind::Thinking => " Choose thinking level ".into(),
        };
        let title = if let (Some(topic), PickerTarget::Chat { agent, .. }) =
            (self.active_topic(), &picker.target)
            && &topic.director == agent
        {
            format!(
                " {} · {}",
                self.agent_label(agent, width / 3),
                title.trim_start()
            )
        } else {
            title
        };
        let block = Block::default()
            .title(Line::styled(title, theme::ACCENT))
            .borders(Borders::ALL)
            .border_style(theme::ACCENT);
        let mut inner = block.inner(modal);
        frame.render_widget(block, modal);
        if inner.is_empty() {
            return;
        }
        if inner.height >= 2 {
            let guidance = if picker.query.is_empty() {
                let hint = match (project, picker.kind) {
                    (true, PickerKind::Model) => "Search or enter provider/id",
                    (true, PickerKind::Thinking) => "Type to filter · Pi may adjust level",
                    _ => "Type to filter",
                };
                Line::styled(hint, theme::MUTED)
            } else {
                Line::from(vec![
                    Span::styled("Search: ", theme::ACCENT),
                    Span::styled(
                        inbox::compact_tail(
                            &picker.query,
                            usize::from(inner.width).saturating_sub(8),
                        ),
                        theme::OWNER,
                    ),
                ])
            };
            frame.render_widget(Paragraph::new(guidance), take_rows(&mut inner, 1));
        }
        if inner.height >= 2 {
            inner.height -= 1;
            let footer = Rect::new(inner.x, inner.bottom(), inner.width, 1);
            let mut keys = if count == 0 {
                vec![
                    Span::styled("Backspace", theme::ACCENT),
                    Span::styled(" edit · ", theme::MUTED),
                ]
            } else {
                vec![
                    Span::styled("↑↓", theme::ACCENT),
                    Span::styled(" move · ", theme::MUTED),
                    Span::styled(if project { "Enter/tap" } else { "Enter" }, theme::ACCENT),
                    Span::styled(
                        if inner.width >= 34 {
                            " choose · "
                        } else {
                            " · "
                        },
                        theme::MUTED,
                    ),
                ]
            };
            keys.extend([
                Span::styled("Esc", theme::ACCENT),
                Span::styled(" back", theme::MUTED),
            ]);
            frame.render_widget(Paragraph::new(Line::from(keys)), footer);
        }
        if count == 0 {
            let issue = match picker.kind {
                PickerKind::Model if picker.all_options.is_empty() => "No Pi scoped models",
                PickerKind::Model => "No matching models",
                PickerKind::Thinking => "No matching levels",
            };
            frame.render_widget(Paragraph::new(Line::styled(issue, theme::MUTED)), inner);
            return;
        }
        let mut exact_choice_visible = true;
        if let Some((exact, provenance)) = preview {
            let room = inner.height.saturating_sub(2);
            let lines = exact.len().min(usize::from(room));
            exact_choice_visible = lines == exact.len() && inner.height >= 3;
            if lines > 0 {
                frame.render_widget(
                    Paragraph::new(exact.into_iter().take(lines).collect::<Vec<_>>()),
                    take_rows(&mut inner, lines as u16),
                );
            }
            if inner.height >= 2 {
                let source = if exact_choice_visible {
                    provenance
                } else {
                    "Resize to review full ID"
                };
                surface::draw_row(
                    frame,
                    take_rows(&mut inner, 1),
                    Line::from(surface::literal(source, theme::ATTENTION)),
                );
            }
        }
        self.hit_rects.picker = modal;
        let visible = inner.height as usize;
        let start = picker
            .index
            .saturating_sub(visible / 2)
            .min(count.saturating_sub(visible));
        let mut rows = inner;
        rows.height = rows.height.min(count.saturating_sub(start) as u16);
        self.hit_rects.picker_rows = Some((rows, start));
        if project && exact_choice_visible {
            self.hit_rects.project_picker_choice = Some(picker.index);
        }
        let lines = (start..count.min(start.saturating_add(visible)))
            .map(|index| {
                let option = &picker.options[index];
                let label = board::safe_inline(if option.value.is_empty() {
                    &option.name
                } else {
                    &option.value
                });
                let detail = board::safe_inline(option.detail.as_deref().unwrap_or_default());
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
                if index == picker.index && !project {
                    Line::from(format!("{marker} {label}  {detail}")).style(style)
                } else {
                    Line::from(vec![
                        Span::styled(format!("{marker} "), theme::ACCENT),
                        Span::styled(label, theme::OWNER),
                        Span::styled(format!("  {detail}"), theme::MUTED),
                    ])
                    .style(style)
                }
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(Text::from(lines)), inner);
    }
}

impl PickerKind {
    fn query_from_draft(self, text: &str) -> Option<String> {
        let text::ComposerText::Slash(name, arguments) = text::classify_input(text) else {
            return None;
        };
        let command = match self {
            Self::Model => "model",
            Self::Thinking => "thinking",
        };
        (name == command).then(|| arguments.chars().filter(|ch| !ch.is_control()).collect())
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
    let constraints = |size| {
        let margin = Constraint::Percentage((100 - size) / 2);
        [margin, Constraint::Percentage(size), margin]
    };
    let [_, row, _] = Layout::vertical(constraints(height)).areas(area);
    let [_, center, _] = Layout::horizontal(constraints(width)).areas(row);
    center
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

/// Native/legacy rows can be eligible for Alt+↑ too. A preview is not
/// a receipt: only the adapter can confirm which text to give back.
fn may_dequeue(queued: &QueuedMessage) -> bool {
    matches!(queued.origin, None | Some(Origin::Human))
}

fn show_owner_queue_hint(queued: &QueuedMessage) -> bool {
    queued.origin == Some(Origin::Human)
        && !demi_protocol::envelope::has_external_review_header(&queued.text)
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
    // Keep provisional/native text visible without promising it is the
    // owner's. Other agents' and Demi's messages fold into counts.
    for queued in agent.queued.iter().filter(|q| may_dequeue(q)) {
        let kind = if queued.follow_up {
            "Follow-up"
        } else {
            "Steering"
        };
        let text = plain_text(queued.text.lines().next().unwrap_or_default());
        let sender = if queued.origin.is_none() {
            " (sender unknown)"
        } else {
            ""
        };
        above.push(Line::styled(
            format!("{kind}{sender}: {text}"),
            theme::MUTED,
        ));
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
    if agent.queued.iter().any(show_owner_queue_hint) {
        above.push(Line::styled(
            "↳ alt+↑ to edit your queued messages",
            theme::MUTED,
        ));
    }
    // Durable unsent messages, not yet in Pi's own queue.
    if agent.held > 0 {
        above.push(Line::styled(
            format!("Held by Demi: {} unsent", agent.held),
            theme::MUTED,
        ));
    }
    // The remaining extension statuses come first so a tall lower widget
    // can't push them out. MCP moved to the global footer.
    let status: Vec<_> = agent
        .extension_status
        .iter()
        .filter(|(key, _)| key.as_str() != MCP_STATUS_KEY)
        .map(|(_, text)| plain_text(text))
        .collect();
    let mut below = Vec::new();
    if !status.is_empty() {
        below.push(Line::styled(status.join(" · "), theme::MUTED));
    }
    below.extend(widget_lines(WidgetPlacement::BelowEditor));
    (above, below)
}

#[cfg(test)]
mod modal_tests;
#[cfg(test)]
#[path = "regressions.rs"]
mod regressions;
#[cfg(test)]
mod shell_tests;
#[cfg(any(test, feature = "integration-test-support"))]
pub(crate) mod test_support;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::Completion;
    use serde_json::Value;
    use serde_json::json;

    fn request(body: Value) -> InteractionRequest {
        serde_json::from_value(json!({
            "id":"req-1", "agentId":"agent-1", "createdAt": 1,
            "nativeId":"native-1", "body": body
        }))
        .unwrap()
    }

    #[test]
    fn external_review_queue_preview_retains_recall_without_the_owner_hint() {
        let input =
            demi_protocol::envelope::format_external_review(&"x".repeat(64), i64::MAX, "{}");
        let queued = QueuedMessage {
            text: input.lines().next().unwrap().chars().take(240).collect(),
            follow_up: true,
            origin: Some(Origin::Human),
        };
        assert!(may_dequeue(&queued));
        assert!(!show_owner_queue_hint(&queued));
        for text in [
            "ordinary owner message",
            "External artifact review for example",
        ] {
            let owner = QueuedMessage {
                text: text.into(),
                ..queued.clone()
            };
            assert!(may_dequeue(&owner));
            assert!(show_owner_queue_hint(&owner));
        }
    }

    #[test]
    fn native_navigation_distinguishes_kinds_timestamps_and_exact_opaque_payloads() {
        let entry = |at, update| TranscriptEntry {
            at: Timestamp(at),
            update: serde_json::from_value(update).unwrap(),
        };
        let keyed = |kind| {
            entry(
                1,
                json!({"sessionUpdate": kind, "messageId":"shared", "content":{
                    "type":"text", "text":"body"
                }}),
            )
        };
        let opaque = |metadata| {
            entry(
                1,
                json!({"sessionUpdate":"agent_message_chunk", "content":{
                "type":"text", "text":"body"
            }, "_meta":{"test": metadata}}),
            )
        };
        let user = keyed("user_message_chunk");
        let mut at_two = user.clone();
        at_two.at = Timestamp(2);
        let entries = [
            user.clone(),
            keyed("agent_message_chunk"),
            keyed("agent_thought_chunk"),
            entry(
                1,
                json!({"sessionUpdate":"tool_call", "toolCallId":"shared", "title":"body"}),
            ),
            entry(
                1,
                json!({"sessionUpdate":"tool_call_update", "toolCallId":"shared"}),
            ),
            entry(
                1,
                json!({"sessionUpdate":"compaction_update", "compactionId":"shared", "status":"completed"}),
            ),
            opaque(1),
            opaque(2),
            at_two,
            opaque(1),
            user,
        ];
        let keys: HashSet<_> = transcript_item_keys(&entries).collect();
        assert_eq!(keys.len(), entries.len());
        assert_eq!(
            transcript_item_keys(&entries)
                .map(|key| key.occurrence)
                .collect::<Vec<_>>(),
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1],
        );
    }

    #[test]
    fn transcript_context_restores_a_changed_duplicate_and_keeps_block_keys_separate() {
        use demi_protocol::acp::{
            Content, ContentBlock, ContentChunk, Notice, NoticeSeverity, TextContent, ToolCall,
            ToolCallContent,
        };

        let tool = |body| TranscriptEntry {
            at: Timestamp(1),
            update: SessionUpdate::ToolCall(ToolCall::new("shared", "tool").content(vec![
                ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new(body)))),
            ])),
        };
        let thought = |body| TranscriptEntry {
            at: Timestamp(1),
            update: SessionUpdate::AgentThoughtChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new(body),
            ))),
        };
        let notice = |at, title| TranscriptEntry {
            at: Timestamp(at),
            update: SessionUpdate::Notice(Notice::new(NoticeSeverity::Info, title)),
        };
        let block = ChatBlockKey {
            kind: ChatBlockKind::Settlement,
            id: "settlement".into(),
        };
        let entries = [
            tool("first"),
            tool("first line\nsecond line"),
            thought("old"),
            notice(2, "excerpt"),
        ];
        let mut view = TranscriptView::from_entries(&entries);
        view.expanded.extend([1, 2, 3]);
        view.focused = Some(1);
        view.prepare(80);
        view.scroll = view.item_start(1).unwrap() + 1;
        let previous_max = view.scroll + 1;
        assert_eq!(view.scroll_anchor().unwrap().parts(), (1, 1));
        let saved = TranscriptContext::capture(
            &view,
            &entries,
            &HashMap::from([(3, block.clone())]),
            previous_max,
        );
        assert!(
            !saved.waits_for_index(),
            "an expanded settlement alone doesn't defer restore"
        );

        let refreshed = [
            notice(0, "older"),
            entries[0].clone(),
            tool("changed\noutput"),
            thought("new"),
            notice(3, "updated excerpt"),
        ];
        let (follow, anchor) = saved.restore(&mut view, &refreshed, &HashMap::from([(4, block)]));
        assert!(!follow);
        assert_eq!(anchor.unwrap().parts(), (2, 1));
        assert_eq!(view.focused, Some(2));
        assert_eq!(view.expanded, HashSet::from([2, 4]));
    }

    #[test]
    fn disconnected_completions_preserve_exact_error_messages() {
        let mut app = App {
            transcript: TranscriptState {
                agent: Some("agent".into()),
                ..TranscriptState::default()
            },
            link: LinkState {
                connected: true,
                state: Link::Up,
                ..LinkState::default()
            },
            ..App::default()
        };
        app.complete(Completion::Snapshot(Err("snapshot unavailable".into())));
        assert_eq!(
            app.link.problem.as_deref(),
            Some("Disconnected: snapshot unavailable; reconnecting…")
        );
        assert!(!app.link.connected);
        assert!(matches!(app.link.state, Link::Down(_)));
    }

    #[test]
    fn disconnected_feed_preserves_exact_error_and_no_error_messages() {
        let (tx, feed) = std::sync::mpsc::sync_channel(1);
        tx.send(Feed::Closed("stream closed".into())).unwrap();
        let mut app = App {
            link: LinkState {
                feed: Some(feed),
                connected: true,
                state: Link::Up,
                ..LinkState::default()
            },
            ..App::default()
        };
        app.drain_feed();
        assert_eq!(
            app.link.problem.as_deref(),
            Some("Disconnected: stream closed; reconnecting…")
        );
        assert!(!app.link.connected);
        assert!(app.link.feed.is_none());
        assert!(matches!(app.link.state, Link::Down(_)));
    }

    #[test]
    fn empty_thinking_cycle_reports_status() {
        let mut app = test_support::app();
        for ch in [' ', 'c', 't'] {
            app.key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char(ch),
                crossterm::event::KeyModifiers::NONE,
            ));
        }
        assert!(matches!(
            app.pending.take(),
            Some(Work::Models { cycle: true, .. })
        ));
        let models: ModelsResult = serde_json::from_value(json!({
            "models": [], "thinkingLevels": [], "thinking": null
        }))
        .unwrap();
        app.command_lane = sync::CommandLane::Owner;
        app.complete(Completion::Models {
            id: "agent-a".into(),
            kind: PickerKind::Thinking,
            revision: None,
            cycle: true,
            result: Ok(models),
        });
        assert!(!app.mutation_pending());
        assert_eq!(app.notice_text(), "No thinking levels are available");
        assert!(app.pending.is_none());
        assert!(app.popup.picker.is_none());
    }

    fn defer_slash(app: &mut App, id: &AgentId, text: &str, revision: u64) {
        app.selected = Some(id.clone());
        app.sync_editor_agent();
        app.editor.set_text(text);
        app.editor_revision = revision;
        app.submit_input(Submission::new(
            id.clone(),
            text.to_owned(),
            SendMode::Auto,
            revision,
        ));
    }

    #[test]
    fn failed_editor_handoff_cancels_copy_waiting_for_its_catalog() {
        let mut app = App::default();
        let id = AgentId::from("agent");
        defer_slash(&mut app, &id, "/copy", 1);
        assert!(app.popup.deferred_slash.is_some());
        app.external_editor = |_, _| Err("Editor exited".into());
        app.edit_externally(ExternalEditorTarget::Input);
        app.complete(Completion::Commands {
            id,
            result: Ok(serde_json::from_value(json!([
                {"name":"copy","source":"builtin","action":"copy"}
            ]))
            .unwrap()),
        });
        assert!(app.pending.is_none());
        assert_eq!(app.editor.text(), "/copy");
    }

    #[test]
    fn delayed_slash_catalog_does_not_run_after_agent_switch() {
        let mut app = App::default();
        let source = AgentId::from("source");
        let selected = AgentId::from("selected");
        defer_slash(&mut app, &source, "/custom", 1);
        assert!(app.popup.deferred_slash.is_some());
        app.selected = Some(selected.clone());

        app.complete(Completion::Commands {
            id: source.clone(),
            result: Ok(Vec::new()),
        });

        assert_eq!(app.selected.as_ref(), Some(&selected));
        assert_eq!(app.editor_agent.as_ref(), Some(&selected));
        assert_eq!(app.editor.text(), "");
        assert_eq!(
            app.drafts
                .get(&source)
                .map(|draft| draft.editor.text())
                .as_deref(),
            Some("/custom")
        );
        assert!(app.popup.deferred_slash.is_none() && app.pending.is_none());
        assert!(app.notice_text().is_empty());
    }

    #[test]
    fn delayed_slash_catalog_keeps_edited_draft_without_submitting_it() {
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
        assert!(app.notice_text().is_empty());
        assert!(app.popup.deferred_slash.is_none() && app.pending.is_none());
    }

    #[test]
    fn delayed_slash_catalog_does_not_replace_a_later_status() {
        let mut app = App::default();
        let id = AgentId::from("agent");
        defer_slash(&mut app, &id, "/custom", 1);
        app.editor.set_text("edited");
        app.editor_revision = 2;
        app.notice(message::Severity::Info, "Parked worker");

        app.complete(Completion::Commands {
            id,
            result: Ok(Vec::new()),
        });

        assert_eq!(app.editor.text(), "edited");
        assert_eq!(app.notice_text(), "Parked worker");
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
    fn inbox_row_permission_message_preserves_title_and_fallback_behavior() {
        for (title, expected) in [
            (json!("bash"), "Allow bash?"),
            (json!(17), "Allow tool operation?"),
        ] {
            let req = request(json!({"kind":"permission","request":{
                "sessionId":"s", "toolCall":{"toolCallId":"t","title":title}, "options":[]
            }}));
            assert_eq!(request_message(&req), expected);
        }
    }

    #[test]
    fn inbox_row_elicitation_message_preserves_text_and_empty_message() {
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
