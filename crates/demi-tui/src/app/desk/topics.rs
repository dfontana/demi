//! Topic text is addressed to the same director, using durable daemon topic
//! IDs. The editor, undo, caret and stash have an exact independent scope.
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseButton::Left, MouseEventKind};
use demi_protocol::daemon::{Disposition, SendMode};
use demi_protocol::ids::{AgentId, RequestId};
pub(in crate::app) use demi_protocol::topics::TopicId;
use demi_protocol::topics::{
    MAX_TOPIC_HISTORY, MAX_TOPIC_TEXT_BYTES, MAX_TOPIC_TITLE_BYTES, ProjectTopic,
    TopicCreateParams, TopicExchange, TopicHistoryPage, TopicHistoryParams, TopicScope,
    TopicSendState,
};
use demi_render::{theme, wrap::wrap_selectable};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::{App, Focus, Page, Row, RowId, safe_inline};
use crate::app::host::{DeskRead, DeskWrite};
use crate::app::message::Severity;
use crate::app::{
    AgentDraft, ExternalEditorTarget, Link, OperationError, OperationResult, Submission, take_rows,
};
use crate::editor::{self, Editor, Outcome, StashedPrompt, SubmitKind};
use crate::worker::{Work, Worker};

const TOPIC_WINDOW: usize = MAX_TOPIC_HISTORY * 8;

