//! Quiet Chat is a projection of a single transcript. Desired-state writes
//! require a confirmed read baseline and a deliberately selected painted row.
use std::collections::{BTreeSet, HashMap, HashSet};

use demi_protocol::acp::{ContentBlock, SessionUpdate};
use demi_protocol::agent::{AgentRow, Lifecycle, ReportOutcome, Role, RunStatus};
use demi_protocol::chat::{
    ChatBlockKey, ChatBlockKind, ChatLeadState, ChatStateParams, ChatStateV2 as ChatState,
    ChatTopicLinkV2 as ChatTopicLink, SetChatBlockSeenParams, SetChatPresentationParams,
};
use demi_protocol::event::TranscriptEntry;
use demi_protocol::ids::{AgentId, DeliveryId};
use demi_protocol::meta::DemiMeta;
use demi_render::model::{Item, ItemBody, ItemId};
use demi_render::view::{GeneralLink, fold_marker};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};

use super::board::safe_inline;
use super::message::{RecoveryOrigin, Severity};
use super::{App, Focus, Hydration, Link, OperationError, OperationResult};
use crate::worker::{ChatStateRequest, Work};

const INDEXED: ItemId = 1 << 63;

struct ConfirmedLead {
    receipt: DeliveryId,
    report_outcome: Option<ReportOutcome>,
}

enum FoldState {
    Confirmed(Option<bool>, Option<ConfirmedLead>),
    /// Preserve the fold on screen without allowing another write from it.
    Uncertain(Option<bool>),
}

impl FoldState {
    fn seen(&self) -> Option<bool> {
        match self {
            Self::Confirmed(seen, _) | Self::Uncertain(seen) => *seen,
        }
    }

