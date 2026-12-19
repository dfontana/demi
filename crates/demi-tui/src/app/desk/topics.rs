//! Topic text is addressed to the same director, using durable daemon topic
//! IDs. The editor, undo, caret and stash have an exact independent scope.
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton::Left, MouseEventKind,
};
use demi_protocol::daemon::{Disposition, SendMode};
use demi_protocol::ids::{AgentId, RequestId};
pub(in crate::app) use demi_protocol::topics::TopicId;
use demi_protocol::topics::{
    DirectorTopic, DirectorTopicHistoryParams, MAX_TOPIC_HISTORY, MAX_TOPIC_TEXT_BYTES,
    MAX_TOPIC_TITLE_BYTES, ProjectTopic, TopicCreateParams, TopicExchange, TopicHistoryPage,
    TopicHistoryParams, TopicScope, TopicSendState,
};
use demi_render::{theme, wrap::wrap_selectable};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::{App, Focus, Page, Row, RowId, safe_inline};
use crate::app::host::{DeskRead, DeskWrite};
use crate::app::message::{RecoveryOrigin, Severity};
use crate::app::{
    AgentDraft, ExternalEditorTarget, Link, OperationError, OperationResult, Submission,
    TopicSendRoute, take_rows,
};
use crate::editor::{self, Editor, Outcome, StashedPrompt, SubmitKind};
use crate::worker::{Work, Worker};

mod director;
pub(super) use director::TopicEdit;

const TOPIC_WINDOW: usize = MAX_TOPIC_HISTORY * 8;