fn topic_tag(id: &TopicId) -> String {
    // Presentation only. Every route carries the entire typed ID.
    safe_inline(id.0.get(id.0.len().saturating_sub(8)..).unwrap_or(&id.0))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum DraftScope {
    Chat(AgentId),
    Topic(TopicScope, TopicId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct ActiveTopic {
    pub(in crate::app) director: AgentId,
    pub(in crate::app) lead: AgentId,
    pub(in crate::app) id: TopicId,
    pub(in crate::app) subject: String,
}

impl ActiveTopic {
    fn scope(&self) -> TopicScope {
        TopicScope {
            director_id: self.director.clone(),
            lead_id: self.lead.clone(),
        }
    }
}

#[derive(Default)]
struct History {
    // Newest first. Older pages stay in this same scope, never mixed with
    // General or another topic. An explicit top-page refresh replaces a stale window.
    exchanges: Vec<TopicExchange>,
    before: Option<String>,
    error: Option<String>,
    ready: bool,
    viewport: TopicViewport,
    rect: Rect,
    decision: Option<(RequestId, Rect)>,
    pressed_decision: Option<(RequestId, Rect)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExchangeSection {
    OwnerHeading,
    OwnerText,
    ReplyHeading,
    ReplyText,
    Spacer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TopicRowSource {
    Status(&'static str),
    Exchange(Arc<str>, ExchangeSection),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TopicAnchor {
    source: TopicRowSource,
    // Byte offset in the display-safe source for this section, including
    // original newlines but excluding generated hanging indent and wraps.
    offset: usize,
}

#[derive(Default)]
struct TopicViewport {
    // None follows the tail. Do not replace this anchor with a new physical
    // row start on redraw: repeated narrower/wider wraps would drift.
    anchor: Option<TopicAnchor>,
    rows: Vec<TopicAnchor>,
    top: usize,
    shown: usize,
}

impl TopicViewport {
    fn tail(&self) -> usize {
        self.rows.len().saturating_sub(self.shown)
    }

    fn follow(&mut self) {
        self.anchor = None;
        self.top = self.tail();
    }

    fn scroll(&mut self, delta: isize) -> bool {
        if self.rows.is_empty() || delta == 0 {
            return false;
        }
        let top = self.top.saturating_add_signed(delta);
        if delta > 0 && top >= self.tail() {
            let was_reading = self.anchor.is_some();
            self.follow();
            return was_reading;
        }
        self.top = top;
        self.anchor = Some(self.rows[top].clone());
        false
    }

    fn position(&mut self, rows: Vec<TopicAnchor>, shown: usize) -> usize {
        self.rows = rows;
        self.shown = shown;
        self.top = match &self.anchor {
            None => self.tail(),
            Some(anchor) => self
                .rows
                .iter()
                .rposition(|row| row.source == anchor.source && row.offset <= anchor.offset)
                .unwrap_or_else(|| {
                    // A transient status row (e.g. Offline) can disappear.
                    // Fall back to the oldest loaded row, not auto-follow.
                    self.anchor = self.rows.first().cloned();
                    0
                }),
        };
        self.top
    }
}

impl History {
    fn merge_latest(&mut self, page: TopicHistoryPage) {
        if self.viewport.anchor.is_none() || self.exchanges.is_empty() {
            self.exchanges = page.exchanges;
            self.before = page.older_before;
            return;
        }

        let mut latest = page.exchanges;
        let ids = latest
            .iter()
            .map(|exchange| exchange.operation_id.clone())
            .collect::<BTreeSet<_>>();
        let older = |exchange: &&TopicExchange| !ids.contains(&exchange.operation_id);
        let room = TOPIC_WINDOW.saturating_sub(latest.len());
        let mut dropped = self.exchanges.iter().filter(older).skip(room);
        let truncated = dropped.clone().next().is_some();
        let loses_anchor = matches!(
            self.viewport.anchor.as_ref().map(|anchor| &anchor.source),
            Some(TopicRowSource::Exchange(id, _))
                if dropped.any(|row| row.operation_id == id.as_ref())
        );
        if loses_anchor
            || self
                .exchanges
                .iter()
                .all(|row| !ids.contains(&row.operation_id))
        {
            // Keep the reading window when a refresh would evict the pinned
            // operation or leave a gap between pages. Jumping to latest reads
            // the new window; any overlapping operations can still update.
            for fresh in latest {
                if let Some(cached) = self
                    .exchanges
                    .iter_mut()
                    .find(|cached| cached.operation_id == fresh.operation_id)
                {
                    *cached = fresh;
                }
            }
            return;
        }
        latest.extend(
            std::mem::take(&mut self.exchanges)
                .into_iter()
                .filter(|row| !ids.contains(&row.operation_id))
                .take(room),
        );
        if truncated {
            self.before = latest.last().map(|row| row.operation_id.clone());
        }
        self.exchanges = latest;
    }
}

fn wrap_topic_section(
    rows: &mut Vec<(Line<'static>, TopicAnchor)>,
    source: TopicRowSource,
    text: &str,
    style: ratatui::style::Style,
    width: usize,
) {
    let mut offset = 0;
    for line in text.split('\n') {
        for (line, copy) in wrap_selectable(Line::styled(safe_inline(line), style), width) {
            let start = offset;
            // With tabs/control characters escaped before wrapping, CopyRow's
            // bytes partition the sanitized section at grapheme boundaries.
            offset += copy.text.len() + usize::from(copy.newline);
            rows.push((
                line,
                TopicAnchor {
                    source: source.clone(),
                    offset: start,
                },
            ));
        }
    }
}

#[derive(Default)]
pub(super) struct Topics {
    active: Option<ActiveTopic>,
    bound: Option<TopicId>,
    drafts: HashMap<TopicId, AgentDraft>,
    stashes: HashMap<TopicId, StashedPrompt>,
    list_due: VecDeque<TopicScope>,
    history_due: VecDeque<TopicHistoryParams>,
    lists: HashMap<TopicScope, Result<Vec<ProjectTopic>, String>>,
    history: HashMap<TopicId, History>,
    subject: Editor,
    subject_visit: u64,
    create_pending: Option<(TopicCreateParams, u64)>,
    // Block duplicate sends when their effects are unknown; a missing
    // journal row is not proof that an operation never arrived.
    unconfirmed: HashMap<TopicId, Vec<(String, u64)>>,
}

impl App {
    pub(in crate::app) fn exit_topic_drafts(&self) -> Vec<(String, String)> {
        let state = &self.desk.topics;
        let label = |id: &TopicId| {
            state
                .lists
                .values()
                .filter_map(|list| list.as_ref().ok())
                .flatten()
                .find(|topic| &topic.id == id)
                .map(|topic| {
                    format!(
                        "{}/{}",
                        self.agent_label(&topic.scope.director_id, 12),
                        demi_render::wrap::truncate(Line::raw(safe_inline(&topic.title)), 18)
                    )
                })
                .unwrap_or_else(|| format!("Topic {}", topic_tag(id)))
        };
        let mut work: Vec<_> = state
            .drafts
            .iter()
            .filter(|(id, draft)| {
                state.bound.as_ref() != Some(id) && !draft.editor.text().is_empty()
            })
            .map(|(id, _)| {
                (
                    format!("topic draft:{}", id.0),
                    format!("{} · draft", label(id)),
                )
            })
            .collect();
        if let Some(id) = &state.bound
            && !self.editor.text().is_empty()
        {
            work.push((
                format!("topic draft:{}", id.0),
                format!("{} · draft", label(id)),
            ));
        }
        work.extend(state.stashes.keys().map(|id| {
            (
                format!("topic stash:{}", id.0),
                format!("{} · stash", label(id)),
            )
        }));
        if !state.subject.text().is_empty() {
            work.push(("new topic subject".into(), "Unsent topic title".into()));
        }
        work
    }

    pub(in crate::app) fn active_topic(&self) -> Option<&ActiveTopic> {
        let topic = self.desk.topics.active.as_ref()?;
        (self.selected.as_ref() == Some(&topic.director)
            && self.desk_verified_lead(&topic.director, &topic.lead))
        .then_some(topic)
    }

    pub(in crate::app) fn topic_id(&self) -> Option<&TopicId> {
        self.active_topic().map(|topic| &topic.id)
    }

    pub(in crate::app) fn current_prompt_scope(&self) -> Option<DraftScope> {
        let agent = self.editor_agent.as_ref()?;
        self.active_topic()
            .filter(|topic| self.desk.topics.bound.as_ref() == Some(&topic.id))
            .map(|topic| DraftScope::Topic(topic.scope(), topic.id.clone()))
            .or_else(|| {
                self.desk
                    .topics
                    .bound
                    .is_none()
                    .then(|| DraftScope::Chat(agent.clone()))
            })
    }

    pub(in crate::app) fn current_prompt_stash(&self) -> Option<&StashedPrompt> {
        match self.current_prompt_scope()? {
            DraftScope::Chat(id) => self.prompt_stashes.get(&id),
            DraftScope::Topic(_, id) => self.desk.topics.stashes.get(&id),
        }
    }

    pub(in crate::app) fn has_current_stash(&self) -> bool {
        self.current_prompt_stash().is_some()
    }

    pub(in crate::app) fn current_prompt_scope_label(&self) -> Option<String> {
        match self.current_prompt_scope()? {
            DraftScope::Chat(id) if self.director_root_for(&id).as_ref() == Some(&id) => {
                Some(format!("{} / General", self.agent_name(&id)))
            }
            DraftScope::Chat(id) => Some(self.agent_name(&id)),
            DraftScope::Topic(scope, _) => Some(format!(
                "{} / {} · {}",
                self.desk_agent_label(&scope.director_id, 24),
                self.active_topic()?.subject,
                topic_tag(&self.active_topic()?.id)
            )),
        }
    }

    pub(in crate::app) fn current_topic_composer_title(&self) -> Option<String> {
        let topic = self.active_topic()?;
        Some(format!(
            " To {} · {} ",
            self.agent_name(&topic.director),
            topic.subject
        ))
    }

    pub(in crate::app) fn current_topic_send_unconfirmed(&self) -> Option<&str> {
        self.bound_topic()
            .and_then(|id| self.desk.topics.unconfirmed.get(id))
            .and_then(|rows| {
                rows.iter()
                    .find(|(_, revision)| *revision == self.editor_revision)
            })
            .map(|(operation, _)| operation.as_str())
    }

    pub(in crate::app) fn stash_current_prompt(&mut self) {
        use std::collections::hash_map::Entry;
        if self.current_draft_send_pending() {
            self.notice(
                Severity::Info,
                "Check this exact draft’s send outcome before stashing",
            );
            return;
        }
        let Some(scope) = self.current_prompt_scope() else {
            return;
        };
        fn toggle<K>(
            slot: Entry<'_, K, StashedPrompt>,
            editor: &mut Editor,
        ) -> Result<(), (Severity, &'static str)> {
            match slot {
                Entry::Occupied(slot) if editor.text().is_empty() => {
                    editor.restore_prompt(slot.remove())
                }
                Entry::Occupied(_) => {
                    return Err((
                        Severity::Warning,
                        "Empty the editor to restore the stash; both drafts kept",
                    ));
                }
                Entry::Vacant(slot) => {
                    let prompt = editor
                        .stash_prompt()
                        .ok_or((Severity::Info, "Nothing to stash"))?;
                    slot.insert(prompt);
                }
            }
            Ok(())
        }
        let result = match scope {
            DraftScope::Chat(id) => toggle(self.prompt_stashes.entry(id), &mut self.editor),
            DraftScope::Topic(_, id) => {
                toggle(self.desk.topics.stashes.entry(id), &mut self.editor)
            }
        };
        if let Err((severity, message)) = result {
            self.notice(severity, message);
            return;
        }
        self.editor_revision += 1;
        self.history_pos = None;
        self.reset_popup_choice();
        self.dirty = true;
    }

    pub(super) fn clear_active_topic(&mut self) {
        if let Some(topic) = self.desk.topics.active.take()
            && let Some(history) = self.desk.topics.history.get_mut(&topic.id)
        {
            // Cache the logical anchor, not every wrapped row of a closed topic.
            history.viewport.rows = Vec::new();
            history.viewport.top = 0;
            history.viewport.shown = 0;
            history.rect = Rect::default();
            history.decision = None;
            history.pressed_decision = None;
        }
    }

    pub(in crate::app) fn bound_topic(&self) -> Option<&TopicId> {
        self.desk.topics.bound.as_ref()
    }

    /// Retarget the existing editor, not the actual Pi writer. The caller
    /// stashes the ordinary editor separately and performs shared teardown.
    pub(in crate::app) fn store_bound_topic_draft(&mut self) -> bool {
        let Some(id) = self.desk.topics.bound.take() else {
            return false;
        };
        self.desk.topics.drafts.insert(
            id,
            AgentDraft {
                editor: std::mem::take(&mut self.editor),
                revision: self.editor_revision,
            },
        );
        true
    }

    pub(in crate::app) fn restore_target_topic_draft(&mut self, id: TopicId) {
        let draft = self.desk.topics.drafts.remove(&id).unwrap_or_default();
        self.editor = draft.editor;
        self.editor_revision = draft.revision;
        self.history_pos = None;
        self.desk.topics.bound = Some(id);
    }

    pub(in crate::app) fn clear_topic_draft_after_send(&mut self, id: &TopicId, revision: u64) {
        if self.desk.topics.bound.as_ref() == Some(id) {
            if revision == self.editor_revision {
                self.editor.set_text("");
                self.editor_revision += 1;
            }
        } else if let Some(draft) = self.desk.topics.drafts.get_mut(id)
            && draft.revision == revision
        {
            draft.editor.set_text("");
            draft.revision += 1;
        }
    }

    fn topic_scope_for(&self, lead: &AgentId) -> Option<TopicScope> {
        let director_id = self.desk_root()?;
        self.desk_verified_lead(&director_id, lead)
            .then(|| TopicScope {
                director_id,
                lead_id: lead.clone(),
            })
    }

    pub(super) fn load_desk_topics(&mut self, lead: &AgentId) {
        if let Some(scope) = self.topic_scope_for(lead)
            && !self.desk.topics.list_due.contains(&scope)
        {
            self.desk.topics.list_due.push_back(scope);
        }
    }

    pub(super) fn desk_topic_work(&mut self) -> Option<Work> {
        if let Some(params) = self.desk.topics.history_due.pop_front() {
            return Some(Work::DeskRead(DeskRead::History(params)));
        }
        self.desk
            .topics
            .list_due
            .pop_front()
            .map(|scope| Work::DeskRead(DeskRead::Topics(scope)))
    }

    pub(super) fn desk_topic_rows(&self, lead: &AgentId) -> Vec<Row> {
        let Some(scope) = self.topic_scope_for(lead) else {
            return Vec::new();
        };
        self.desk
            .topics
            .lists
            .get(&scope)
            .into_iter()
            .filter_map(|r| r.as_ref().ok())
            .flatten()
            .map(|topic| {
                Row::new(
                    RowId::Topic(topic.id.clone()),
                    safe_inline(&topic.title),
                    format!("Topic {}", topic_tag(&topic.id)),
                    if self.topic_draft_present(&topic.id) {
                        "Topic draft held"
                    } else if self.desk.topics.stashes.contains_key(&topic.id) {
                        "Topic draft stashed"
                    } else {
                        ""
                    },
                )
            })
            .collect()
    }

    fn topic_draft_present(&self, id: &TopicId) -> bool {
        if self.desk.topics.bound.as_ref() == Some(id) {
            !self.editor.text().is_empty()
        } else {
            self.desk
                .topics
                .drafts
                .get(id)
                .is_some_and(|draft| !draft.editor.text().is_empty())
        }
    }

    pub(super) fn desk_topic_drafts_present(&self, lead: &AgentId) -> bool {
        self.topic_scope_for(lead)
            .and_then(|scope| self.desk.topics.lists.get(&scope)?.as_ref().ok())
            .is_some_and(|items| {
                items.iter().any(|topic| {
                    self.topic_draft_present(&topic.id)
                        || self.desk.topics.stashes.contains_key(&topic.id)
                })
            })
    }

    pub(super) fn topic_overview_line(&self, lead: &AgentId) -> &'static str {
        let Some(scope) = self.topic_scope_for(lead) else {
            return "Project no longer registered";
        };
        match self.desk.topics.lists.get(&scope) {
            None => "Checking discussions…",
            Some(Err(_)) => "Discussions unavailable · reopen to refresh",
            Some(Ok(rows)) if rows.is_empty() => "No discussions yet · n starts one",
            _ => "Topics share the director’s session",
        }
    }

    pub(super) fn desk_topics_loaded(
        &mut self,
        scope: TopicScope,
        result: Result<Vec<ProjectTopic>, String>,
    ) {
        if self.link.state != Link::Up
            || !self.desk_verified_lead(&scope.director_id, &scope.lead_id)
        {
            return;
        }
        self.desk.topics.lists.insert(
            scope.clone(),
            result.map(|mut rows| {
                let mut ids = BTreeSet::new();
                rows.retain(|topic| topic.scope == scope && ids.insert(topic.id.clone()));
                rows
            }),
        );
        self.invalidate_desk_paint();
    }

    pub(in crate::app) fn new_project_topic(&mut self) {
        let Some(lead) = self.desk_project_target() else {
            return;
        };
        self.desk_open(Page::NewTopic(lead), None, true);
        self.clear_topic_subject();
    }

    pub(super) fn clear_topic_subject(&mut self) {
        self.desk.topics.subject_visit = self.desk.topics.subject_visit.wrapping_add(1);
        self.desk.topics.subject = Editor::default();
    }

    fn topic_create_pending_here(&self) -> bool {
        self.desk
            .topics
            .create_pending
            .as_ref()
            .is_some_and(|(_, visit)| *visit == self.desk.topics.subject_visit)
    }

    pub(in crate::app) fn desk_subject_paste(&mut self, text: &str) {
        if self.desk_topic_entry_active() && !self.topic_create_pending_here() {
            let value = text.split_whitespace().collect::<Vec<_>>().join(" ");
            self.desk.topics.subject.paste(&value);
            self.dirty = true;
        }
    }

    pub(super) fn desk_subject_key(&mut self, key: KeyEvent) {
        let Some(Page::NewTopic(lead)) = self.desk.page().cloned() else {
            return;
        };
        if key.kind == KeyEventKind::Release {
            return;
        }
        if key.code == KeyCode::Esc && key.modifiers.is_empty() {
            self.desk_back();
            return;
        }
        if self.topic_create_pending_here() {
            return;
        }
        if key.code == KeyCode::Enter && key.kind == KeyEventKind::Press && key.modifiers.is_empty()
        {
            self.create_desk_topic(&lead);
        } else if key.code != KeyCode::Enter {
            match self.desk.topics.subject.handle_key(key) {
                Outcome::Yank(text) => self.yank(text),
                Outcome::Escape => self.desk_back(),
                _ => {}
            }
        }
        self.dirty = true;
    }

    pub(super) fn draw_desk_subject(
        &mut self,
        frame: &mut Frame<'_>,
        mut area: Rect,
        _lead: &AgentId,
    ) {
        let lines = [
            Line::raw("Same director session; separate draft."),
            Line::raw("No worker launch or chat message."),
        ];
        let lines: Vec<_> = lines
            .into_iter()
            .flat_map(|line| demi_render::wrap::wrap_line(line, usize::from(area.width)))
            .collect();
        let hint_height = (lines.len() as u16).min(area.height.saturating_sub(3));
        let hint = take_rows(&mut area, hint_height);
        frame.render_widget(Paragraph::new(lines).style(theme::MUTED), hint);
        if area.height > 4 {
            take_rows(&mut area, 1);
        }
        if area.height > 1 {
            let label = if self.topic_create_pending_here() {
                "Creating discussion…"
            } else {
                "Subject · Enter create"
            };
            frame.render_widget(
                Paragraph::new(label).style(theme::ACCENT),
                take_rows(&mut area, 1),
            );
        }
        let field = take_rows(&mut area, 2);
        let cursor = editor::draw_inline(&mut self.desk.topics.subject, field, frame.buffer_mut());
        if let Some(cursor) = cursor
            && self.input_owner() == crate::app::InputOwner::Desk
            && !self.topic_create_pending_here()
        {
            frame.set_cursor_position(cursor);
        }
    }

    fn create_desk_topic(&mut self, lead: &AgentId) {
        let Some(scope) = self.topic_scope_for(lead) else {
            return;
        };
        let title = self.desk.topics.subject.text().trim().to_owned();
        if title.is_empty()
            || title.len() > MAX_TOPIC_TITLE_BYTES
            || title.chars().any(char::is_control)
        {
            self.notice(
                Severity::Warning,
                format!("Use a single-line subject (1–{MAX_TOPIC_TITLE_BYTES} bytes)"),
            );
            return;
        }
        if self.link.state != Link::Up {
            self.notice(Severity::Warning, "Offline · topic not created");
            return;
        }
        let params = TopicCreateParams { scope, title };
        if self.queue(Work::DeskWrite(DeskWrite::Create(params.clone()))) {
            self.desk.topics.create_pending = Some((params, self.desk.topics.subject_visit));
        }
    }

    pub(super) fn desk_topic_created(
        &mut self,
        params: TopicCreateParams,
        result: OperationResult<ProjectTopic>,
    ) {
        let awaiting = self
            .desk
            .topics
            .create_pending
            .take()
            .is_some_and(|(creation, visit)| {
                creation == params && visit == self.desk.topics.subject_visit
            });
        let here = awaiting
            && self.desk_is_open()
            && self.desk.page() == Some(&Page::NewTopic(params.scope.lead_id.clone()));
        match result {
            Ok(topic) if topic.scope == params.scope && topic.title == params.title => {
                if here
                    && self.topic_scope_for(&params.scope.lead_id).as_ref() == Some(&params.scope)
                {
                    self.desk.topics.subject = Editor::default();
                    self.open_desk_topic(topic);
                }
                self.notice(Severity::Info, "Discussion created");
            }
            Ok(_) => self.desk_write_error(
                "create discussion",
                params.scope.director_id.clone(),
                OperationError::Unconfirmed(
                    "Create receipt did not match the project and subject".into(),
                ),
                "Check the project discussions before creating another.",
            ),
            Err(error) => self.desk_write_error(
                "create discussion",
                params.scope.director_id.clone(),
                error,
                "Check the project discussions before creating another.",
            ),
        }
        if self.desk_root().as_ref() == Some(&params.scope.director_id) {
            self.load_desk_topics(&params.scope.lead_id);
        }
    }

    /// A General link names an exact durable scope, never a displayed title.
    /// Without a confirmed topic row, open its overview at the exact ID and
    /// load the list. The asynchronous reply must not steal composer focus.
    pub(in crate::app) fn open_topic_link(&mut self, scope: &TopicScope, id: &TopicId) -> bool {
        if self.topic_scope_for(&scope.lead_id).as_ref() != Some(scope) {
            return false;
        }
        if let Some(topic) = self
            .desk
            .topics
            .lists
            .get(scope)
            .and_then(|rows| rows.as_ref().ok())
            .and_then(|rows| rows.iter().find(|topic| &topic.id == id))
            .cloned()
        {
            self.open_desk_topic(topic);
        } else {
            self.load_desk_topics(&scope.lead_id);
            self.desk_open(
                Page::Overview(scope.lead_id.clone()),
                Some(RowId::Topic(id.clone())),
                true,
            );
        }
        true
    }

    pub(super) fn desk_activate_topic(&mut self, id: &TopicId) {
        let Some(Page::Overview(lead)) = self.desk.page() else {
            return;
        };
        let Some(scope) = self.topic_scope_for(lead) else {
            return;
        };
        if let Some(topic) = self
            .desk
            .topics
            .lists
            .get(&scope)
            .and_then(|r| r.as_ref().ok())
            .into_iter()
            .flatten()
            .find(|topic| &topic.id == id)
            .cloned()
        {
            self.open_desk_topic(topic);
        }
    }

    fn open_desk_topic(&mut self, topic: ProjectTopic) {
        if !self.desk_verified_lead(&topic.scope.director_id, &topic.scope.lead_id) {
            return;
        }
        self.close_desk();
        self.leave_project_command_target();
        self.clear_active_topic();
        self.selected = Some(topic.scope.director_id.clone());
        self.desk.topics.active = Some(ActiveTopic {
            director: topic.scope.director_id,
            lead: topic.scope.lead_id,
            id: topic.id,
            subject: safe_inline(&topic.title),
        });
        self.focus = Focus::Transcript;
        self.sync_editor_agent();
        self.project_layout_only();
        self.refresh_active_topic(false);
        self.dirty = true;
    }

    pub(in crate::app) fn refresh_active_topic(&mut self, older: bool) {
        let Some(topic) = self.active_topic().cloned() else {
            return;
        };
        self.request_topic_history(topic.scope(), topic.id, older);
    }

    fn request_topic_history(&mut self, scope: TopicScope, topic_id: TopicId, older: bool) {
        let before = if older {
            let Some(history) = self.desk.topics.history.get(&topic_id) else {
                return;
            };
            if history.exchanges.len() >= TOPIC_WINDOW {
                self.notice(
                    Severity::Info,
                    "Topic history window is full; latest refreshes it",
                );
                return;
            }
            let Some(before) = &history.before else {
                return;
            };
            Some(before.clone())
        } else {
            None
        };
        let request = TopicHistoryParams {
            scope,
            topic_id,
            before,
        };
        if !self.desk.topics.history_due.contains(&request) {
            self.desk.topics.history_due.push_back(request);
        }
    }

    pub(super) fn desk_topic_history_loaded(
        &mut self,
        params: TopicHistoryParams,
        result: Result<TopicHistoryPage, String>,
    ) {
        if self.link.state != Link::Up
            || !self.desk_verified_lead(&params.scope.director_id, &params.scope.lead_id)
        {
            return;
        }
        let history = self
            .desk
            .topics
            .history
            .entry(params.topic_id.clone())
            .or_default();
        let page = match result {
            Ok(page) => page,
            Err(error) => {
                history.error = Some(error);
                self.dirty = true;
                return;
            }
        };
        if params.before.is_some() && params.before != history.before {
            return;
        }
        history.error = None;
        history.ready = true;
        let mut confirmed = Vec::new();
        if let Some(waiting) = self.desk.topics.unconfirmed.get_mut(&params.topic_id) {
            waiting.retain(|(operation, revision)| {
                // Even if the new page can't join the pinned reading window,
                // its exact operation rows are valid receipt evidence.
                match page
                    .exchanges
                    .iter()
                    .chain(&history.exchanges)
                    .find(|row| &row.operation_id == operation)
                    .map(|row| &row.state)
                {
                    Some(TopicSendState::Refused) => false,
                    Some(TopicSendState::Accepted { disposition }) => {
                        confirmed.push((*revision, *disposition));
                        false
                    }
                    _ => true,
                }
            });
        }
        if params.before.is_none() {
            history.merge_latest(page);
        } else {
            let mut ids = history
                .exchanges
                .iter()
                .map(|row| row.operation_id.clone())
                .collect::<BTreeSet<_>>();
            history.exchanges.extend(
                page.exchanges
                    .into_iter()
                    .filter(|row| ids.insert(row.operation_id.clone())),
            );
            history.before = if history.exchanges.len() > TOPIC_WINDOW {
                history.exchanges.truncate(TOPIC_WINDOW);
                history.exchanges.last().map(|row| row.operation_id.clone())
            } else {
                page.older_before
            };
        }
        for (revision, disposition) in confirmed {
            self.clear_topic_draft_after_send(&params.topic_id, revision);
            self.notice(
                Severity::Info,
                if disposition == Disposition::Queued {
                    "Previous discussion message confirmed queued by its history"
                } else {
                    "Previous discussion send confirmed by its history"
                },
            );
        }
        self.dirty = true;
    }

    pub(in crate::app) fn topic_input_key(
        &mut self,
        key: KeyEvent,
        worker: Option<&Worker>,
    ) -> bool {
        let Some(topic) = self.active_topic().cloned() else {
            return false;
        };
        if self.focus != Focus::Input {
            return false;
        }
        let previous = self.editor.text();
        let outcome = self.editor.handle_key(key);
        if previous != self.editor.text() {
            self.editor_revision += 1;
            self.reset_popup_choice();
        }
        match outcome {
            Outcome::Submit(SubmitKind::Default) if key.kind == KeyEventKind::Press => {
                self.submit_topic(topic)
            }
            Outcome::Submit(SubmitKind::FollowUp) if key.kind == KeyEventKind::Press => {
                self.notice(Severity::Info, "Use Enter to send to this discussion")
            }
            Outcome::Escape => self.focus = Focus::Transcript,
            Outcome::ExternalEditor => self.edit_externally(ExternalEditorTarget::Input, worker),
            Outcome::Yank(text) => self.yank(text),
            _ => {}
        }
        self.dirty = true;
        true
    }

    fn submit_topic(&mut self, topic: ActiveTopic) {
        let text = self.editor.text();
        if text.trim().is_empty() || text.len() > MAX_TOPIC_TEXT_BYTES {
            self.notice(
                Severity::Warning,
                "Discussion message is empty or too long; draft kept",
            );
            return;
        }
        if text.trim_start().starts_with(['/', '!']) {
            self.notice(
                Severity::Info,
                "Commands belong to General, not a discussion; draft kept",
            );
            return;
        }
        if self.link.state != Link::Up || self.bound_topic() != Some(&topic.id) {
            return;
        }
        if let Some(op) = self.current_topic_send_unconfirmed() {
            self.notice(
                Severity::Warning,
                format!(
                    "Previous topic send not confirmed ({op}). Check history before sending again."
                ),
            );
            self.refresh_active_topic(false);
            return;
        }
        let operation_id = match crate::operation_id::new_id() {
            Ok(id) => id,
            Err(error) => {
                self.notice(Severity::Error, error);
                return;
            }
        };
        let mut submission = Submission::new(
            topic.director.clone(),
            text,
            SendMode::Auto,
            self.editor_revision,
        );
        submission.topic = Some((topic.scope(), topic.id, operation_id));
        self.queue(Work::Send(submission));
    }

    pub(in crate::app) fn complete_topic_send(
        &mut self,
        target: (TopicScope, TopicId, String),
        revision: Option<u64>,
        result: OperationResult<Disposition>,
    ) {
        let (scope, id, operation_id) = target;
        self.request_topic_history(scope.clone(), id.clone(), false);
        match result {
            Ok(Disposition::Sent | Disposition::Relaunched) => {
                if let Some(revision) = revision {
                    self.clear_topic_draft_after_send(&id, revision);
                }
                self.notice(
                    Severity::Info,
                    "Discussion message accepted by the director session",
                );
            }
            // Older daemon receipts may confirm a queue entry. Acknowledge
            // that precise effect, not consumption, and leave the text in the
            // topic journal; it never becomes a draft for General.
            Ok(Disposition::Queued) => {
                if let Some(revision) = revision {
                    self.clear_topic_draft_after_send(&id, revision);
                }
                self.notice(
                    Severity::Info,
                    "Discussion message queued · check its history for delivery",
                );
            }
            Err(error) => {
                if matches!(&error, OperationError::Unconfirmed(_))
                    && let Some(revision) = revision
                {
                    self.desk
                        .topics
                        .unconfirmed
                        .entry(id)
                        .or_default()
                        .push((operation_id.clone(), revision));
                }
                self.desk_write_error(
                    "discussion send",
                    scope.director_id,
                    error,
                    &format!("Inspect the discussion ({operation_id}). Demi did not retry."),
                );
            }
        }
    }

    pub(in crate::app) fn active_topic_key(&mut self, key: KeyEvent) -> bool {
        let Some(topic) = self.active_topic().cloned() else {
            return false;
        };
        if self.focus != Focus::Transcript
            || !key.modifiers.is_empty()
            || key.kind == KeyEventKind::Release
        {
            return false;
        }
        let page = self
            .desk
            .topics
            .history
            .get(&topic.id)
            .map_or(1, |history| history.viewport.shown.max(1));
        match key.code {
            KeyCode::Esc if key.kind == KeyEventKind::Press => {
                self.clear_active_topic();
                self.sync_editor_agent();
                self.open_project_overview(topic.lead);
            }
            KeyCode::Char('i') if key.kind == KeyEventKind::Press => self.focus_input(),
            KeyCode::Char('r') if key.kind == KeyEventKind::Press => {
                self.refresh_active_topic(false)
            }
            KeyCode::Char('p') if key.kind == KeyEventKind::Press => {
                self.refresh_active_topic(true)
            }
            KeyCode::Char('g') | KeyCode::Home => self.topic_scroll(isize::MIN),
            KeyCode::Char('G') | KeyCode::End => {
                self.jump_topic_to_latest();
            }
            KeyCode::Up | KeyCode::Char('k' | ',') => self.topic_scroll(-1),
            KeyCode::Down | KeyCode::Char('j' | '.') => self.topic_scroll(1),
            KeyCode::PageUp => self.topic_scroll(-(page as isize)),
            KeyCode::PageDown => self.topic_scroll(page as isize),
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                if let Some((id, _)) = self
                    .desk
                    .topics
                    .history
                    .get(&topic.id)
                    .and_then(|h| h.decision.clone())
                {
                    self.open_topic_decision(&topic, &id);
                }
            }
            _ => return false,
        }
        self.dirty = true;
        true
    }

    fn topic_scroll(&mut self, delta: isize) {
        let Some(id) = self.topic_id().cloned() else {
            return;
        };
        if let Some(history) = self.desk.topics.history.get_mut(&id) {
            if history.viewport.scroll(delta) {
                self.refresh_active_topic(false);
            }
            self.dirty = true;
        }
    }

    pub(in crate::app) fn jump_topic_to_latest(&mut self) -> bool {
        let Some(id) = self.topic_id().cloned() else {
            return false;
        };
        if let Some(history) = self.desk.topics.history.get_mut(&id) {
            history.viewport.follow();
        }
        self.refresh_active_topic(false);
        self.dirty = true;
        true
    }

    fn open_topic_decision(&mut self, topic: &ActiveTopic, id: &RequestId) {
        if self
            .desk_requests(&topic.director, Some(&topic.lead))
            .iter()
            .any(|row| row.id == RowId::Decision(id.clone()))
        {
            self.open_desk_decision(id);
        } else {
            self.notice(Severity::Info, "That decision is no longer open");
        }
    }

    pub(in crate::app) fn invalidate_topic_paint(&mut self) {
        for history in self.desk.topics.history.values_mut() {
            history.rect = Rect::default();
            history.decision = None;
            history.pressed_decision = None;
        }
    }

    pub(in crate::app) fn active_topic_mouse(
        &mut self,
        kind: MouseEventKind,
        at: Position,
    ) -> bool {
        let Some(topic) = self.active_topic().cloned() else {
            return false;
        };
        let Some(history) = self.desk.topics.history.get_mut(&topic.id) else {
            return false;
        };
        let hit = history
            .decision
            .as_ref()
            .filter(|(_, rect)| rect.contains(at))
            .cloned();
        match kind {
            MouseEventKind::Down(Left) if hit.is_some() => {
                history.pressed_decision = hit;
                return true;
            }
            MouseEventKind::Up(Left) => {
                if let Some(press) = history.pressed_decision.take() {
                    if Some(&press) == hit.as_ref() {
                        self.open_topic_decision(&topic, &press.0);
                    }
                    return true;
                }
            }
            MouseEventKind::Drag(Left) => {
                history.pressed_decision = None;
            }
            _ => {}
        }
        if !history.rect.contains(at) {
            return false;
        }
        if let Some(delta) = crate::app::mouse::wheel_delta(kind) {
            self.topic_scroll(delta);
        }
        true
    }

    pub(in crate::app) fn draw_topic_transcript(
        &mut self,
        frame: &mut Frame<'_>,
        mut area: Rect,
    ) -> bool {
        let Some(topic) = self.active_topic().cloned() else {
            return false;
        };
        self.hit_rects.transcript_hidden = true;
        if let Some(history) = self.desk.topics.history.get_mut(&topic.id) {
            history.decision = None;
            history.rect = Rect::default();
        }
        if area.is_empty() {
            return true;
        }
        let root_name = self.desk_agent_label(&topic.director, 22);
        let title = format!(
            "{} / {}",
            self.desk_agent_label(&topic.lead, 20),
            topic.subject
        );
        self.desk_line(
            frame,
            take_rows(&mut area, 1),
            &title,
            &format!("Topic {}", topic_tag(&topic.id)),
            false,
            None,
        );
        let mut painted_decision = None;
        if area.height > 4 {
            let decisions = self.desk_requests(&topic.director, Some(&topic.lead));
            let label = match decisions.len() {
                0 => "Esc overview".into(),
                1 => "Inbox · Enter".into(),
                n => format!("Project Inbox {n}"),
            };
            let part = take_rows(&mut area, 1);
            if label.len() <= usize::from(part.width) / 2
                && decisions.len() == 1
                && let RowId::Decision(id) = &decisions[0].id
            {
                let width = 13; // display cells used by `Inbox · Enter`
                painted_decision = Some((
                    id.clone(),
                    Rect::new(part.right() - width, part.y, width, 1),
                ));
            }
            self.desk_line(
                frame,
                part,
                &format!("To {root_name} · same session"),
                &label,
                false,
                None,
            );
        }
        if area.is_empty() {
            return true;
        }
        let history = self
            .desk
            .topics
            .history
            .entry(topic.id.clone())
            .or_default();
        history.decision = painted_decision;
        if history.pressed_decision != history.decision {
            history.pressed_decision = None;
        }
        let mut rows = Vec::new();
        let width = usize::from(area.width);
        let mut status = |text, style| {
            wrap_topic_section(&mut rows, TopicRowSource::Status(text), text, style, width);
        };
        if history.before.is_some() {
            status("p load older exchanges", theme::MUTED);
        }
        if self.link.state != Link::Up {
            status("Offline · showing cached discussion history", theme::MUTED);
        }
        if history.error.is_some() {
            status("Discussion history unavailable · r refresh", theme::MUTED);
        }
        if history.exchanges.is_empty() && history.error.is_none() {
            status(
                if history.ready {
                    "No messages in this discussion yet."
                } else {
                    "Loading discussion history…"
                },
                Default::default(),
            );
        }
        for exchange in history.exchanges.iter().rev() {
            let state = match &exchange.state {
                TopicSendState::Accepted {
                    disposition: Disposition::Queued,
                } => "Owner · queued",
                TopicSendState::Accepted { .. } if exchange.opening.is_some() => "Owner",
                TopicSendState::Accepted { .. } => "Owner · accepted, source not confirmed",
                TopicSendState::Refused => "Owner · refused",
                TopicSendState::Unconfirmed => "Owner · send unconfirmed",
            };
            let operation: Arc<str> = exchange.operation_id.as_str().into();
            let mut section = |section, text: &str, style| {
                wrap_topic_section(
                    &mut rows,
                    TopicRowSource::Exchange(operation.clone(), section),
                    text,
                    style,
                    width,
                );
            };
            use ExchangeSection as Section;
            section(Section::OwnerHeading, state, theme::ACCENT);
            section(Section::OwnerText, &exchange.text, Default::default());
            if let Some(reply) = &exchange.reply {
                section(
                    Section::ReplyHeading,
                    &format!("{root_name} · confirmed reply"),
                    theme::MUTED,
                );
                section(Section::ReplyText, &reply.text, Default::default());
            }
            section(Section::Spacer, "", Default::default());
        }
        let (lines, anchors): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        let shown = usize::from(area.height);
        let top = history.viewport.position(anchors, shown);
        history.rect = area;
        frame.render_widget(
            Paragraph::new(lines.into_iter().skip(top).take(shown).collect::<Vec<_>>()),
            area,
        );
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::row;
    use crossterm::event::KeyModifiers;
    use demi_protocol::agent::Role;
    use demi_protocol::ids::Timestamp;
    use ratatui::{Terminal, backend::TestBackend};

    fn topic_app() -> (App, TopicHistoryParams) {
        let mut director = row("director");
        director.role = Role::Director;
        let mut lead = row("lead");
        lead.parent_id = Some(director.id.clone());
        let scope = TopicScope {
            director_id: director.id.clone(),
            lead_id: lead.id.clone(),
        };
        let topic_id = TopicId("test-topic".into());
        let mut app = App {
            agents: vec![director, lead],
            ..App::default()
        };
        app.link.state = Link::Up;
        app.link.connected = true;
        app.open_desk_topic(ProjectTopic {
            scope: scope.clone(),
            id: topic_id.clone(),
            title: "Plan".into(),
        });
        assert_eq!(app.topic_id(), Some(&topic_id));
        (
            app,
            TopicHistoryParams {
                scope,
                topic_id,
                before: None,
            },
        )
    }

    fn exchange(operation: &str, text: &str) -> TopicExchange {
        TopicExchange {
            operation_id: operation.to_owned(),
            text: text.to_owned(),
            submitted_at: Timestamp(1),
            state: TopicSendState::Accepted {
                disposition: Disposition::Sent,
            },
            opening: None,
            reply: None,
        }
    }

    fn refresh(app: &mut App, params: &TopicHistoryParams, rows: Vec<TopicExchange>) {
        app.desk_topic_history_loaded(
            params.clone(),
            Ok(TopicHistoryPage {
                exchanges: rows,
                older_before: None,
            }),
        );
    }

    fn press(app: &mut App, code: KeyCode) {
        app.key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn paint(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    fn viewport(app: &App) -> &TopicViewport {
        &app.desk.topics.history[app.topic_id().unwrap()].viewport
    }

    #[test]
    fn topic_anchor_survives_resize_roundtrip_and_newer_exchanges() {
        use unicode_segmentation::UnicodeSegmentation;

        let (mut app, params) = topic_app();
        // Unbroken text forces hard wraps inside the section, with wide and
        // multi-codepoint graphemes that may not fit at a row boundary.
        let text = "a\u{301}界👩‍💻0".repeat(512);
        let original = exchange("original", &text);
        refresh(&mut app, &params, vec![original.clone()]);
        paint(&mut app, 54, 28);
        press(&mut app, KeyCode::Home);
        for _ in 0..11 {
            press(&mut app, KeyCode::Down);
        }
        let wide = paint(&mut app, 54, 28);
        let anchor = viewport(&app).anchor.clone().unwrap();
        assert_eq!(
            anchor.source,
            TopicRowSource::Exchange("original".into(), ExchangeSection::OwnerText)
        );
        assert!(anchor.offset > 54);
        paint(&mut app, 40, 22);
        let narrow = viewport(&app);
        let start = &narrow.rows[narrow.top];
        assert_eq!(start.source, anchor.source);
        assert_eq!(narrow.rows[narrow.top + 1].source, anchor.source);
        assert!(
            start.offset <= anchor.offset && anchor.offset < narrow.rows[narrow.top + 1].offset
        );
        assert!(
            text.grapheme_indices(true)
                .any(|(offset, _)| offset == start.offset)
        );
        assert_eq!(narrow.anchor.as_ref(), Some(&anchor));
        assert_eq!(paint(&mut app, 54, 28), wide);
        let top = viewport(&app).top;

        refresh(
            &mut app,
            &params,
            vec![exchange("new", &"NEW EXCHANGE\n".repeat(36)), original],
        );
        let screen = paint(&mut app, 54, 28);
        assert!(!screen.contains("NEW EXCHANGE"), "{screen}");
        assert_eq!(viewport(&app).anchor.as_ref(), Some(&anchor));
        assert_eq!(viewport(&app).top, top);
    }

    #[test]
    fn leader_latest_jumps_only_the_active_topic_and_rearms_follow() {
        let (mut app, params) = topic_app();
        let old = exchange("old", &"OLD EXCHANGE\n".repeat(30));
        let latest = exchange("latest", &"TOPIC TAIL\n".repeat(30));
        refresh(&mut app, &params, vec![latest.clone(), old.clone()]);
        paint(&mut app, 40, 22);
        press(&mut app, KeyCode::Home);
        let screen = paint(&mut app, 40, 22);
        assert!(
            screen.contains("OLD EXCHANGE") && !screen.contains("TOPIC TAIL"),
            "{screen}"
        );
        app.transcript.view.scroll = 7;
        app.transcript.previous_max = 50;
        for ch in [' ', 'c', 'l'] {
            press(&mut app, KeyCode::Char(ch));
        }
        assert_eq!(app.topic_id(), Some(&params.topic_id));
        assert_eq!(app.transcript.view.scroll, 7, "General scroll moved");
        assert_eq!(viewport(&app).anchor, None);
        assert!(paint(&mut app, 40, 22).contains("TOPIC TAIL"));
        refresh(
            &mut app,
            &params,
            vec![exchange("next", &"NEXT TAIL\n".repeat(30)), latest, old],
        );
        assert!(paint(&mut app, 40, 22).contains("NEXT TAIL"));
    }

    #[test]
    fn latest_page_cannot_evict_the_pinned_operation() {
        let mut history = History {
            exchanges: (0..TOPIC_WINDOW)
                .rev()
                .map(|n| exchange(&n.to_string(), "cached"))
                .collect(),
            ..History::default()
        };
        history.viewport.anchor = Some(TopicAnchor {
            source: TopicRowSource::Exchange("0".into(), ExchangeSection::OwnerText),
            offset: 1,
        });
        history.merge_latest(TopicHistoryPage {
            exchanges: vec![
                exchange("new", "not yet loaded"),
                exchange(&(TOPIC_WINDOW - 1).to_string(), "updated"),
            ],
            older_before: None,
        });
        assert_eq!(history.exchanges.len(), TOPIC_WINDOW);
        assert_eq!(history.exchanges[0].text, "updated");
        assert_eq!(history.exchanges.last().unwrap().operation_id, "0");
        let nonoverlapping = TopicHistoryPage {
            exchanges: vec![exchange("newer", "missing intervening page")],
            older_before: Some("newer".into()),
        };
        history.merge_latest(nonoverlapping.clone());
        assert_eq!(history.exchanges.last().unwrap().operation_id, "0");
        history.viewport.follow();
        history.merge_latest(nonoverlapping);
        assert_eq!(history.exchanges[0].operation_id, "newer");
        assert_eq!(history.before.as_deref(), Some("newer"));
    }
}