    fn report_outcome(&self) -> Option<ReportOutcome> {
        match self {
            Self::Confirmed(_, Some(lead)) => lead.report_outcome,
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Chat {
    pub(super) visit: u64,
    ready: bool,
    refresh: bool,
    due: BTreeSet<ChatBlockKey>,
    states: HashMap<ChatBlockKey, FoldState>,
    pub(super) keys: HashMap<ItemId, ChatBlockKey>,
    // Opening keys are lookup-only; they never become durable read targets.
    topic_openings: HashSet<ChatBlockKey>,
    topic_links: HashMap<ChatBlockKey, ChatTopicLink>,
    pub(super) lead: Option<ChatLeadState>,
    pub(super) all_activity: bool,
    explicit: Option<ChatBlockIntent>,
    presentation: Option<SetChatPresentationParams>,
    presentation_needs_refresh: bool,
    writing: bool,
    painted: Option<(ItemId, SetChatBlockSeenParams)>,
    painted_link: Option<(ItemId, usize, GeneralLink)>,
    indicators: Vec<PaintedChatIndicator>,
}

#[derive(PartialEq, Clone)]
struct PaintedChatIndicator {
    item: ItemId,
    area: Rect,
    viewport: Rect,
    scroll: usize,
    visit: u64,
    all_activity: bool,
    target: IndicatorTarget,
}

#[derive(PartialEq, Clone)]
enum IndicatorTarget {
    // Correspondence is view state only. A local marker carries no RPC target.
    Local { collapsed: bool },
    Seen(SetChatBlockSeenParams),
}

impl IndicatorTarget {
    fn collapsed(&self) -> bool {
        match self {
            Self::Local { collapsed } => *collapsed,
            Self::Seen(params) => !params.seen,
        }
    }
}

pub(super) struct ChatIndicatorPress {
    indicator: PaintedChatIndicator,
    pane: Focus,
    focused_item: Option<ItemId>,
}

enum ChatBlockIntent {
    Keyboard((ItemId, SetChatBlockSeenParams)),
    Indicator(PaintedChatIndicator),
}

impl ChatBlockIntent {
    fn into_params(self) -> Option<SetChatBlockSeenParams> {
        match self {
            Self::Keyboard((_, params))
            | Self::Indicator(PaintedChatIndicator {
                target: IndicatorTarget::Seen(params),
                ..
            }) => Some(params),
            Self::Indicator(_) => None,
        }
    }
}

fn assistant_keys(entries: &[TranscriptEntry]) -> HashMap<ItemId, ChatBlockKey> {
    let mut unique = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let SessionUpdate::AgentMessageChunk(chunk) = &entry.update else {
            continue;
        };
        let markable = matches!(&chunk.content, ContentBlock::Text(t) if !t.text.trim().is_empty());
        if let Some(key) = chunk
            .message_id
            .as_ref()
            .and_then(|id| ChatBlockKey::from_transcript(ChatBlockKind::Assistant, id.to_string()))
        {
            // Count nontext siblings too: a shared ID cannot identify a single part.
            unique
                .entry(key)
                .and_modify(|slot| *slot = None)
                .or_insert(markable.then_some(index as ItemId));
        }
    }
    unique
        .into_iter()
        .filter_map(|(key, id)| Some((id?, key)))
        .collect()
}

/// The journal annotation only selects which exact user keys to ask about.
/// Like an ordinary owner prompt, it stays visible without a ledger witness.
fn topic_opening_keys(entries: &[TranscriptEntry]) -> HashSet<ChatBlockKey> {
    entries
        .iter()
        .filter_map(|entry| {
            let SessionUpdate::UserMessageChunk(chunk) = &entry.update else {
                return None;
            };
            let meta = DemiMeta::read(chunk.meta.as_ref());
            if !matches!(&chunk.content, ContentBlock::Text(t) if !t.text.trim().is_empty())
                || meta.topic_origin.is_some() == meta.topic_origin_v2.is_some()
            {
                return None;
            }
            ChatBlockKey::from_transcript(
                ChatBlockKind::User,
                chunk.message_id.as_ref()?.to_string(),
            )
        })
        .collect()
}

fn confirmed_topic_links(
    request: &ChatStateParams,
    links: Vec<ChatTopicLink>,
) -> impl Iterator<Item = (ChatBlockKey, ChatTopicLink)> {
    let mut unique = HashMap::new();
    for link in links {
        if request.keys.contains(&link.key)
            && matches!(
                link.key.kind,
                ChatBlockKind::User | ChatBlockKind::Assistant
            )
        {
            let key = link.key.clone();
            let value = (link.link.scope.director_id == request.id).then_some(link);
            unique
                .entry(key)
                .and_modify(|slot| *slot = None)
                .or_insert(value);
        }
    }
    unique
        .into_iter()
        .filter_map(|(key, link)| Some((key, link?)))
}

impl App {
    pub(super) fn chat_all_activity(&self) -> bool {
        self.selected == self.transcript.agent && self.chat.all_activity
    }

    pub(super) fn chat_transcript_selected(&self) -> bool {
        self.selected.is_some() && self.selected == self.transcript.agent
    }

    pub(super) fn configure_chat(&mut self, agent: &AgentRow, width: usize) {
        let children = self.chat_child_labels(&agent.id);
        let director = agent.role == Role::Director && agent.parent_id.is_none();
        let all = self.chat_all_activity();
        let labels = if director && !all {
            children
                .keys()
                .map(|id| (id.clone(), self.agent_label(id, width.min(30))))
                .collect()
        } else {
            HashMap::new()
        };
        self.transcript.view.set_director_conversation(director);
        self.transcript.view.set_coordination_labels(labels);
        self.transcript.view.defer_local_markers(!self.chat.ready);
        self.transcript
            .view
            .general_scope(Some((&agent.id, &agent.name, children, all)));
    }

    pub(super) fn reset_chat(&mut self) {
        self.transcript.view.set_report_outcomes(HashMap::new());
        self.chat = Chat {
            visit: self.chat.visit.wrapping_add(1),
            refresh: true,
            all_activity: self
                .transcript
                .agent
                .as_ref()
                .and_then(|id| self.last_chat_presentation.get(id))
                .copied()
                .unwrap_or(false),
            ..Chat::default()
        };
    }

    pub(super) fn refresh_chat(&mut self) {
        self.chat.refresh = true;
    }

    pub(super) fn chat_layout_write_pending(&self) -> bool {
        self.chat.writing || self.chat.presentation.is_some()
    }

    pub(super) fn cancel_chat_block_intent(&mut self) {
        self.chat.explicit = None;
    }

    pub(super) fn cancel_chat_intent(&mut self) {
        self.cancel_older_step();
        self.cancel_chat_block_intent();
        self.chat.presentation = None;
        self.project_layout_only();
    }

    pub(super) fn invalidate_chat_paint(&mut self) {
        self.chat.painted = None;
        self.chat.painted_link = None;
        self.chat.indicators.clear();
    }

    pub(super) fn discard_indicator_intent(&mut self) {
        if matches!(self.chat.explicit, Some(ChatBlockIntent::Indicator(_))) {
            self.chat.explicit = None;
        }
    }

    fn chat_child_labels(&self, id: &AgentId) -> HashMap<AgentId, String> {
        self.agents
            .iter()
            .filter(|row| row.role == Role::Worker && row.parent_id.as_ref() == Some(id))
            .map(|row| (row.id.clone(), row.name.clone()))
            .collect()
    }

    pub(super) fn chat_tree_changed(&mut self) {
        if self.chat.lead.is_some() && !self.quiet_report_lane() {
            self.install_chat_blocks();
        }
        if self.chat_transcript_selected()
            && self.transcript.agent.as_ref().is_some_and(|id| {
                let children = self.chat_child_labels(id);
                self.transcript
                    .view
                    .chat_child_labels()
                    .map_or_else(|| !children.is_empty(), |painted| painted != &children)
            })
        {
            // Labels can reflow without changing the historical fold keys.
            self.cancel_chat_block_intent();
            self.project_layout_only();
        }
    }

    pub(super) fn rebuild_chat_keys(&mut self) {
        let Some(id) = self.transcript.agent.as_ref() else {
            return;
        };
        let entries = self.transcript.model.entries();
        self.chat.topic_openings = if self
            .agents
            .iter()
            .any(|row| &row.id == id && row.role == Role::Director && row.parent_id.is_none())
        {
            topic_opening_keys(entries)
        } else {
            HashSet::new()
        };
        self.chat.keys = assistant_keys(entries);
        self.chat.keys.extend(
            self.transcript
                .view
                .child_source_keys(id)
                .map(|(item, key)| (item, key.clone())),
        );
        self.chat.due.extend(
            self.chat
                .keys
                .values()
                .chain(&self.chat.topic_openings)
                .filter(|k| !self.chat.states.contains_key(*k))
                .cloned(),
        );
        self.install_chat_blocks();
    }

    fn quiet_report_lane(&self) -> bool {
        self.chat_transcript_selected()
            && !self.chat_all_activity()
            && self.chat.lead.as_ref().is_some_and(|lead| {
                self.selected
                    .as_ref()
                    .is_some_and(|id| self.project_lead_for(&lead.root_id, id).as_ref() == Some(id))
            })
    }

    fn install_chat_blocks(&mut self) {
        let mut folds = HashMap::new();
        let mut report_outcomes = HashMap::new();
        let quiet_report_lane = self.quiet_report_lane();
        self.chat.keys.retain(|id, _| *id < INDEXED);
        for (item, key) in &self.chat.keys {
            let state = self.chat.states.get(key);
            folds.insert(*item, state.and_then(FoldState::seen));
            if quiet_report_lane
                && key.kind == ChatBlockKind::Assistant
                && let Some(outcome) = state.and_then(FoldState::report_outcome)
                && outcome != ReportOutcome::Missing
            {
                report_outcomes.insert(*item, outcome);
            }
        }
        let mut indexed = Vec::new();
        // Only show an indexed copy after the pager has exhausted the source.
        // Never add one beside a loaded source with the same ID, even if the
        // source is mixed or too ambiguous to use for a durable write.
        if let Some(lead) = &self.chat.lead
            && !lead.recent.is_empty()
            && self.transcript.older.is_none()
            && self.chat_transcript_selected()
            && matches!(self.transcript.hydration, Hydration::Ready(_))
            && !self.chat_all_activity()
        {
            // Any unproven/partial message could be an alias of a missing
            // source. In that case no fallback is safe, even for a known ID.
            let known = self
                .transcript
                .model
                .entries()
                .iter()
                .filter_map(|entry| {
                    let SessionUpdate::AgentMessageChunk(chunk) = &entry.update else {
                        return None;
                    };
                    Some(
                        chunk
                            .message_id
                            .as_ref()
                            .map(|id| id.0.as_ref())
                            .filter(|id| {
                                !id.starts_with("gap:")
                                    && !id.starts_with("pi:")
                                    && !id.trim().is_empty()
                            }),
                    )
                })
                .collect::<Option<HashSet<_>>>();
            for entry in &lead.recent {
                let reply = &entry.reply;
                let result = &reply.result;
                if self.transcript.agent.as_ref() != Some(&result.id)
                    || known.as_ref().is_none_or(|known| {
                        match result.source_message_id.as_deref() {
                            Some(source) => known.contains(source),
                            None => !known.is_empty(),
                        }
                    })
                {
                    continue;
                }
                let id = INDEXED | ItemId::from(result.turn);
                let Some(key) =
                    ChatBlockKey::from_transcript(ChatBlockKind::Settlement, reply.id.to_string())
                else {
                    continue;
                };
                self.chat.keys.insert(id, key.clone());
                let state = self.chat.states.get(&key);
                folds.insert(id, state.and_then(FoldState::seen));
                let mut text = result.text.as_str();
                if quiet_report_lane
                    && let Some(expected) = state.and_then(FoldState::report_outcome)
                    && expected != ReportOutcome::Missing
                {
                    let (outcome, body) = ReportOutcome::parse(text);
                    if outcome == expected {
                        text = body;
                    }
                }
                if !self.chat.states.contains_key(&key) {
                    self.chat.due.insert(key);
                }
                let reason = if result.source_message_id.is_some() {
                    "Rich reply unavailable"
                } else {
                    "No verified source"
                };
                let kind = if result.truncated {
                    "indexed excerpt (truncated)"
                } else {
                    "indexed text"
                };
                indexed.push(Item {
                    id,
                    rev: 0,
                    body: ItemBody::IndexedExcerpt {
                        label: format!(
                            "{} · turn {} · {kind}",
                            safe_inline(&result.name),
                            result.turn
                        ),
                        reason: reason.into(),
                        text: text
                            .split('\n')
                            .map(safe_inline)
                            .collect::<Vec<_>>()
                            .join("\n"),
                    },
                });
            }
        }
        indexed.sort_by_key(|item| item.id);
        self.transcript.view.set_indexed_chat_blocks(indexed);
        self.transcript.view.set_chat_blocks(folds);
        self.transcript.view.set_report_outcomes(report_outcomes);
        self.transcript.view.set_topic_links(&self.chat.topic_links);
    }

    pub(super) fn chat_presentation_available(&self) -> bool {
        // Topics display their own exchange history, not the director transcript.
        matches!(self.focus, Focus::Transcript | Focus::Input)
            && self.topic_id().is_none()
            && self.chat_transcript_selected()
            && !self.key_desk_is_open()
    }

    fn can_toggle_chat_presentation(&self) -> bool {
        self.chat_presentation_available() && self.chat_controls_visible()
    }

    pub(super) fn toggle_chat(&mut self) {
        if !self.can_toggle_chat_presentation()
            || self.chat.writing
            || self.chat.presentation.is_some()
        {
            return;
        }
        let Some(id) = self.selected.clone() else {
            return;
        };
        if !self.command_worker_open() {
            self.chat_worker_not_attempted("chat view", id);
            return;
        }
        if self.chat.presentation_needs_refresh {
            self.notice(Severity::Info, "Refreshing chat presentation");
            self.refresh_chat();
            return;
        }
        self.chat.presentation = Some(SetChatPresentationParams {
            id,
            all_activity: !self.chat.all_activity,
        });
        self.project_layout_only();
    }

    pub(super) fn enter_chat_block(&mut self) {
        let Some(item) = self.transcript.view.focused else {
            return;
        };
        if self.transcript.view.general_link(item).is_some() {
            if let Some(painted) = self.visible_general_link()
                && self.chat.painted_link.as_ref() == Some(&painted)
            {
                self.project_layout_only();
                match painted.2 {
                    GeneralLink::Topic(link) => {
                        if !self.open_topic_link_v2(&link.scope, &link.topic_id) {
                            self.notice(Severity::Info, "This topic is no longer available");
                        }
                    }
                    GeneralLink::Lead { director, lead } => {
                        self.open_general_lead_link(&director, lead);
                    }
                }
            }
        } else if self.transcript.view.local_message_fold(item).is_some() {
            if self.chat.indicators.iter().any(|hit| {
                hit.item == item
                    && matches!(hit.target, IndicatorTarget::Local { .. })
                    && self.live_chat_indicator(hit)
            }) {
                self.toggle_local_message(item);
            }
        } else if self.chat.keys.contains_key(&item) {
            self.request_chat_block(item, None);
        } else {
            self.project_layout_only();
            self.transcript.view.toggle_focused();
        }
    }

    fn request_chat_block(&mut self, item: ItemId, hit: Option<PaintedChatIndicator>) {
        if !self.can_use_chat_controls() || self.chat.writing || self.chat.explicit.is_some() {
            return;
        }
        let Some(key) = self.chat.keys.get(&item) else {
            return;
        };
        if !self.command_worker_open() {
            if let Some(id) = self.selected.clone() {
                self.chat_worker_not_attempted("fold state", id);
            }
            return;
        }
        if !matches!(self.chat.states.get(key), Some(FoldState::Confirmed(..))) {
            // Refresh only. A new deliberate action is needed from a
            // newly painted, confirmed state; never replay this intent.
            self.refresh_chat();
            self.notice(Severity::Info, "Checking whether this reply is collapsed");
            return;
        }
        self.chat.explicit = hit
            .map(ChatBlockIntent::Indicator)
            .or_else(|| self.chat.painted.clone().map(ChatBlockIntent::Keyboard))
            .filter(|intent| self.chat_intent_is_painted(intent));
    }

    pub(super) fn capture_chat_selection(&mut self, frame: &mut Frame<'_>) {
        self.chat.painted = self.visible_keyboard_intent();
        self.chat.painted_link = self.visible_general_link();
        self.chat.indicators = if self.can_target_indicator() {
            let view = &self.transcript.view;
            view.fold_indicators()
                .filter_map(|(item, row, cols)| {
                    let viewport = self.hit_rects.transcript_inner;
                    let row = row.checked_sub(view.scroll)?;
                    if row >= usize::from(viewport.height) || cols.end > usize::from(viewport.width)
                    {
                        return None;
                    }
                    let area = Rect::new(
                        viewport.x + cols.start as u16,
                        viewport.y + row as u16,
                        cols.len() as u16,
                        1,
                    );
                    let target = self.indicator_target(item)?;
                    if !self.chat_indicator_uncovered(area)
                        || area.width != 1
                        || frame.buffer_mut()[(area.x, area.y)].symbol()
                            != fold_marker(target.collapsed())
                    {
                        return None;
                    }
                    Some(PaintedChatIndicator {
                        item,
                        area,
                        viewport,
                        scroll: view.scroll,
                        visit: self.chat.visit,
                        all_activity: self.chat.all_activity,
                        target,
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        if self
            .transcript_drag
            .as_ref()
            .and_then(|drag| drag.indicator.as_ref())
            .is_some_and(|press| !self.chat.indicators.contains(&press.indicator))
        {
            self.discard_indicator_drag();
        }
        if let Some(ChatBlockIntent::Indicator(hit)) = &self.chat.explicit
            && (self.focus != Focus::Transcript
                || self.transcript.view.focused != Some(hit.item)
                || !self.chat.indicators.contains(hit))
        {
            self.discard_indicator_intent();
        }
    }

    pub(super) fn press_chat_indicator(&self, at: Position) -> Option<ChatIndicatorPress> {
        let indicator = self
            .chat
            .indicators
            .iter()
            .find(|hit| hit.area.contains(at))?;
        self.live_chat_indicator(indicator)
            .then(|| ChatIndicatorPress {
                indicator: indicator.clone(),
                pane: self.focus,
                focused_item: self.transcript.view.focused,
            })
    }

    pub(super) fn release_chat_indicator(&mut self, press: ChatIndicatorPress, at: Position) {
        let hit = press.indicator;
        if !hit.area.contains(at)
            || press.pane != self.focus
            || press.focused_item != self.transcript.view.focused
            || !self.chat.indicators.contains(&hit)
            || !self.live_chat_indicator(&hit)
        {
            return;
        }
        self.focus = Focus::Transcript;
        self.transcript.view.align_heading = false;
        self.transcript.view.focused = Some(hit.item);
        match hit.target {
            IndicatorTarget::Local { .. } => self.toggle_local_message(hit.item),
            IndicatorTarget::Seen(_) => self.request_chat_block(hit.item, Some(hit)),
        }
    }

    fn toggle_local_message(&mut self, item: ItemId) {
        self.project_layout_only();
        self.transcript.view.toggle(item);
        // Opening a long folded message at the live tail should show its
        // beginning, not move the owner to its last screenful.
        self.transcript.restore_follow_bottom = Some(false);
    }

    fn indicator_target(&self, item: ItemId) -> Option<IndicatorTarget> {
        if let Some(collapsed) = self.transcript.view.local_message_fold(item) {
            // The initial presentation read may still replace the viewport.
            // After it lands no per-message read baseline is needed.
            self.chat
                .ready
                .then_some(IndicatorTarget::Local { collapsed })
        } else {
            self.chat_block_params(item).map(IndicatorTarget::Seen)
        }
    }

    fn chat_intent_is_painted(&self, intent: &ChatBlockIntent) -> bool {
        self.can_use_chat_controls()
            && match intent {
                ChatBlockIntent::Keyboard(painted) => {
                    self.chat.painted.as_ref() == Some(painted)
                        && self.visible_keyboard_intent().as_ref() == Some(painted)
                }
                ChatBlockIntent::Indicator(hit) => {
                    matches!(hit.target, IndicatorTarget::Seen(_))
                        && self.transcript.view.focused == Some(hit.item)
                        && self.chat.indicators.contains(hit)
                        && self.live_chat_indicator(hit)
                }
            }
    }

    fn chat_viewport_available(&self) -> bool {
        !self.hit_rects.transcript_hidden
            && !self.transcript.model_changed
            && self.copied_until.is_none()
            && !self.older_history_pending()
    }

    fn can_target_indicator(&self) -> bool {
        matches!(self.focus, Focus::Input | Focus::Transcript)
            && self.chat_controls_visible()
            && self.chat_viewport_available()
    }

    fn chat_indicator_uncovered(&self, area: Rect) -> bool {
        !self.message.preview().intersects(area)
            && !self
                .hit_rects
                .slash_popup
                .is_some_and(|(popup, _)| popup.intersects(area))
    }

    fn live_chat_indicator(&self, hit: &PaintedChatIndicator) -> bool {
        let view = &self.transcript.view;
        self.can_target_indicator()
            && hit.visit == self.chat.visit
            && hit.all_activity == self.chat.all_activity
            && hit.viewport == self.hit_rects.transcript_inner
            && hit.scroll == view.scroll
            && view.layout_width() == Some(usize::from(hit.viewport.width))
            && self.chat_indicator_uncovered(hit.area)
            && self.indicator_target(hit.item).as_ref() == Some(&hit.target)
            && view.fold_indicators().any(|(item, row, cols)| {
                item == hit.item
                    && row.checked_sub(view.scroll)
                        == Some(usize::from(hit.area.y - hit.viewport.y))
                    && cols
                        == (usize::from(hit.area.x - hit.viewport.x)
                            ..usize::from(hit.area.right() - hit.viewport.x))
            })
    }

    /// The heading is selectable before its read baseline arrives. Distinguish
    /// refresh-only Enter from a confirmed selection without changing layout.
    pub(super) fn pending_heading(&self) -> Option<usize> {
        let view = &self.transcript.view;
        let item = view.focused?;
        let key = self.chat.keys.get(&item)?;
        if matches!(self.chat.states.get(key), Some(FoldState::Confirmed(..))) {
            return None;
        }
        view.chat_heading_row(item)?.checked_sub(view.scroll)
    }

    fn visible_general_link(&self) -> Option<(ItemId, usize, GeneralLink)> {
        if !self.can_use_chat_controls()
            || !self.chat_viewport_available()
            || self.active_topic().is_some()
        {
            return None;
        }
        let view = &self.transcript.view;
        let id = view.focused?;
        let (row, target) = view.general_link(id)?;
        let y = row.checked_sub(view.scroll)?;
        let inner = self.hit_rects.transcript_inner;
        (y < usize::from(inner.height)
            && !inner.is_empty()
            && view.layout_width() == Some(usize::from(inner.width))
            && self.chat_indicator_uncovered(Rect::new(
                inner.x,
                inner.y + y as u16,
                inner.width,
                1,
            )))
        .then(|| (id, y, target.clone()))
    }

    fn visible_keyboard_intent(&self) -> Option<(ItemId, SetChatBlockSeenParams)> {
        if !self.can_use_chat_controls() || !self.chat_viewport_available() {
            return None;
        }
        let view = &self.transcript.view;
        let item = view.focused?;
        let inner = self.hit_rects.transcript_inner;
        let row = view.chat_heading_row(item)?.checked_sub(view.scroll)?;
        if row >= usize::from(inner.height)
            || inner.width == 0
            || self.message.preview().intersects(Rect::new(
                inner.x,
                inner.y + row as u16,
                inner.width,
                1,
            ))
        {
            return None;
        }
        Some((item, self.chat_block_params(item)?))
    }

    fn chat_block_params(&self, item: ItemId) -> Option<SetChatBlockSeenParams> {
        if !self.transcript.view.chat_block_is_selectable(item) {
            return None;
        }
        let key = self.chat.keys.get(&item)?;
        let FoldState::Confirmed(seen, link) = self.chat.states.get(key)? else {
            return None;
        };
        let seen = !seen.unwrap_or(false);
        let id = self.selected.clone()?;
        // We have no normalized message-end row. While a run can still
        // append to its trailing assistant message, don't fold it before
        // its settlement can supply the exact lead receipt.
        if key.kind == ChatBlockKind::Assistant
            && link.is_none()
            && self.agents.iter().any(|row| {
                row.id == id
                    && matches!(row.lifecycle, Lifecycle::Starting | Lifecycle::Running)
                    && !matches!(
                        row.status,
                        RunStatus::Idle | RunStatus::Error | RunStatus::RateLimited
                    )
            })
            && !self
                .transcript
                .model
                .entries()
                .iter()
                .skip(item as usize + 1)
                .any(|entry| {
                    matches!(
                        entry.update,
                        SessionUpdate::AgentMessageChunk(_) | SessionUpdate::UserMessageChunk(_)
                    )
                })
        {
            return None;
        }
        let lead_receipt = link.as_ref().map(|lead| lead.receipt.clone());
        if key.kind == ChatBlockKind::Settlement && lead_receipt.is_none() {
            return None;
        }
        Some(SetChatBlockSeenParams {
            id,
            key: key.clone(),
            seen,
            lead_receipt,
        })
    }

    pub(super) fn chat_command_worker_closed(&mut self) {
        // Admitted writes already have typed receipts. Drop queued writes,
        // not cached folds.
        if let Some(params) = self
            .chat
            .explicit
            .take()
            .and_then(ChatBlockIntent::into_params)
        {
            self.chat_worker_not_attempted("fold state", params.id);
        }
        if let Some(params) = self.chat.presentation.take() {
            self.chat_worker_not_attempted("chat view", params.id);
        }
    }

    fn chat_worker_not_attempted(&mut self, operation: &'static str, id: AgentId) {
        self.chat_operation_error(
            operation,
            id,
            OperationError::NotAttempted("Host worker unavailable".into()),
            "",
        );
    }

    pub(super) fn chat_work(&mut self) -> Option<Work> {
        if let Some(intent) = self.chat.explicit.take()
            && !self.chat.writing
            && self.chat_intent_is_painted(&intent)
            && let Some(params) = intent.into_params()
        {
            self.chat.writing = true;
            self.project_layout_only();
            return Some(Work::SetChatBlockSeen(params));
        }
        if let Some(params) = self.chat.presentation.take()
            && self.can_toggle_chat_presentation()
            && self.selected.as_ref() == Some(&params.id)
        {
            self.chat.writing = true;
            return Some(Work::SetChatPresentation(params));
        }
        if !self.chat_transcript_selected()
            || !matches!(self.transcript.hydration, Hydration::Ready(_))
            || self.transcript.model_changed
            || self.link.state != Link::Up
        {
            return None;
        }
        let refresh = std::mem::take(&mut self.chat.refresh);
        // The existing director Row notification re-queries exact assistant
        // keys after settlement, even if streaming already loaded their folds.
        let keys_now: HashSet<_> = self
            .chat
            .keys
            .values()
            .chain(&self.chat.topic_openings)
            .collect();
        if refresh {
            self.chat
                .due
                .extend(keys_now.iter().map(|&key| key.clone()));
        }
        self.chat.due.retain(|key| keys_now.contains(key));
        if !refresh && self.chat.due.is_empty() {
            return None;
        }
        let keys = (0..demi_protocol::chat::MAX_CHAT_KEYS)
            .map_while(|_| self.chat.due.pop_first())
            .collect();
        Some(Work::ChatState(ChatStateRequest {
            visit: self.chat.visit,
            params: ChatStateParams {
                id: self.transcript.agent.clone()?,
                keys,
            },
        }))
    }

    pub(super) fn chat_state_loaded(
        &mut self,
        request: ChatStateRequest,
        mut result: Result<ChatState, String>,
    ) {
        if self.chat.visit != request.visit
            || self.link.state != Link::Up
            || self.selected.as_ref() != Some(&request.params.id)
            || self.transcript.agent.as_ref() != Some(&request.params.id)
        {
            return;
        }
        // A failed or incomplete answer cannot confirm a previously painted
        // heading. Keep the old fold visible until its exact key is answered.
        self.dirty = true;
        for key in &request.params.keys {
            if let Some(fold) = self.chat.states.get_mut(key) {
                *fold = FoldState::Uncertain(fold.seen());
            }
        }
        // Each response replaces evidence for these exact keys, including
        // absent/uncertain links; it cannot classify other loaded rows.
        let mut topic_links = std::mem::take(&mut self.chat.topic_links);
        topic_links.retain(|key, _| !request.params.keys.contains(key));
        if let Ok(state) = &mut result {
            topic_links.extend(confirmed_topic_links(
                &request.params,
                std::mem::take(&mut state.topic_links),
            ));
        }
        self.chat.topic_links = topic_links;
        let Ok(state) = result else {
            self.install_chat_blocks();
            return;
        };
        let first = !self.chat.ready;
        self.apply_chat_presentation(state.all_activity);
        self.chat.ready = true;
        self.chat.presentation_needs_refresh = false;

        // Page boundaries are not identity boundaries. Recheck older pages
        // when the daemon reports a new lane or settlement, even when no
        // source reuse is visible in the bounded fallback excerpts.
        let snapshot = |lead: &ChatLeadState| (lead.root_id.clone(), lead.through_turn);
        if self.chat.lead.as_ref().map(snapshot) != state.lead.as_ref().map(snapshot) {
            for (key, fold) in &mut self.chat.states {
                if matches!(
                    key.kind,
                    ChatBlockKind::Assistant | ChatBlockKind::Settlement
                ) {
                    *fold = FoldState::Uncertain(fold.seen());
                    self.chat.due.insert(key.clone());
                }
            }
        }
        self.chat.lead = state.lead;
        for block in state.blocks {
            if request.params.keys.contains(&block.key) {
                self.chat.due.remove(&block.key);
                self.chat.states.insert(
                    block.key,
                    FoldState::Confirmed(
                        block.seen,
                        block.link.map(|link| ConfirmedLead {
                            receipt: link.id,
                            report_outcome: link.report_outcome,
                        }),
                    ),
                );
            }
        }
        self.install_chat_blocks();
        if first
            && self
                .transcript_context
                .contains_key(&(request.params.id, self.chat.all_activity))
        {
            self.restore_chat_context(self.chat.all_activity);
        }
    }

    pub(super) fn chat_seen_done(
        &mut self,
        params: SetChatBlockSeenParams,
        result: OperationResult<()>,
    ) {
        self.chat.writing = false;
        if self.selected.as_ref() == Some(&params.id)
            && self.transcript.agent.as_ref() == Some(&params.id)
            && !matches!(&result, Err(OperationError::NotAttempted(_)))
        {
            if result.is_ok() {
                // Preserve the painted heading if it is still the selection.
                // An acknowledgment from an earlier visit must not make a new
                // viewport stop following its tail.
                if self
                    .transcript
                    .view
                    .focused
                    .and_then(|item| self.chat.keys.get(&item))
                    == Some(&params.key)
                {
                    self.transcript.restore_follow_bottom = Some(false);
                }
                if let Some(FoldState::Confirmed(seen, _)) = self.chat.states.get_mut(&params.key) {
                    *seen = Some(params.seen);
                }
                self.install_chat_blocks();
            } else if let Some(state) = self.chat.states.get_mut(&params.key) {
                // A refusal can mean the painted link is stale even though
                // this command definitely did not change it.
                *state = FoldState::Uncertain(state.seen());
                self.install_chat_blocks();
            }
            self.refresh_chat();
        }
        if let Err(error) = result {
            self.chat_operation_error(
                "fold state",
                params.id,
                error,
                "Check whether the block is collapsed before changing it again.",
            );
        }
        self.project_layout_only();
        self.dirty = true;
    }

    pub(super) fn chat_presentation_done(
        &mut self,
        params: SetChatPresentationParams,
        result: OperationResult<()>,
    ) {
        self.chat.writing = false;
        if self.selected.as_ref() == Some(&params.id)
            && self.transcript.agent.as_ref() == Some(&params.id)
            && !matches!(&result, Err(OperationError::NotAttempted(_)))
        {
            if result.is_ok() {
                self.apply_chat_presentation(params.all_activity);
            } else {
                self.chat.presentation_needs_refresh = true;
            }
            self.refresh_chat();
        }
        if let Err(error) = result {
            self.chat_operation_error(
                "chat view",
                params.id,
                error,
                "Check the current chat view before switching again.",
            );
        }
        self.dirty = true;
    }

    pub(super) fn chat_operation_error(
        &mut self,
        operation: &'static str,
        id: AgentId,
        error: OperationError,
        check: &str,
    ) {
        let name = safe_inline(&self.agent_name(&id));
        let mut title = format!("{operation} update for {name}");
        title[..1].make_ascii_uppercase();
        match error {
            OperationError::NotAttempted(reason) => self.notice(
                Severity::Warning,
                format!("{title} not attempted: {}", safe_inline(&reason)),
            ),
            OperationError::Refused(reason) => self.notice(
                Severity::Warning,
                format!("{title} refused: {}", safe_inline(&reason)),
            ),
            OperationError::Unconfirmed(reason) => self.recovery(
                RecoveryOrigin::Mutation(operation, id),
                Severity::Warning,
                format!("{title} not confirmed"),
                format!(
                    "{title} was not confirmed: {}. {check} Demi did not retry.",
                    safe_inline(&reason)
                ),
            ),
        }
    }

    fn apply_chat_presentation(&mut self, all_activity: bool) {
        if self.chat.all_activity != all_activity {
            self.cancel_older_step();
            let is_correspondence = |items: &[Item], id: ItemId| {
                items
                    .get(id as usize)
                    .is_some_and(|item| matches!(item.body, ItemBody::AgentMail { .. }))
            };
            let view = &self.transcript.view;
            let local_folds = self.chat.ready.then(|| {
                view.expanded
                    .iter()
                    .copied()
                    .filter(|&id| is_correspondence(&view.items, id))
                    .collect::<Vec<_>>()
            });
            // A newly hydrated default view has not yet been visited.
            if self.chat.ready {
                self.save_chat_context();
                if let Some(id) = self.transcript.agent.clone()
                    && let Some(mut context) = self
                        .transcript_context
                        .get(&(id.clone(), self.chat.all_activity))
                        .cloned()
                {
                    // Keep the logical place on the first switch, but don't turn
                    // a Quiet preview into expanded All details, or vice versa.
                    // Later visits restore that mode's own folds and anchor.
                    context.expanded.retain(|fold| !fold.mode_local);
                    self.transcript_context
                        .entry((id, all_activity))
                        .or_insert(context);
                }
            }
            self.chat.all_activity = all_activity;
            self.install_chat_blocks();
            self.restore_chat_context(all_activity);
            if let Some(folds) = local_folds {
                // A presentation changes the surrounding rows, not the
                // correspondence itself. Keep the current folds even when
                // restoring a previously visited presentation's viewport.
                let view = &mut self.transcript.view;
                view.expanded
                    .retain(|&id| !is_correspondence(&view.items, id));
                view.expanded.extend(folds);
            }
            self.transcript_drag = None;
            self.project_layout_only();
        }
        if let Some(id) = self.transcript.agent.clone() {
            self.last_chat_presentation.insert(id, all_activity);
        }
    }

    pub(super) fn save_chat_context(&mut self) {
        if let Some(id) = self.transcript.agent.as_ref()
            && !self.transcript.view.items.is_empty()
            && self.agents.iter().any(|row| &row.id == id)
            && self.transcript.restore_follow_bottom.is_none()
        {
            self.transcript_context.insert(
                (id.clone(), self.chat.all_activity),
                super::TranscriptContext::capture(
                    &self.transcript.view,
                    self.transcript.model.entries(),
                    &self.chat.keys,
                    self.transcript.previous_max,
                ),
            );
        }
    }

    pub(super) fn restore_chat_context(&mut self, all_activity: bool) {
        self.transcript.restore_anchor = None;
        if let Some(id) = self.transcript.agent.clone()
            && (self.chat.ready
                || !self
                    .transcript_context
                    .get(&(id.clone(), all_activity))
                    .is_some_and(super::TranscriptContext::waits_for_index))
            && let Some(context) = self.transcript_context.remove(&(id, all_activity))
        {
            let (follow, anchor) = context.restore(
                &mut self.transcript.view,
                self.transcript.model.entries(),
                &self.chat.keys,
            );
            self.transcript.restore_follow_bottom = Some(follow);
            self.transcript.restore_anchor = anchor;
        } else {
            self.transcript.view.align_heading = false;
            self.transcript.view.focused = None;
            self.transcript.view.expanded.clear();
            self.transcript.restore_follow_bottom = Some(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use demi_protocol::acp::{
        Content, ContentChunk, MessageId, TextContent, ToolCall, ToolCallContent, ToolCallStatus,
    };
    use demi_protocol::ids::Timestamp;
    use demi_protocol::meta::{DemiMeta, Origin, ProjectResultProvenance};
    use demi_render::view::TranscriptView;

    fn source_keys(entries: &[TranscriptEntry], owner: &AgentId) -> HashMap<ItemId, ChatBlockKey> {
        let mut keys = assistant_keys(entries);
        keys.extend(
            TranscriptView::from_entries(entries)
                .child_source_keys(owner)
                .map(|(id, key)| (id, key.clone())),
        );
        keys
    }

    fn message(user: bool, id: &str, meta: DemiMeta) -> TranscriptEntry {
        // Identical text across all roles cannot establish a dispatch or reply.
        let mut metadata = None;
        meta.write(&mut metadata);
        let chunk = ContentChunk::new(ContentBlock::Text(TextContent::new("Same text")))
            .message_id(MessageId::new(id))
            .meta(metadata);
        TranscriptEntry {
            at: Timestamp(1),
            update: if user {
                SessionUpdate::UserMessageChunk(chunk)
            } else {
                SessionUpdate::AgentMessageChunk(chunk)
            },
        }
    }

    #[test]
    fn hinted_topic_openings_are_lookup_only_and_links_require_exact_requested_keys() {
        use demi_protocol::topics::{TopicLink, TopicScope};
        let root = AgentId::from("selected");
        let opening = ChatBlockKey::from_transcript(ChatBlockKind::User, "opening".into()).unwrap();
        let answer =
            ChatBlockKey::from_transcript(ChatBlockKind::Assistant, "answer".into()).unwrap();
        let link = TopicLink {
            scope: TopicScope {
                director_id: root.clone(),
                lead_id: "lead".into(),
            },
            topic_id: "topic".into(),
            operation_id: "operation".into(),
        };
        let hint = DemiMeta {
            origin: Some(Origin::Human),
            topic_origin: Some(link.clone()),
            ..Default::default()
        };
        let entries = [
            message(true, "opening", hint.clone()),
            message(true, "gap:older", hint),
            message(false, "answer", DemiMeta::default()),
        ];
        assert_eq!(topic_opening_keys(&entries), [opening.clone()].into());
        assert_eq!(source_keys(&entries, &root), [(2, answer.clone())].into());
        let request = ChatStateParams {
            id: root,
            keys: vec![opening.clone(), answer.clone()],
        };
        let claim = |key| ChatTopicLink {
            key,
            link: link.clone().into(),
            title: "Exact topic".into(),
        };
        let forged =
            claim(ChatBlockKey::from_transcript(ChatBlockKind::User, "adjacent".into()).unwrap());
        let mut foreign = claim(answer.clone());
        foreign.link.scope.director_id = "wrong".into();
        let opening_claim = claim(opening.clone());
        let answer_claim = claim(answer.clone());
        assert_eq!(
            confirmed_topic_links(
                &request,
                vec![opening_claim.clone(), answer_claim.clone(), forged]
            )
            .collect::<HashMap<_, _>>(),
            [
                (opening.clone(), opening_claim.clone()),
                (answer, answer_claim.clone())
            ]
            .into(),
        );
        assert_eq!(
            confirmed_topic_links(&request, vec![opening_claim.clone(), foreign, answer_claim])
                .collect::<Vec<_>>(),
            [(opening, opening_claim)],
        );
    }

    #[test]
    fn first_activity_switch_seeds_focus_without_inheriting_read_expansions() {
        use crate::app::test_support::row;
        use crate::app::{Snapshot, Transcript};
        use demi_protocol::acp::{ImageContent, ToolKind};
        use ratatui::{Terminal, backend::TestBackend};

        let tool = |id: &'static str, kind: ToolKind, status, content| TranscriptEntry {
            at: Timestamp(1),
            update: SessionUpdate::ToolCall(
                ToolCall::new(id, id)
                    .kind(kind)
                    .status(status)
                    .content(content),
            ),
        };
        let entries = vec![
            tool(
                "read screenshot.png",
                ToolKind::Read,
                ToolCallStatus::Completed,
                vec![ToolCallContent::Content(Content::new(ContentBlock::Image(
                    ImageContent::new(
                        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==",
                        "image/png",
                    ),
                )))],
            ),
            tool(
                "read not-finished.png",
                ToolKind::Read,
                ToolCallStatus::InProgress,
                vec![],
            ),
            tool("bash", ToolKind::Execute, ToolCallStatus::Completed, vec![]),
        ];
        for from_all in [false, true] {
            let mut director = row("director");
            director.role = Role::Director;
            let mut app = App::default();
            app.link.state = Link::Up;
            app.link.connected = true;
            app.apply_snapshot(Ok(Snapshot {
                primary_director_id: Some(director.id.clone()),
                agents: vec![director],
                ..Snapshot::default()
            }));
            app.transcript.agent = app.selected.clone();
            app.transcript.hydration = Hydration::Ready(None);
            app.transcript.model = Transcript::from_entries(entries.clone());
            app.transcript.reset_entries();
            app.chat.ready = true;
            app.chat.all_activity = from_all;
            app.focus = Focus::Transcript;
            app.transcript.view.focused = Some(0);
            app.transcript.view.expanded.extend([0, 1, 2]);

            let mut term = Terminal::new(TestBackend::new(54, 28)).unwrap();
            term.draw(|frame| app.draw(frame)).unwrap();
            app.apply_chat_presentation(!from_all);
            assert_eq!(app.transcript.view.focused, Some(0));
            assert_eq!(app.transcript.view.expanded, [2].into());
            term.draw(|frame| app.draw(frame)).unwrap();
            app.apply_chat_presentation(from_all);
            assert_eq!(app.transcript.view.expanded, [0, 1, 2].into());
        }
    }

    #[test]
    fn local_mail_marker_uses_the_painted_presentation_not_a_pending_initial_view() {
        use crate::app::test_support::row;
        use crate::app::{Snapshot, Transcript};
        use ratatui::{Terminal, backend::TestBackend};

        let mut director = row("director");
        director.role = Role::Director;
        let mut app = App::default();
        app.link.state = Link::Up;
        app.link.connected = true;
        app.apply_snapshot(Ok(Snapshot {
            primary_director_id: Some(director.id.clone()),
            agents: vec![director],
            ..Snapshot::default()
        }));
        app.transcript.agent = app.selected.clone();
        app.transcript.hydration = Hydration::Ready(None);
        let mut entry = message(
            true,
            "mail",
            DemiMeta {
                origin: Some(Origin::Agent),
                ..Default::default()
            },
        );
        let SessionUpdate::UserMessageChunk(chunk) = &mut entry.update else {
            unreachable!()
        };
        chunk.content = ContentBlock::Text(TextContent::new(
            demi_protocol::envelope::format_agent_message(
                "Scout",
                &AgentId::from("scout"),
                "First line.\n\nAnother paragraph.",
            ),
        ));
        app.transcript.model = Transcript::from_entries(vec![entry]);
        app.transcript.reset_entries();
        app.rebuild_chat_keys();
        app.focus = Focus::Transcript;
        app.transcript.view.focused = Some(0);
        app.refresh_chat();
        let Some(Work::ChatState(request)) = app.chat_work() else {
            panic!("initial presentation read")
        };
        assert!(request.params.keys.is_empty(), "mail has no durable key");
        let mut terminal = Terminal::new(TestBackend::new(54, 28)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let inner = app.hit_rects.transcript_inner;
        assert_eq!(
            terminal.backend().buffer()[(inner.x + 2, inner.y)].symbol(),
            "S"
        );
        assert!(app.transcript.view.fold_indicators().next().is_none());
        assert!(
            app.press_chat_indicator(Position::new(inner.x + 2, inner.y))
                .is_none()
        );
        app.enter_chat_block();
        assert_eq!(app.transcript.view.local_message_fold(0), Some(false));

        app.chat_state_loaded(
            request,
            Ok(ChatState {
                all_activity: true,
                blocks: vec![],
                topic_links: vec![],
                lead: None,
            }),
        );
        terminal.draw(|f| app.draw(f)).unwrap();
        assert!(app.chat.all_activity);
        let hit = app
            .chat
            .indicators
            .first()
            .expect("fresh local marker")
            .area;
        let at = Position::new(hit.x, hit.y);
        let press = app.press_chat_indicator(at).unwrap();
        app.release_chat_indicator(press, at);
        assert_eq!(app.transcript.view.local_message_fold(0), Some(true));
        assert!(
            app.chat.explicit.is_none(),
            "local fold must not queue a write"
        );
    }

    #[test]
    fn painted_general_link_opens_only_the_exact_topic_without_receipt_or_send() {
        use crate::app::host::{DeskRead, DeskReadResult};
        use crate::app::test_support::row;
        use crate::app::{Snapshot, Transcript};
        use demi_protocol::topics::{ProjectTopic, TopicLink, TopicScope};
        use ratatui::{Terminal, backend::TestBackend};

        let mut director = row("director");
        director.role = Role::Director;
        let mut lead = row("lead");
        lead.parent_id = Some(director.id.clone());
        let mut app = App::default();
        app.link.state = Link::Up;
        app.link.connected = true;
        app.apply_snapshot(Ok(Snapshot {
            primary_director_id: Some(director.id.clone()),
            agents: vec![director, lead],
            ..Snapshot::default()
        }));
        app.transcript.agent = app.selected.clone();
        app.transcript.hydration = Hydration::Ready(None);
        let scope = TopicScope {
            director_id: "director".into(),
            lead_id: "lead".into(),
        };
        let topic = ProjectTopic {
            scope: scope.clone(),
            id: "exact".into(),
            title: "Duplicate title".into(),
        };
        let other = ProjectTopic {
            id: "other".into(),
            ..topic.clone()
        };
        app.desk_read_done(
            DeskRead::Topics(scope.clone()),
            Ok(DeskReadResult::Topics(vec![other, topic.clone()])),
        );
        let link = TopicLink {
            scope,
            topic_id: topic.id.clone(),
            operation_id: "operation".into(),
        };
        let hint = DemiMeta {
            origin: Some(Origin::Human),
            topic_origin: Some(link.clone()),
            ..Default::default()
        };
        app.transcript.model = Transcript::from_entries(vec![
            message(true, "opening", hint),
            message(false, "reply", DemiMeta::default()),
        ]);
        app.transcript.reset_entries();
        app.rebuild_chat_keys();
        app.focus = Focus::Transcript;
        let Some(Work::ChatState(request)) = app.chat_work() else {
            panic!("exact lookup")
        };
        assert_eq!(request.params.keys.len(), 2);
        let response = |confirmed| ChatState {
            all_activity: false,
            blocks: vec![],
            topic_links: if confirmed {
                request
                    .params
                    .keys
                    .iter()
                    .map(|key| ChatTopicLink {
                        key: key.clone(),
                        link: link.clone().into(),
                        title: topic.title.clone(),
                    })
                    .collect()
            } else {
                vec![]
            },
            lead: None,
        };
        let lookup = || ChatStateRequest {
            visit: request.visit,
            params: request.params.clone(),
        };
        let mut terminal = Terminal::new(TestBackend::new(54, 28)).unwrap();
        app.chat_state_loaded(lookup(), Ok(response(true)));
        app.transcript.view.focused = Some(0);
        terminal.draw(|frame| app.draw(frame)).unwrap();
        assert!(app.chat.painted_link.is_some());
        app.chat_state_loaded(lookup(), Ok(response(false)));
        app.enter_chat_block();
        assert!(app.topic_id().is_none()); // The stale paint has no authority.
        app.chat_state_loaded(lookup(), Ok(response(true)));
        app.transcript.view.focused = Some(0);
        terminal.draw(|frame| app.draw(frame)).unwrap();
        app.enter_chat_block();
        assert_eq!(app.topic_id(), Some(&topic.id));
        assert_eq!(app.selected, Some("director".into()));
        assert!(app.pending.is_none() && app.chat.explicit.is_none());
    }

    #[test]
    fn coordination_captions_keep_distinct_lead_tags_and_toggle_cues_after_resize() {
        use crate::app::test_support::row;
        use crate::app::{Snapshot, Transcript};
        use demi_protocol::meta::{CoordinationNotice, CoordinationNoticeKind};
        use ratatui::{Terminal, backend::TestBackend};

        let mut director = row("director");
        director.role = Role::Director;
        let mut east = row("east");
        let mut west = row("west");
        let mut entries = Vec::new();
        for (lead, region, kind) in [
            (&mut east, "east", CoordinationNoticeKind::AnsweredOnce),
            (&mut west, "west", CoordinationNoticeKind::Handback),
        ] {
            lead.name = format!("project-coordination-release-verification-{region}");
            lead.parent_id = Some(director.id.clone());
            entries.push(message(
                true,
                region,
                DemiMeta {
                    origin: Some(Origin::Demi),
                    coordination_notice: Some(CoordinationNotice {
                        director_id: director.id.clone(),
                        lead_id: lead.id.clone(),
                        kind,
                    }),
                    ..Default::default()
                },
            ));
        }
        let mut app = App::default();
        app.link.state = Link::Up;
        app.link.connected = true;
        app.apply_snapshot(Ok(Snapshot {
            primary_director_id: Some(director.id.clone()),
            agents: vec![director, east.clone(), west.clone()],
            ..Default::default()
        }));
        app.transcript.agent = app.selected.clone();
        app.transcript.hydration = Hydration::Ready(None);
        app.transcript.model = Transcript::from_entries(entries);
        app.transcript.reset_entries();

        let mut tags = None;
        let mut initial_labels = None;
        for width in [40, 20, 54, 40] {
            let mut terminal = Terminal::new(TestBackend::new(width, 22)).unwrap();
            terminal.draw(|f| app.draw(f)).unwrap();
            let buffer = terminal.backend().buffer();
            let lines: Vec<String> = (app.hit_rects.transcript_inner.y
                ..app.hit_rects.transcript_inner.bottom())
                .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
                .collect();
            let pair =
                [&east.id, &west.id].map(|id| app.chat_header.tags.get(id).unwrap().to_owned());
            assert_ne!(pair[0], pair[1]);
            assert_eq!(tags.get_or_insert_with(|| pair.clone()), &pair);
            let labels = pair.each_ref().map(|tag| {
                lines
                    .iter()
                    .find(|line| line.contains(tag))
                    .unwrap_or_else(|| panic!("missing {tag}: {lines:?}"))
                    .trim()
                    .to_owned()
            });
            assert_ne!(labels[0], labels[1]);
            assert_eq!(
                lines.iter().filter(|line| line.contains("Space v")).count(),
                2,
                "{lines:?}"
            );
            if width == 40 {
                assert_eq!(
                    initial_labels.get_or_insert_with(|| labels.clone()),
                    &labels
                );
            }
        }
    }

    #[test]
    fn only_an_intact_witnessed_child_wait_gets_a_tool_key() {
        let scope = AgentId::from("selected");
        let child = AgentId::from("child");
        let mut meta = None;
        DemiMeta {
            project_result: Some(ProjectResultProvenance {
                root_id: scope.clone(),
                lead_id: child.clone(),
            }),
            ..Default::default()
        }
        .write(&mut meta);
        let text = ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new(
            "Only an adapter witness makes this text eligible",
        ))));
        let call = |id: &'static str, name: &str, content: Vec<ToolCallContent>| {
            ToolCall::new(id, name)
                .name(name)
                .content(content)
                .status(ToolCallStatus::Completed)
                .meta(meta.clone())
        };
        let entries = [
            call("exact", "wait", vec![text.clone()]),
            call("mixed", "wait", vec![text.clone(), text.clone()]),
            call("generic", "wait", vec![text.clone()]).meta(None),
            call("missing", "wait", vec![]),
            call("other", "result", vec![text.clone()]),
            call("failed", "wait", vec![text.clone()]).status(ToolCallStatus::Failed),
            call("duplicate", "wait", vec![text.clone()]),
            call("duplicate", "wait", vec![text]).meta(None),
        ]
        .into_iter()
        .map(|tool| TranscriptEntry {
            at: Timestamp(1),
            update: SessionUpdate::ToolCall(tool),
        })
        .collect::<Vec<_>>();
        let keys = source_keys(&entries, &scope);
        assert_eq!(
            keys,
            [(
                0,
                ChatBlockKey::from_transcript(ChatBlockKind::ChildTool, "exact".into()).unwrap()
            )]
            .into()
        );
        assert!(source_keys(&entries, &child).is_empty());
    }

    #[test]
    fn receipt_keys_require_reply_role_or_typed_child_result_not_page_position() {
        let scope = AgentId::from("selected");
        let child = AgentId::from("child");
        let project_result = ProjectResultProvenance {
            root_id: scope.clone(),
            lead_id: child.clone(),
        };
        let child_meta = DemiMeta {
            origin: Some(Origin::Demi),
            project_result: Some(project_result.clone()),
            ..Default::default()
        };
        let entries = [
            // The first surviving row on a capped/older page can be a reply.
            message(true, "actual-child", child_meta.clone()),
            message(
                true,
                "dispatch",
                DemiMeta {
                    origin: Some(Origin::Director),
                    ..Default::default()
                },
            ),
            message(
                true,
                "parent",
                DemiMeta {
                    origin: Some(Origin::Agent),
                    ..Default::default()
                },
            ),
            message(
                true,
                "owner",
                DemiMeta {
                    origin: Some(Origin::Human),
                    project_result: Some(project_result),
                    ..Default::default()
                },
            ),
            message(true, "pi:older-input", DemiMeta::default()),
            message(false, "actual-assistant", DemiMeta::default()),
            message(true, "mixed-id", child_meta.clone()),
            message(true, "mixed-id", DemiMeta::default()),
            message(true, "gap:child", child_meta),
        ];
        assert_eq!(
            source_keys(&entries, &scope),
            [
                (
                    0,
                    ChatBlockKey::from_transcript(ChatBlockKind::User, "actual-child".into())
                        .unwrap()
                ),
                (
                    5,
                    ChatBlockKey::from_transcript(
                        ChatBlockKind::Assistant,
                        "actual-assistant".into()
                    )
                    .unwrap()
                )
            ]
            .into(),
        );
        assert_eq!(source_keys(&entries, &child).len(), 1);
        assert_eq!(
            source_keys(&entries[5..], &scope)[&0].id,
            "actual-assistant"
        );
    }
}