fn topic_tag(id: &TopicId) -> String {
    // Presentation only. Every route carries the entire typed ID.
    safe_inline(id.0.get(id.0.len().saturating_sub(8)..).unwrap_or(&id.0))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) enum DraftScope {
    Chat(AgentId),
    Topic(AgentId, TopicId),
    NewProject(AgentId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::app) struct ActiveTopic {
    pub(in crate::app) director: AgentId,
    /// Immutable project origin, not a director topic's display association.
    pub(in crate::app) lead: Option<AgentId>,
    pub(in crate::app) id: TopicId,
    pub(in crate::app) subject: String,
    linked_lead: Option<AgentId>,
    return_lead: Option<AgentId>,
    v2: bool,
}

impl ActiveTopic {
    fn project_scope(&self) -> Option<TopicScope> {
        Some(TopicScope {
            director_id: self.director.clone(),
            lead_id: self.lead.clone()?,
        })
    }
}

#[derive(Default)]
struct History {
    director: Option<AgentId>,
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
    director: director::DirectorTopics,
    lists: HashMap<TopicScope, Result<Vec<ProjectTopic>, String>>,
    history: HashMap<TopicId, History>,
    subject: Editor,
    subject_visit: u64,
    create_pending: Option<(TopicCreateParams, u64)>,
    // Block duplicate sends when their effects are unknown; a missing
    // journal row is not proof that an operation never arrived.
    unconfirmed: HashMap<TopicId, Vec<TopicSendCheck>>,
}

struct TopicSendCheck {
    scope: TopicScope,
    operation: String,
    revision: u64,
}

impl App {
    pub(in crate::app) fn invalidate_discussion_epoch(&mut self, director: &AgentId) {
        self.desk
            .topics
            .history
            .retain(|_, history| history.director.as_ref() != Some(director));
        self.desk
            .topics
            .lists
            .retain(|scope, _| &scope.director_id != director);
        self.desk
            .topics
            .list_due
            .retain(|scope| &scope.director_id != director);
        self.desk
            .topics
            .history_due
            .retain(|read| &read.scope.director_id != director);
        // Topic journals retain their exact operation IDs across /new. A
        // current-scope history read can still confirm a historical send.
        self.invalidate_director_topics_epoch(director);
        if self.desk_root().as_ref() == Some(director) {
            self.load_director_topics(director);
        }
        if self
            .active_topic()
            .is_some_and(|topic| &topic.director == director)
        {
            self.refresh_active_topic(false);
        }
    }

    pub(in crate::app) fn exit_unconfirmed_topic_operations(&self) -> Vec<String> {
        let mut operations: Vec<_> = self
            .desk
            .topics
            .unconfirmed
            .values()
            .flatten()
            .map(|check| check.operation.clone())
            .collect();
        operations.sort();
        operations
    }

    pub(in crate::app) fn exit_topic_drafts(&self) -> Vec<(String, String)> {
        let state = &self.desk.topics;
        let label = |id: &TopicId| {
            if let Some(title) = self
                .known_director_topic(id)
                .map(|topic| topic.title.as_str())
                .or_else(|| {
                    state
                        .active
                        .as_ref()
                        .filter(|topic| topic.v2 && &topic.id == id)
                        .map(|topic| topic.subject.as_str())
                })
                .or_else(|| self.local_topic_title(id))
            {
                let title = demi_render::wrap::truncate(Line::raw(safe_inline(title)), 18);
                return format!("{title} · {}", topic_tag(id));
            }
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
            && self.director_root_for(&topic.director).as_ref() == Some(&topic.director)
            && topic
                .lead
                .as_ref()
                .is_none_or(|lead| self.desk_verified_lead(&topic.director, lead)))
        .then_some(topic)
    }

    pub(in crate::app) fn topic_read_only(&self) -> bool {
        self.active_topic().is_some_and(|topic| {
            topic
                .lead
                .as_ref()
                .is_none_or(|lead| !self.project_accepts_director_discussion(lead))
        })
    }

    pub(in crate::app) fn topic_id(&self) -> Option<&TopicId> {
        self.active_topic().map(|topic| &topic.id)
    }

    pub(in crate::app) fn current_prompt_scope(&self) -> Option<DraftScope> {
        let agent = self.editor_agent.as_ref()?;
        self.active_topic()
            .filter(|topic| self.desk.topics.bound.as_ref() == Some(&topic.id))
            .map(|topic| DraftScope::Topic(topic.director.clone(), topic.id.clone()))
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
            DraftScope::NewProject(_) => None,
        }
    }

    pub(in crate::app) fn has_current_stash(&self) -> bool {
        self.current_prompt_stash().is_some()
    }

    pub(in crate::app) fn current_topic_send_unconfirmed(&self) -> Option<&str> {
        let topic = self.active_topic()?;
        if self.bound_topic() != Some(&topic.id) {
            return None;
        }
        self.desk
            .topics
            .unconfirmed
            .get(&topic.id)?
            .iter()
            .find(|check| {
                check.scope.director_id == topic.director
                    && topic.lead.as_ref() == Some(&check.scope.lead_id)
                    && (topic.v2 || check.revision == self.editor_revision)
            })
            .map(|check| check.operation.as_str())
    }

    pub(in crate::app) fn stash_current_prompt(&mut self) {
        use std::collections::hash_map::Entry;
        let same_draft = |send: &super::super::Submission| {
            self.editor_agent.as_ref() == Some(&send.id)
                && self.editor_revision == send.revision
                && self.bound_topic() == send.topic.as_ref().map(|(_, id, _)| id)
        };
        if self.current_draft_send_pending()
            || self.popup.deferred_slash.as_ref().is_some_and(same_draft)
            || self.popup.pending_picker.as_ref().is_some_and(|p| {
                matches!(&p.intent, super::super::PickerIntent::Submit(send) if same_draft(send))
            })
        {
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
                        "Both drafts kept · restore into an empty editor",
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
            DraftScope::NewProject(_) => return,
        };
        if let Err((severity, message)) = result {
            self.notice(severity, message);
            return;
        }
        self.editor_revision += 1;
        self.history_pos = None;
        self.reset_popup_choice();
        self.notice(
            Severity::Info,
            if self.editor.text().is_empty() {
                "Draft stashed"
            } else {
                "Draft restored"
            },
        );
    }

    pub(in crate::app) fn clear_active_topic(&mut self) {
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
        if self.director_topics_available() {
            if let Some(root) = self.desk_root() {
                self.load_director_topics(&root);
            }
            return;
        }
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
        if let Some(work) = self.director_topic_work() {
            return Some(work);
        }
        self.desk
            .topics
            .list_due
            .pop_front()
            .map(|scope| Work::DeskRead(DeskRead::Topics(scope)))
    }

    pub(super) fn desk_topic_rows(&self, lead: &AgentId) -> Vec<Row> {
        if self.director_topics_available() {
            return self.director_topic_rows(Some(lead));
        }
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
                    if self.project_accepts_director_discussion(lead) {
                        format!("Topic {}", topic_tag(&topic.id))
                    } else {
                        "Read only".into()
                    },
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
        if self.director_topics_available() {
            return self.director_topic_has_draft(Some(lead));
        }
        self.topic_scope_for(lead)
            .and_then(|scope| self.desk.topics.lists.get(&scope)?.as_ref().ok())
            .is_some_and(|items| {
                items.iter().any(|topic| {
                    self.topic_draft_present(&topic.id)
                        || self.desk.topics.stashes.contains_key(&topic.id)
                })
            })
    }

    pub(super) fn overview_discussion_status(&self, lead: &AgentId) -> Option<&'static str> {
        if !self.project_accepts_director_discussion(lead) {
            return None;
        }
        if self.director_topics_available() {
            return self.director_topics_status(Some(lead));
        }
        let scope = self.topic_scope_for(lead)?;
        match self.desk.topics.lists.get(&scope) {
            None => Some("Checking discussions…"),
            Some(Err(_)) => Some("Discussions unavailable · reopen to refresh"),
            Some(Ok(_)) => None,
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
        if !self.project_accepts_director_discussion(&lead) {
            self.notice(Severity::Info, "Discussion is in the lead chat");
            return;
        }
        if self.director_topics_available() {
            self.start_director_discussion(lead);
        } else {
            self.desk_open(Page::NewTopic(lead), None, true);
            self.clear_topic_subject();
        }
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
        if self.desk_topic_entry_active()
            && !self.topic_create_pending_here()
            && !self.is_topic_metadata_pending()
        {
            let value = text.split_whitespace().collect::<Vec<_>>().join(" ");
            self.desk.topics.subject.paste(&value);
            self.dirty = true;
        }
    }

    pub(super) fn desk_subject_key(&mut self, key: KeyEvent) {
        let Some(page @ (Page::NewTopic(_) | Page::RenameTopic(_, _))) = self.desk.page().cloned()
        else {
            return;
        };
        if key.kind == KeyEventKind::Release {
            return;
        }
        if key.code == KeyCode::Esc && key.modifiers.is_empty() {
            self.desk_back();
            return;
        }
        if self.topic_create_pending_here() || self.is_topic_metadata_pending() {
            return;
        }
        if matches!(page, Page::RenameTopic(_, _))
            && key.code == KeyCode::Char('u')
            && key.modifiers == KeyModifiers::CONTROL
        {
            self.desk.topics.subject.set_text("");
        } else if key.code == KeyCode::Enter
            && key.kind == KeyEventKind::Press
            && key.modifiers.is_empty()
        {
            match page {
                Page::NewTopic(lead) => self.create_desk_topic(&lead),
                Page::RenameTopic(id, expected_title) => {
                    self.rename_desk_topic(&id, expected_title)
                }
                _ => {}
            }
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
        rename: bool,
    ) {
        let lines = if rename {
            [
                Line::raw("Choose a new display title."),
                Line::raw("The discussion and its history stay the same."),
            ]
        } else {
            [
                Line::raw("Same director session; separate draft."),
                Line::raw("No worker launch or chat message."),
            ]
        };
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
            let label = if self.is_topic_metadata_pending() {
                "Saving title…"
            } else if self.topic_create_pending_here() {
                "Creating discussion…"
            } else if self.rename_title_changed() {
                "Title changed · Esc to review"
            } else if rename {
                "Title · Enter save · Ctrl+u clear"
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
            && !self.is_topic_metadata_pending()
        {
            frame.set_cursor_position(cursor);
        }
    }

    fn create_desk_topic(&mut self, lead: &AgentId) {
        if !self.project_accepts_director_discussion(lead) {
            return;
        }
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
        if self.director_topics_available() {
            self.activate_director_topic(id);
            return;
        }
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
        let lead = topic.scope.lead_id;
        self.open_topic_editor(
            ActiveTopic {
                director: topic.scope.director_id,
                lead: Some(lead.clone()),
                id: topic.id,
                subject: safe_inline(&topic.title),
                linked_lead: None,
                return_lead: Some(lead),
                v2: false,
            },
            false,
        );
    }

    fn open_topic_editor(&mut self, topic: ActiveTopic, inserting: bool) {
        self.close_desk();
        self.leave_project_command_target();
        self.clear_active_topic();
        self.selected = Some(topic.director.clone());
        self.desk.topics.active = Some(topic);
        self.focus = Focus::Transcript;
        self.sync_editor_agent();
        if inserting {
            self.focus_input();
        }
        self.project_layout_only();
        self.refresh_active_topic(false);
        self.dirty = true;
    }

    pub(in crate::app) fn refresh_active_topic(&mut self, older: bool) {
        let Some(topic) = self.active_topic().cloned() else {
            return;
        };
        if topic.v2 {
            if !self.is_local_director_topic(&topic.id)
                || self.desk.topics.unconfirmed.contains_key(&topic.id)
            {
                self.request_director_history(topic.director, topic.id, older);
            } else if !older {
                self.load_director_topics(&topic.director);
            }
        } else if let Some(scope) = topic.project_scope() {
            self.request_topic_history(scope, topic.id, older);
        }
    }

    fn history_boundary(&mut self, topic_id: &TopicId, older: bool) -> Option<Option<String>> {
        Some(if older {
            let history = self.desk.topics.history.get(topic_id)?;
            if history.exchanges.len() >= TOPIC_WINDOW {
                self.notice(
                    Severity::Info,
                    "Topic history window is full; latest refreshes it",
                );
                return None;
            }
            Some(history.before.clone()?)
        } else {
            None
        })
    }

    fn request_topic_history(&mut self, scope: TopicScope, topic_id: TopicId, older: bool) {
        let Some(before) = self.history_boundary(&topic_id, older) else {
            return;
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
        self.accept_topic_history(
            &params.scope.director_id,
            Some(&params.scope.lead_id),
            params.topic_id,
            params.before,
            result,
        );
    }

    pub(super) fn director_topic_history_loaded(
        &mut self,
        params: DirectorTopicHistoryParams,
        result: Result<TopicHistoryPage, String>,
    ) {
        if self.link.state == Link::Up
            && self.director_topics_available()
            && self.director_root_for(&params.director_id).as_ref() == Some(&params.director_id)
        {
            // The v2 endpoint addresses the same project journal by exact
            // director and immutable topic ID, and verifies the topic's lead
            // server-side. Its receipt carries an exact, unique operation ID.
            self.accept_topic_history(
                &params.director_id,
                None,
                params.topic_id,
                params.before,
                result,
            );
        }
    }

    fn accept_topic_history(
        &mut self,
        director: &AgentId,
        lead: Option<&AgentId>,
        topic_id: TopicId,
        before: Option<String>,
        result: Result<TopicHistoryPage, String>,
    ) {
        let history = self
            .desk
            .topics
            .history
            .entry(topic_id.clone())
            .or_default();
        history.director = Some(director.clone());
        let page = match result {
            Ok(page) => page,
            Err(error) => {
                history.error = Some(error);
                self.dirty = true;
                return;
            }
        };
        if before.is_some() && before != history.before {
            return;
        }
        history.error = None;
        history.ready = true;
        let mut confirmed = Vec::new();
        let mut resolved = Vec::new();
        if let std::collections::hash_map::Entry::Occupied(mut checks) =
            self.desk.topics.unconfirmed.entry(topic_id.clone())
        {
            checks.get_mut().retain(|check| {
                if &check.scope.director_id != director
                    || lead.is_some_and(|lead| &check.scope.lead_id != lead)
                {
                    return true;
                }
                let operation = &check.operation;
                // Use exact-scope receipt evidence from this page even if it
                // can't join the pinned reading window. The display cache is
                // keyed by topic ID alone, so it is not receipt evidence.
                match page
                    .exchanges
                    .iter()
                    .find(|row| &row.operation_id == operation)
                    .map(|row| &row.state)
                {
                    Some(TopicSendState::Refused) => {
                        resolved.push(operation.clone());
                        false
                    }
                    Some(TopicSendState::Accepted { disposition }) => {
                        resolved.push(operation.clone());
                        confirmed.push((check.revision, *disposition));
                        false
                    }
                    _ => true,
                }
            });
            if checks.get().is_empty() {
                checks.remove();
            }
        }
        if before.is_none() {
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
        for operation in resolved {
            self.finish_unresolved_topic(&topic_id);
            self.resolve_topic_send_issue(director, &operation);
        }
        for (revision, disposition) in confirmed {
            self.finish_local_director_topic(&topic_id);
            self.clear_topic_draft_after_send(&topic_id, revision);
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
        if self.topic_read_only() {
            return;
        }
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
        let route = if topic.v2 {
            let Some(route) = self.director_send_route(&topic) else {
                return;
            };
            route
        } else {
            let Some(scope) = topic.project_scope() else {
                return;
            };
            TopicSendRoute::Legacy(scope)
        };
        submission.topic = Some((route, topic.id, operation_id));
        self.queue(Work::Send(submission));
    }

    pub(in crate::app) fn complete_topic_send(
        &mut self,
        target: (TopicSendRoute, TopicId, String),
        revision: Option<u64>,
        result: OperationResult<Disposition>,
        refresh: bool,
    ) {
        let (route, id, operation_id) = target;
        // Evidence from a retired (or not yet revalidated) epoch belongs to
        // the original operation, but must not schedule reads from its route.
        if refresh {
            match &route {
                TopicSendRoute::Legacy(scope) => {
                    self.request_topic_history(scope.clone(), id.clone(), false);
                }
                TopicSendRoute::Director { scope, .. } => {
                    if result.is_ok() || matches!(result, Err(OperationError::Unconfirmed(_))) {
                        self.request_director_history(scope.director_id.clone(), id.clone(), false);
                    }
                    self.load_director_topics(&scope.director_id);
                }
            }
        }
        if matches!(route, TopicSendRoute::Director { .. }) && result.is_ok() {
            self.finish_local_director_topic(&id);
        }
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
            Err(OperationError::Unconfirmed(error)) => {
                if let Some(revision) = revision {
                    self.desk
                        .topics
                        .unconfirmed
                        .entry(id.clone())
                        .or_default()
                        .push(TopicSendCheck {
                            scope: route.scope().clone(),
                            operation: operation_id.clone(),
                            revision,
                        });
                }
                if matches!(
                    route,
                    TopicSendRoute::Director {
                        create: Some(_),
                        ..
                    }
                ) {
                    self.move_to_unresolved_topic(&id);
                }
                self.recovery(
                    RecoveryOrigin::TopicSend(route.scope().director_id.clone(), operation_id.clone()),
                    Severity::Error,
                    "Discussion send not confirmed",
                    format!(
                        "{error}\n\nDirector ID: {}\nTopic ID: {}\nOperation ID: {operation_id}\n\nInspect this discussion. Demi did not retry.",
                        route.scope().director_id, id.0
                    ),
                );
            }
            Err(error) => self.desk_write_error(
                "discussion send",
                route.scope().director_id.clone(),
                error,
                "",
            ),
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
                if let Some(lead) = topic.return_lead
                    && self.desk_verified_lead(&topic.director, &lead)
                {
                    self.load_desk_topics(&lead);
                    let selected = (!self.is_local_director_topic(&topic.id))
                        .then_some(RowId::Topic(topic.id));
                    self.desk_open(Page::Overview(lead), selected, true);
                } else {
                    let row = if self.is_local_director_topic(&topic.id) {
                        RowId::General(topic.director)
                    } else {
                        RowId::Topic(topic.id)
                    };
                    self.open_project_desk();
                    self.desk.select(Some(row));
                }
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
        if topic.lead.as_ref().is_some_and(|lead| {
            self.desk_requests(&topic.director, Some(lead))
                .iter()
                .any(|row| row.id == RowId::Decision(id.clone()))
        }) {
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
        let title = topic.lead.as_ref().map_or_else(
            || topic.subject.clone(),
            |lead| format!("{} / {}", self.desk_agent_label(lead, 20), topic.subject),
        );
        let read_only = self.topic_read_only();
        let badge = if read_only {
            "Read only".into()
        } else {
            format!("Topic {}", topic_tag(&topic.id))
        };
        self.desk_line(frame, take_rows(&mut area, 1), &title, &badge, false, None);
        let mut painted_decision = None;
        if area.height > 4 {
            let decisions = topic.lead.as_ref().map_or_else(Vec::new, |lead| {
                self.desk_requests(&topic.director, Some(lead))
            });
            let label = match decisions.len() {
                0 if topic.return_lead.is_none() => "Esc desk".into(),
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
            let address = if read_only {
                format!("History with {root_name}")
            } else {
                format!("To {root_name} · same session")
            };
            self.desk_line(frame, part, &address, &label, false, None);
        }
        if area.is_empty() {
            return true;
        }
        let local_hint = (topic.v2 && self.is_local_director_topic(&topic.id))
            .then(|| self.local_director_topic_hint(&topic));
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
                if let Some(hint) = local_hint {
                    hint
                } else if history.ready {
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
