//! Transcript layout with per-item line cache, expand/collapse state and row hit-testing.
//! Prewrapped lines and placed item ranges map each screen row to the cached render.
use crate::graphics::{Gfx, Kitty, Placement};
use crate::model::{Item, ItemBody, ItemId, Level};
use crate::project::{self, Activity, Groups, Projection, Scope, SourceIndex};
pub use crate::project::{GeneralLink, SenderColors, fold_marker};
use crate::selection::{CopyRow, Row, selected_text_from};
use crate::theme;
use crate::wrap::{truncate, wrap_rows, wrap_rows_indent};
use demi_protocol::agent::ReportOutcome;
use demi_protocol::chat::{ChatBlockKey, HistoricalTopicBlock};
use demi_protocol::event::TranscriptEntry;
use demi_protocol::ids::AgentId;
use demi_protocol::meta::{CodemodeCall, CodemodeRole};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
    /// A tool, thinking or mail row (header or expanded body): these expand.
    Tool(ItemId),
    Item(ItemId),
}

struct Placed {
    id: ItemId,
    start: usize,
    separator: bool,
    rendered: Arc<Rendered>,
    tool: bool,
    image_read: bool,
    excerpt: bool,
    chat_selectable: bool,
}

impl Placed {
    fn first_row(&self) -> usize {
        self.start - usize::from(self.separator)
    }

    fn end(&self) -> usize {
        self.start + self.rendered.lines.len()
    }

    fn focusable(&self) -> bool {
        self.tool
            || self.excerpt
            || self.chat_selectable
            || self.rendered.key.local_collapsed.is_some()
            || self.general_link().is_some()
    }

    fn general_link(&self) -> Option<&GeneralLink> {
        match &self.rendered.key.projection {
            Projection::Link { target, .. } => Some(target),
            _ => None,
        }
    }

    fn focus_row(&self) -> usize {
        self.start
            + if self.chat_selectable {
                self.rendered.heading
            } else {
                0
            }
    }
}

/// Position relative to a laid-out item, independent of preceding wrap heights.
#[derive(Clone, Copy)]
pub struct ScrollAnchor(ItemId, isize);

impl ScrollAnchor {
    /// Construct an anchor from a stable item ID and its signed row offset.
    pub fn from_parts(item_id: ItemId, row_offset: isize) -> Self {
        Self(item_id, row_offset)
    }

    /// Return the stable item ID and signed row offset represented by this anchor.
    pub fn parts(self) -> (ItemId, isize) {
        (self.0, self.1)
    }
}

/// How far tool, thinking and mail blocks sit right of prose.
pub(crate) const BLOCK_INDENT: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Branch {
    Parent,
    Child,
    LastChild,
}

impl Branch {
    const INDENT: usize = 3;

    /// Exact membership is necessary but not sufficient: don't draw
    /// through unrelated rows, reorder events, or start mid-page.
    fn next(
        connected: &mut Option<CodemodeCall>,
        role: Option<CodemodeRole>,
        following: Option<CodemodeRole>,
    ) -> Option<Self> {
        use CodemodeRole::{Child, Parent};
        let previous = connected.take();
        let (call, branch) = match role? {
            Parent(call) => (call, Self::Parent),
            Child(call) if previous == Some(call) => (call, Self::Child),
            Child(_) => return None,
        };
        if following == Some(Child(call)) {
            *connected = Some(call);
            Some(branch)
        } else {
            (branch == Self::Child).then_some(Self::LastChild)
        }
    }

    fn decorate(self, rows: &mut [Row]) {
        let style = theme::MUTED.not_reversed();
        for (i, row) in rows.iter_mut().enumerate() {
            if self != Self::Parent {
                // Shift copy cells and link fragments with the ink, but
                // never give the tree itself source text or a link.
                row.indent(Self::INDENT);
            }
            let gutter = match (self, i) {
                (Self::Parent, 0) => continue,
                // Continue through the existing two-column body pad.
                (Self::Parent, _) => "│ ",
                (Self::Child, 0) => "├─ ",
                (Self::Child, _) => "│  ",
                (Self::LastChild, 0) => "└─ ",
                (Self::LastChild, _) => "   ",
            };
            row.line.spans[0] = Span::styled(gutter, style);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Key {
    branch: Option<Branch>,
    rev: u64,
    width: usize,
    expanded: bool,
    local_collapsed: Option<bool>,
    show_local_marker: bool,
    chat_seen: Option<Option<bool>>,
    report: Option<ReportOutcome>,
    graphics: Option<Kitty>,
    projection: Projection,
    excerpt_rail: Option<Style>,
    quiet: bool,
}

struct Rendered {
    key: Key,
    lines: Vec<Row>,
    heading: usize,
    /// Physical body rows relative to this item, excluding any UI heading.
    body: std::ops::Range<usize>,
    /// Terminal columns occupied by a projected colored rail, if present.
    gutter: Option<std::ops::Range<usize>>,
    /// Exact columns of the fully painted marker on the message heading row.
    indicator: Option<std::ops::Range<usize>>,
    /// Indexed excerpts and folded summaries are not proof of a full body.
    auto_body: bool,
    /// Images the lines draw (kitty placeholders).
    images: Vec<Arc<Placement>>,
}

/// A complete laid-out message body. Its source rows exclude any UI heading
/// and come from the same render as the physical rows used to paint it.
pub struct VisibleBody<'a> {
    pub rows: Range<usize>,
    pub gutter: Option<&'a Range<usize>>,
    source: &'a [Row],
}

impl VisibleBody<'_> {
    /// Exact logical text of the copy provenance, not proof of paint or coverage.
    pub fn source_text(&self) -> String {
        selected_text_from(self.source, (0, 0), (self.source.len() - 1, usize::MAX))
    }
}

#[derive(Default)]
pub struct TranscriptView {
    pub items: Vec<Item>,
    /// Local folds flipped from their initial state: expanded for tools,
    /// thinking and legacy result mail; collapsed for incoming agent mail.
    pub expanded: HashSet<ItemId>,
    pub focused: Option<ItemId>,
    /// Keyboard navigation pins the heading until the owner scrolls or selects by mouse.
    pub align_heading: bool,
    pub scroll: usize,
    /// Set when the terminal confirmed kitty graphics: images and complete
    /// Mermaid blocks draw as images. `None` keeps text placeholders.
    pub graphics: Option<Kitty>,
    cache: HashMap<ItemId, Arc<Rendered>>,
    // Typed projection evidence stays beside stable transcript item IDs.
    project_activity: HashMap<ItemId, Activity>,
    codemode: HashMap<ItemId, CodemodeRole>,
    project_sources: SourceIndex,
    // Unlike positional item IDs, sender colors survive reset_entries on a history prepend.
    sender_colors: SenderColors,
    historical_topic_blocks: HashMap<ChatBlockKey, HistoricalTopicBlock>,
    general: Option<Scope>,
    director_conversation: bool,
    coordination_labels: HashMap<AgentId, String>,
    /// Durable chat state keyed by item ID; outer presence means selectable,
    /// `Some(true)` means collapsed and `Some(false)` means explicitly expanded.
    /// `None` is mapped but untouched, preserving native/local expansion state.
    chat_blocks: HashMap<ItemId, Option<bool>>,
    report_outcomes: HashMap<ItemId, ReportOutcome>,
    defer_local_markers: bool,
    /// Presentation-only indexed excerpts appended after normalized items in Quiet.
    indexed_chat_blocks: Vec<Item>,
    // Keep references to the last layout even if a model update invalidates
    // cache keys before the next paint. Mouse handling uses the painted rows.
    placed: Vec<Placed>,
    highlighted_row: Option<usize>,
    /// What the placements were last built from.
    stamp: Option<Stamp>,
}

#[derive(PartialEq)]
struct Stamp {
    width: usize,
    graphics: Option<Kitty>,
    focused: Option<ItemId>,
    expanded: HashSet<ItemId>,
    items: Vec<(ItemId, u64)>,
}

/// Where an item sits in the conversation: prose (messages, images) or a
/// tool/thinking/mail block. A blank row separates the two, and sits above and below each owner message;
/// notices sit between without one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Prose,
    Block,
    Project,
    Link,
    Notice,
}

fn class(body: &ItemBody) -> Class {
    match body {
        ItemBody::Tool(_) | ItemBody::Thinking { .. } | ItemBody::Mail(_) => Class::Block,
        ItemBody::AgentMail { .. } => Class::Project,
        ItemBody::Notice { .. } => Class::Notice,
        _ => Class::Prose,
    }
}

/// `lines` (rendered `indent` narrower) moved `indent` columns right; the indent never
/// takes the line's focus highlight.
fn indented(lines: Vec<Row>, indent: usize) -> Vec<Row> {
    if indent == 0 {
        return lines;
    }
    lines
        .into_iter()
        .map(|mut l| {
            let pad = Style::new().not_reversed();
            l.indent(indent);
            l.line.spans[0].style = pad;
            l
        })
        .collect()
}

fn chat_heading(label: &str, seen: bool, width: usize) -> Row {
    Row::image(truncate(
        Line::styled(format!("{} {label}", fold_marker(seen)), theme::MUTED),
        width,
    ))
}

fn native_chat_speaker(item: &Item) -> &str {
    match &item.body {
        ItemBody::Assistant(_) => "Assistant",
        ItemBody::IndexedExcerpt { label, .. } => label,
        ItemBody::Tool(tool) if !tool.name.trim().is_empty() => &tool.name,
        ItemBody::Image(_) => "Image",
        ItemBody::Thinking { .. } => "Thinking",
        ItemBody::Notice { .. } => "Notice",
        ItemBody::Tool(_) => "Tool",
        ItemBody::User(_)
        | ItemBody::DirectorInput(_)
        | ItemBody::Mail(_)
        | ItemBody::AgentMail { .. } => "Message",
    }
}

/// The generated fold heading may be truncated or may wrap. Never make a
/// clipped marker (or any part of a speaker label, gutter or body) actionable.
fn indicator_columns(
    rendered: &project::RenderedRows,
    collapsed: Option<bool>,
) -> Option<std::ops::Range<usize>> {
    let marker = fold_marker(collapsed?);
    let start = rendered.gutter.as_ref().map_or(0, |gutter| gutter.end);
    // Projected headings prepend one gutter span. Never inspect the tool
    // chrome or any transcript body text for a badge.
    let mut cells = rendered
        .rows
        .get(rendered.heading)?
        .line
        .spans
        .iter()
        .skip(usize::from(start > 0))
        .flat_map(|span| span.content.chars());
    marker
        .chars()
        .all(|c| cells.next() == Some(c))
        .then_some(start..start + 1)
}

fn render_item(
    item: &Item,
    width: usize,
    key: &Key,
    gfx: Option<&mut Gfx<'_>>,
) -> project::RenderedRows {
    let expanded = key.expanded;
    let chat_state = key.chat_seen;
    let seen = chat_state.map(|state| state.unwrap_or(false));
    let heading = if let ItemBody::IndexedExcerpt { label, .. } = &item.body {
        let label = seen.map_or_else(
            || format!("{label} "),
            |folded| format!("{} {label} ", fold_marker(folded)),
        );
        let style = key
            .excerpt_rail
            .map_or(theme::MUTED, |rail| theme::STRONG.patch(rail));
        let mut heading = Line::from(Span::styled(label, style));
        heading.spans.push(Span::styled(
            "━".repeat(width.saturating_sub(heading.width())),
            theme::MUTED,
        ));
        Some(Row::image(truncate(heading, width)))
    } else {
        seen.map(|seen| chat_heading(native_chat_speaker(item), seen, width))
    };
    if chat_state == Some(Some(true)) {
        return project::RenderedRows {
            rows: heading.into_iter().collect(),
            body: 1..1,
            heading: 0,
            gutter: None,
        };
    }
    // Blocks render narrower, then shift right (only once there's room to).
    let block = class(&item.body) == Class::Block;
    let indent = if block && width > BLOCK_INDENT + 1 {
        BLOCK_INDENT
    } else {
        0
    };
    let inner = width - indent;
    let (mut rows, mut body_start) = match &item.body {
        // Legacy pushed results and requests have display headings only.
        ItemBody::Mail(text) => {
            let lines = indented(crate::tool::mail_lines(text, inner, expanded, gfx), indent);
            let body_start = if expanded { 0 } else { lines.len() };
            (lines, body_start)
        }
        // `theme::OWNER`, flush left, so the owner's turns stand out.
        ItemBody::User(text) | ItemBody::DirectorInput(text) => {
            let mut lines = Vec::new();
            if matches!(item.body, ItemBody::DirectorInput(_)) {
                lines = wrap_rows(Line::styled("Director", theme::OWNER), width);
                for row in &mut lines {
                    row.copy = CopyRow::default();
                }
            }
            let start = lines.len();
            lines.extend(wrap_rows_indent(
                Line::from(Span::raw(text.clone())).style(theme::OWNER),
                width,
                Some(0),
            ));
            (lines, start)
        }
        ItemBody::AgentMail { .. } => unreachable!("agent mail has local message chrome"),
        ItemBody::Assistant(md) => (crate::markdown::markdown_rows(md, width, gfx), 0),
        ItemBody::IndexedExcerpt { reason, text, .. } => {
            let mut rows = wrap_rows(Line::styled(reason.clone(), theme::ATTENTION), width);
            rows.extend(
                text.split('\n')
                    .flat_map(|s| wrap_rows(Line::raw(s.to_owned()), width)),
            );
            (rows, 0)
        }
        ItemBody::Image(img) => (crate::graphics::lines(img, width, gfx), 0),
        ItemBody::Thinking { text } => {
            let lines = indented(crate::tool::thinking_rows(text, inner, expanded), indent);
            let body_start = if expanded { 1 } else { lines.len() };
            (lines, body_start)
        }
        ItemBody::Tool(tool) => {
            let child = matches!(key.branch, Some(Branch::Child | Branch::LastChild));
            let inner = if child { inner - Branch::INDENT } else { inner };
            let mut rows = if crate::tool::image_read(tool).is_some() {
                crate::tool::image_read_rows(tool, inner, expanded, key.quiet, gfx)
            } else {
                crate::tool::tool_rows(tool, inner, expanded, child, gfx)
            };
            if let Some(branch) = key.branch {
                branch.decorate(&mut rows);
            }
            let lines = indented(rows, indent);
            let body_start = if expanded { 1 } else { lines.len() };
            (lines, body_start)
        }
        ItemBody::Notice { level, text } => {
            let style = match level {
                Level::Info => theme::MUTED,
                Level::Warn => theme::ATTENTION,
                Level::Error => theme::ERROR,
            };
            (
                text.lines()
                    .flat_map(|l| {
                        wrap_rows(
                            Line::from(Span::styled(
                                format!("{}{l}", theme::MIDDLE_DOT_PREFIX),
                                style,
                            )),
                            width,
                        )
                    })
                    .collect(),
                0,
            )
        }
    };
    if let Some(heading) = heading {
        rows.insert(0, heading);
        body_start += 1;
    }
    let end = rows.len();
    project::RenderedRows {
        rows,
        body: body_start.min(end)..end,
        heading: 0,
        gutter: None,
    }
}

impl TranscriptView {
    pub fn new(items: Vec<Item>) -> Self {
        Self {
            items,
            ..Default::default()
        }
    }

    /// Save the presentation-only assignments with this conversation's viewport.
    pub fn sender_colors(&self) -> &SenderColors {
        &self.sender_colors
    }

    /// Start a fresh layout of the same conversation, possibly on a different page.
    pub fn with_sender_colors(colors: &SenderColors) -> Self {
        Self {
            sender_colors: colors.clone(),
            ..Self::default()
        }
    }

    /// A view of normalized transcript entries.
    pub fn from_entries(entries: &[TranscriptEntry]) -> Self {
        let mut v = Self::default();
        v.sync_entries(entries, &HashSet::new());
        v
    }

    /// Replace the positional projection after hydration or prepending history.
    /// Item IDs and revisions restart; the caller owns focus and anchor migration.
    pub fn reset_entries(&mut self, entries: &[TranscriptEntry]) {
        self.items.clear();
        self.cache.clear();
        self.project_activity.clear();
        self.codemode.clear();
        self.project_sources = SourceIndex::default();
        self.stamp = None;
        self.sync_entries(entries, &HashSet::new());
    }

    /// Project in-place changes and appends from the canonical transcript.
    /// `changed` holds positions touched since the last sync. New rows are
    /// detected by length; use [`Self::reset_entries`] when positions change.
    pub fn sync_entries(&mut self, entries: &[TranscriptEntry], changed: &HashSet<usize>) {
        let len = self.items.len();
        debug_assert!(len <= entries.len());
        let mut index_changed = false;
        for i in changed
            .iter()
            .copied()
            .filter(|&i| i < len)
            .chain(len..entries.len())
        {
            let entry = &entries[i];
            let rev = self.items.get(i).map_or(0, |item| item.rev + 1);
            let item = crate::acp::item(i as ItemId, rev, entry);
            let role = crate::acp::codemode_role(entry);
            let role_changed = match role {
                Some(role) => self.codemode.insert(item.id, role) != Some(role),
                None => self.codemode.remove(&item.id).is_some(),
            };
            let next = crate::acp::project_activity(entry);
            let prior = self.project_activity.get(&item.id);
            let activity_changed = prior != next.as_ref();
            if activity_changed {
                index_changed = true;
                if let Some(activity) = next {
                    self.project_activity.insert(item.id, activity);
                } else {
                    self.project_activity.remove(&item.id);
                }
            }
            if let Some(prior) = self.items.get_mut(i) {
                if role_changed || activity_changed || prior.body != item.body {
                    *prior = item;
                }
            } else {
                self.items.push(item);
            }
        }
        if index_changed {
            self.project_sources =
                SourceIndex::new(&self.project_activity, &self.historical_topic_blocks);
        }
    }

    /// Stable, uniquely identified child correspondence in a parent's normalized transcript.
    pub fn child_source_keys(
        &self,
        parent: &AgentId,
    ) -> impl Iterator<Item = (ItemId, &ChatBlockKey)> {
        self.project_activity
            .iter()
            .filter_map(move |(&id, activity)| {
                let (key, _) = self.project_sources.source(parent, id, Some(activity))?;
                Some((id, key))
            })
    }

    /// The live direct-child names decorate already verified sources; native
    /// layout is unchanged without a scope.
    pub fn general_scope(
        &mut self,
        scope: Option<(&AgentId, &str, HashMap<AgentId, String>, bool)>,
    ) {
        let next = scope.map(|(root, director, leads, raw)| Scope {
            root: root.clone(),
            director: director.to_owned(),
            leads,
            raw,
        });
        if next != self.general {
            self.general = next;
            self.stamp = None;
        }
    }

    /// Workers keep their own chat presentation. Only the director's General
    /// conversation has the director-specific Quiet projection.
    pub fn set_director_conversation(&mut self, active: bool) {
        if self.director_conversation != active {
            self.director_conversation = active;
            self.stamp = None;
        }
    }

    /// Width-budgeted identity labels for coordination captions only. They
    /// decorate witnessed sources; they cannot identify a source on their own.
    pub fn set_coordination_labels(&mut self, labels: HashMap<AgentId, String>) {
        if labels != self.coordination_labels {
            self.coordination_labels = labels;
            self.stamp = None;
        }
    }

    /// Install frozen exact-key evidence from ChatState, not prompt annotations.
    pub fn set_historical_topic_blocks(
        &mut self,
        blocks: &HashMap<ChatBlockKey, HistoricalTopicBlock>,
    ) {
        if &self.historical_topic_blocks != blocks {
            self.historical_topic_blocks.clone_from(blocks);
            self.project_sources =
                SourceIndex::new(&self.project_activity, &self.historical_topic_blocks);
            self.stamp = None;
        }
    }

    /// A selectable navigation row in the current layout, separate from a
    /// message heading or a read marker. Invalidated by a new layout scope.
    pub fn general_link(&self, id: ItemId) -> Option<(usize, &GeneralLink)> {
        self.stamp.as_ref()?;
        let p = self.placed.iter().find(|p| p.id == id)?;
        Some((p.focus_row(), p.general_link()?))
    }

    /// Live child labels used by the installed chat scope.
    pub fn chat_child_labels(&self) -> Option<&HashMap<AgentId, String>> {
        self.general.as_ref().map(|scope| &scope.leads)
    }

    /// Only an exact, verified chat receipt can hide an outcome header.
    pub fn set_report_outcomes(&mut self, outcomes: HashMap<ItemId, ReportOutcome>) {
        if self.report_outcomes != outcomes {
            self.report_outcomes = outcomes;
            self.stamp = None;
        }
    }

    /// Supply durable fold state for chat blocks. Both `HashMap<ItemId, bool>`
    /// and `HashMap<ItemId, Option<bool>>` are accepted: `true` means collapsed,
    /// `false` means explicitly expanded, and `None` means untouched while
    /// retaining native/local expansion. Key presence makes the block selectable.
    pub fn set_chat_blocks<V>(&mut self, blocks: HashMap<ItemId, V>)
    where
        V: Into<Option<bool>>,
    {
        let blocks = blocks
            .into_iter()
            .map(|(id, seen)| (id, seen.into()))
            .collect();
        if self.chat_blocks != blocks {
            self.chat_blocks = blocks;
            self.stamp = None;
        }
    }

    /// Whether `id` has an eligible durable chat block state entry. Fold
    /// actions also require a painted heading or indicator from the layout.
    pub fn chat_block_is_selectable(&self, id: ItemId) -> bool {
        self.general_link(id).is_none()
            && self
                .chat_state(id, self.project_activity.get(&id))
                .is_some()
    }

    fn chat_state(&self, id: ItemId, activity: Option<&Activity>) -> Option<Option<bool>> {
        let &seen = self.chat_blocks.get(&id)?;
        (!matches!(activity, Some(Activity::Source { .. }))
            || self.general.as_ref().is_some_and(|scope| {
                self.project_sources
                    .source(&scope.root, id, activity)
                    .is_some()
            }))
        .then_some(seen)
    }

    /// Marker hit geometry from the most recent layout: absolute transcript
    /// row and transcript-local columns. The caller owns paint/viewport and
    /// overlay validation before acting on a hit.
    pub fn fold_indicators(
        &self,
    ) -> impl Iterator<Item = (ItemId, usize, std::ops::Range<usize>)> + '_ {
        self.placed.iter().filter_map(|p| {
            Some((
                p.id,
                p.start + p.rendered.heading,
                p.rendered.indicator.clone()?,
            ))
        })
    }

    /// Don't advertise a local fold while a chat's first presentation is still
    /// loading. The message body and its plain speaker label remain readable.
    pub fn defer_local_markers(&mut self, defer: bool) {
        if self.defer_local_markers != defer {
            self.defer_local_markers = defer;
            self.stamp = None;
        }
    }

    /// The current local fold state of an incoming message in this layout.
    /// Tool chrome, project receipts, and plain prompts are not local messages.
    pub fn local_message_fold(&self, id: ItemId) -> Option<bool> {
        self.stamp.as_ref()?;
        self.placed
            .iter()
            .find(|p| p.id == id)?
            .rendered
            .key
            .local_collapsed?;
        Some(self.expanded.contains(&id))
    }

    /// Append indexed excerpts after normalized items in Quiet. They remain
    /// separate from [`Self::items`] so entry positions stay intact.
    pub fn set_indexed_chat_blocks(&mut self, blocks: Vec<Item>) {
        // A durable-state refresh can supply the same excerpts again. Keep
        // the painted layout valid so it can still authorize an exact click.
        if self.indexed_chat_blocks != blocks {
            for item in &self.indexed_chat_blocks {
                self.cache.remove(&item.id);
            }
            self.indexed_chat_blocks = blocks;
            self.stamp = None;
        }
    }

    /// Prepare item renders and physical row geometry for a width. Call before
    /// obtaining the viewport, and before clamping scroll to the new layout.
    pub fn prepare(&mut self, width: usize) {
        let scope = self.general.as_ref();
        let quiet = scope.is_some_and(|s| !s.raw);
        let mut items: Vec<&Item> = self.items.iter().collect();
        if quiet {
            items.extend(self.indexed_chat_blocks.iter());
        }
        if self.stamp.as_ref().is_some_and(|stamp| {
            stamp.width == width
                && stamp.graphics == self.graphics
                && stamp.focused == self.focused
                && stamp.expanded == self.expanded
                && stamp.items.len() == items.len()
                && stamp
                    .items
                    .iter()
                    .zip(&items)
                    .all(|(&(id, rev), item)| id == item.id && rev == item.rev)
        }) {
            return;
        }
        self.stamp = Some(Stamp {
            width,
            graphics: self.graphics,
            focused: self.focused,
            expanded: self.expanded.clone(),
            items: items.iter().map(|item| (item.id, item.rev)).collect(),
        });
        self.placed.clear();
        self.highlighted_row = None;
        let live_ids: HashSet<_> = items.iter().map(|item| item.id).collect();
        self.cache.retain(|id, _| live_ids.contains(id));
        if width == 0 {
            return;
        }
        let groups = Groups {
            index: &self.project_sources,
            activities: &self.project_activity,
            coordination_labels: &self.coordination_labels,
        };
        let mut previous = None;
        let mut after_prompt = false;
        let mut end = 0;
        let mut focused_was_hidden = false;
        let mut connected = None;
        let show_tree =
            !quiet && !self.codemode.is_empty() && width >= BLOCK_INDENT + Branch::INDENT + 2;
        for (i, item) in items.iter().copied().enumerate() {
            let branch = if show_tree {
                Branch::next(
                    &mut connected,
                    self.codemode.get(&item.id).copied(),
                    items
                        .get(i + 1)
                        .and_then(|n| self.codemode.get(&n.id))
                        .copied(),
                )
            } else {
                None
            };
            let activity = self.project_activity.get(&item.id);
            let projection = groups.project(
                &mut self.sender_colors,
                scope,
                item.id,
                activity,
                self.director_conversation,
                &self.historical_topic_blocks,
            );
            if projection == Projection::OmitHistoricalTopic {
                continue;
            }
            let image_read = projection == Projection::Native
                && matches!(&item.body, ItemBody::Tool(tool) if crate::tool::image_read(tool).is_some());
            let local_collapsed = (projection == Projection::Native
                && matches!(item.body, ItemBody::AgentMail { .. }))
            .then(|| self.expanded.contains(&item.id));
            let chat_state =
                if local_collapsed.is_some() || matches!(projection, Projection::Link { .. }) {
                    None
                } else {
                    self.chat_state(item.id, activity)
                };
            let chat_selectable = chat_state.is_some();
            let excerpt = matches!(item.body, ItemBody::IndexedExcerpt { .. });
            let raw_wait = matches!(projection, Projection::Source { raw: true, .. })
                && matches!(item.body, ItemBody::Tool(_));
            let expanded = match chat_state {
                _ if raw_wait => self.expanded.contains(&item.id),
                Some(Some(seen)) => !seen,
                Some(None) | None => self.expanded.contains(&item.id),
            };
            let here = match &projection {
                Projection::Native => {
                    if quiet
                        && !chat_selectable
                        && (matches!(item.body, ItemBody::Thinking { .. })
                            || matches!(&item.body, ItemBody::Tool(t) if !project::plausible_mail(t) && !image_read))
                    {
                        continue;
                    }
                    class(&item.body)
                }
                Projection::Source { raw: true, .. } => Class::Block,
                Projection::Link { .. } => Class::Link,
                Projection::CoordinationNotice { .. } => Class::Notice,
                _ => Class::Project,
            };
            let key = Key {
                branch,
                rev: item.rev,
                width,
                expanded: here == Class::Block && expanded,
                local_collapsed,
                show_local_marker: local_collapsed.is_some() && !self.defer_local_markers,
                chat_seen: chat_state,
                report: self
                    .report_outcomes
                    .get(&item.id)
                    .copied()
                    .filter(|_| quiet),
                graphics: self.graphics,
                projection,
                excerpt_rail: scope
                    .filter(|_| excerpt)
                    .map(|s| self.sender_colors.style(&s.root)),
                quiet: quiet && image_read,
            };
            // Vacant entries render once, even if the result has no lines.
            let entry = self.cache.entry(item.id);
            let entry = match entry {
                std::collections::hash_map::Entry::Occupied(entry) if entry.get().key == key => {
                    entry.into_mut()
                }
                entry => {
                    let mut images = Vec::new();
                    let mut gfx = key.graphics.map(|kitty| Gfx {
                        kitty,
                        placed: &mut images,
                    });
                    // Keep the original body for identity, passive-read validation,
                    // and All. Never strip an unwitnessed or mismatched heading.
                    let display;
                    let item = if let (Some(outcome), ItemBody::Assistant(text)) =
                        (key.report, &item.body)
                        && let Some(body) = outcome.verified_display_body(text)
                    {
                        display = Item {
                            id: item.id,
                            rev: item.rev,
                            body: ItemBody::Assistant(body.to_owned()),
                        };
                        &display
                    } else {
                        item
                    };
                    let rendered = match (&key.projection, &item.body) {
                        (
                            Projection::Native,
                            ItemBody::AgentMail {
                                sender,
                                name,
                                markdown,
                            },
                        ) => project::agent_mail_rows(
                            name,
                            markdown,
                            self.sender_colors.style(sender),
                            width,
                            key.local_collapsed
                                .expect("native agent mail has local state"),
                            key.show_local_marker,
                            gfx.as_mut(),
                        ),
                        (Projection::Native, _) => {
                            // Indexed excerpts are the selected agent's own
                            // settlement, but never proof of live body paint.
                            if let Some(rail) = key.excerpt_rail {
                                let indent = project::rail_indent(width);
                                let rendered =
                                    render_item(item, width - indent, &key, gfx.as_mut());
                                project::with_rail(rendered.rows, rendered.body, indent, rail)
                            } else {
                                render_item(item, width, &key, gfx.as_mut())
                            }
                        }
                        (projection, body) => project::rows(
                            projection,
                            body,
                            width,
                            key.expanded,
                            key.chat_seen,
                            gfx.as_mut(),
                        ),
                    };
                    let proof = key.chat_seen != Some(Some(true))
                        && key.local_collapsed.is_none()
                        && !excerpt
                        && !matches!(
                            &key.projection,
                            Projection::Source { raw: true, .. } if !key.expanded
                        )
                        && rendered.body.start < rendered.body.end;
                    entry
                        .insert_entry(Arc::new(Rendered {
                            indicator: indicator_columns(
                                &rendered,
                                if key.show_local_marker {
                                    key.local_collapsed
                                } else {
                                    key.chat_seen.map(|seen| seen.unwrap_or(false))
                                },
                            ),
                            heading: rendered.heading,
                            key,
                            lines: rendered.rows,
                            body: rendered.body,
                            gutter: rendered.gutter,
                            auto_body: proof,
                            images,
                        }))
                        .into_mut()
                }
            };
            // An unfolded assistant's speaker label is only meaningful with
            // a rendered body. Look at physical rows, not Markdown source or
            // copy text: e.g. a definition is hidden, but a rule still paints.
            // An explicit fold or a projected navigation link has its own UI.
            let empty_assistant = matches!(item.body, ItemBody::Assistant(_))
                && matches!(
                    entry.key.projection,
                    Projection::Native | Projection::Agent { .. }
                )
                && entry.key.chat_seen != Some(Some(true))
                && entry.body.is_empty();
            if empty_assistant {
                focused_was_hidden |= self.focused == Some(item.id);
                continue;
            }
            // Spacing depends only on placed items. A notice between prose and
            // a block doesn't hide the change; owner messages get blank rows.
            let changed = here != Class::Notice && previous.is_some_and(|before| before != here);
            let prompt = entry.key.projection == Projection::Native
                && matches!(item.body, ItemBody::User(_) | ItemBody::DirectorInput(_));
            let separator =
                changed || after_prompt || (prompt || here == Class::Project) && end != 0;
            if here != Class::Notice {
                previous = Some(here);
            }
            after_prompt = prompt;
            let placed = Placed {
                id: item.id,
                start: end + usize::from(separator),
                separator,
                rendered: Arc::clone(entry),
                tool: here == Class::Block,
                image_read,
                excerpt,
                chat_selectable,
            };
            end = placed.end();
            if self.focused == Some(item.id) && placed.focusable() && placed.focus_row() < end {
                self.highlighted_row = Some(placed.focus_row());
            }
            self.placed.push(placed);
        }
        if (scope.is_some() || focused_was_hidden)
            && self
                .focused
                .is_some_and(|id| !self.placed.iter().any(|p| p.id == id && p.focusable()))
        {
            self.focused = None;
            self.align_heading = false;
            if let Some(stamp) = &mut self.stamp {
                stamp.focused = None;
            }
        }
    }

    /// Snapshot the full laid-out transcript (including rows above the current scroll).
    /// A screen should use [`Self::prepare`] and [`Self::visible`] instead.
    pub fn snapshot_lines(&mut self, width: usize) -> Vec<Line<'static>> {
        self.prepare(width);
        self.lines(0, self.total_rows())
    }

    fn total_rows(&self) -> usize {
        self.placed.last().map_or(0, Placed::end)
    }

    /// First item at or after the top of the viewport (including a possible
    /// separator immediately before it).
    pub fn scroll_anchor(&self) -> Option<ScrollAnchor> {
        let item = self.placed.iter().find(|p| p.end() > self.scroll)?;
        Some(ScrollAnchor(
            item.id,
            self.scroll as isize - item.start as isize,
        ))
    }

    pub fn restore_anchor(&mut self, ScrollAnchor(id, offset): ScrollAnchor) {
        if let Some(item) = self.placed.iter().find(|p| p.id == id) {
            self.scroll = item.start.saturating_add_signed(
                offset.min(item.rendered.lines.len().saturating_sub(1) as isize),
            );
        }
    }

    pub fn item_start(&self, id: ItemId) -> Option<usize> {
        self.placed.iter().find(|p| p.id == id).map(|p| p.start)
    }

    /// The row a keyboard fold action targets, not an enclosing tool header.
    pub fn chat_heading_row(&self, id: ItemId) -> Option<usize> {
        self.placed
            .iter()
            .find(|p| p.id == id && p.chat_selectable)
            .map(Placed::focus_row)
    }

    pub fn item_visible(&self, id: ItemId, height: usize) -> bool {
        self.placed.iter().any(|p| {
            p.id == id && p.start < self.scroll.saturating_add(height) && p.end() > self.scroll
        })
    }

    pub fn layout_width(&self) -> Option<usize> {
        self.stamp.as_ref().map(|stamp| stamp.width)
    }

    /// Nonempty items whose complete laid-out rows fit in this viewport. Caller
    /// must separately establish that these rows were actually drawn/uncovered.
    pub fn fully_visible_items(
        &self,
        height: usize,
    ) -> impl Iterator<Item = (ItemId, std::ops::Range<usize>)> + '_ {
        let bottom = self.scroll.saturating_add(height);
        self.placements(self.scroll, bottom).filter_map(move |p| {
            let end = p.end();
            (p.start != end && p.start >= self.scroll && end <= bottom)
                .then(|| (p.id, p.start - self.scroll..end - self.scroll))
        })
    }

    /// Complete, unfolded message bodies whose physical rows fit in the viewport.
    /// Indexed excerpts and folded summaries are deliberately excluded. Caller
    /// must separately establish paint/coverage, including any projected rail.
    pub fn fully_visible_bodies(
        &self,
        height: usize,
    ) -> impl Iterator<Item = (ItemId, VisibleBody<'_>)> + '_ {
        let bottom = self.scroll.saturating_add(height);
        self.placements(self.scroll, bottom).filter_map(move |p| {
            let item = &p.rendered;
            let start = p.start + item.body.start;
            let end = p.start + item.body.end;
            (item.auto_body && start >= self.scroll && end <= bottom).then(|| {
                (
                    p.id,
                    VisibleBody {
                        rows: start - self.scroll..end - self.scroll,
                        gutter: item.gutter.as_ref(),
                        source: &item.lines[item.body.clone()],
                    },
                )
            })
        })
    }

    fn placements(&self, top: usize, bottom: usize) -> impl Iterator<Item = &Placed> {
        let first = self.placed.partition_point(|p| p.end() <= top);
        self.placed[first..]
            .iter()
            .take_while(move |p| p.first_row() < bottom)
    }

    // One traversal for display and copy, including synthetic separator rows.
    fn rows(&self, top: usize, height: usize) -> impl Iterator<Item = (usize, Option<&Row>)> + '_ {
        let bottom = top.saturating_add(height);
        self.placements(top, bottom).flat_map(move |p| {
            let start = p.first_row().max(top);
            (start..p.end().min(bottom)).map(|y| {
                let row = y.checked_sub(p.start).map(|i| &p.rendered.lines[i]);
                (y, row)
            })
        })
    }

    fn lines(&self, top: usize, height: usize) -> Vec<Line<'static>> {
        let mut lines = Vec::with_capacity(height.min(self.total_rows().saturating_sub(top)));
        lines.extend(self.rows(top, height).map(|(y, row)| {
            let mut line = row.map_or_else(Line::default, |row| row.line.clone());
            if Some(y) == self.highlighted_row {
                line.style = line.style.patch(theme::HIGHLIGHT);
            }
            line
        }));
        lines
    }

    /// Prewrapped lines for painting the last prepared layout.
    pub fn visible(&self, height: usize) -> Vec<Line<'static>> {
        self.lines(self.scroll, height)
    }

    /// Web-link fragments for exactly the same rows as [`Self::visible`].
    pub fn visible_web_links(
        &self,
        height: usize,
    ) -> impl Iterator<Item = &[crate::links::WebLink]> {
        self.rows(self.scroll, height)
            .map(|(_, row)| row.map_or(&[][..], |row| row.links.as_slice()))
    }

    /// Borrowed copy provenance for exactly the same rows as [`Self::visible`].
    pub fn visible_copy_rows(&self, height: usize) -> impl Iterator<Item = &CopyRow> {
        static SEPARATOR: CopyRow = CopyRow {
            text: String::new(),
            cells: Vec::new(),
            newline: true,
            overlap: 0,
            table: None,
        };
        self.rows(self.scroll, height)
            .map(|(_, row)| row.map_or(&SEPARATOR, |row| &row.copy))
    }

    /// Images drawn by items that overlap the viewport (as last laid out):
    /// the host transmits these before the rows reach the terminal.
    pub fn visible_images(&self, height: usize) -> Vec<Arc<Placement>> {
        let (top, bottom) = (self.scroll, self.scroll.saturating_add(height));
        self.placements(top, bottom)
            .filter(|p| p.start < bottom)
            .flat_map(|p| p.rendered.images.iter().cloned())
            .collect()
    }

    /// Ids of every image the current layout draws, visible or not; the host
    /// deletes transmitted images that are no longer among them.
    pub fn image_ids(&self) -> HashSet<u32> {
        self.placed
            .iter()
            .flat_map(|p| p.rendered.images.iter().map(|i| i.id))
            .collect()
    }

    pub fn max_scroll(&self, height: usize) -> usize {
        self.total_rows().saturating_sub(height)
    }

    /// Viewport row -> item. The separate wait result in All is a message
    /// hit, not the enclosing tool's expansion control.
    pub(crate) fn hit(&self, y: usize) -> Option<Hit> {
        let row = self.scroll.checked_add(y)?;
        let i = self.placed.partition_point(|p| p.end() <= row);
        let p = self.placed.get(i).filter(|p| row >= p.start)?;
        let heading = row == p.start + p.rendered.heading;
        Some(
            if p.tool
                && if p.image_read {
                    heading
                } else {
                    p.rendered.heading == 0 || row == p.start
                }
            {
                Hit::Tool(p.id)
            } else {
                Hit::Item(p.id)
            },
        )
    }

    pub fn toggle(&mut self, id: ItemId) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
    }

    /// Click a mapped message to select it without changing its fold.
    /// Bare tool chrome (including All's verified wait) expands locally.
    pub fn click(&mut self, y: usize) -> bool {
        match self.hit(y) {
            Some(Hit::Tool(id)) => {
                self.align_heading = false;
                self.focused = Some(id);
                if !self.placed.iter().any(|p| {
                    p.id == id
                        && p.chat_selectable
                        && (p.rendered.heading == 0
                            || self.chat_blocks.get(&id) == Some(&Some(true)))
                }) {
                    self.toggle(id);
                }
                true
            }
            Some(Hit::Item(id)) if self.placed.iter().any(|p| p.id == id && p.focusable()) => {
                self.align_heading = false;
                self.focused = Some(id);
                true
            }
            _ => false,
        }
    }

    /// Move focus between tools, excerpts and mapped chat blocks. Returns
    /// whether a different item was selected, not just revealed.
    pub fn focus_step(&mut self, forward: bool, height: usize) -> bool {
        if height == 0 {
            return false;
        }
        let previous = self.focused;
        let tools: Vec<&Placed> = self.placed.iter().filter(|p| p.focusable()).collect();
        let cur = self
            .focused
            .and_then(|f| tools.iter().position(|p| p.id == f));
        let next = match (cur, forward) {
            (None, true) => tools.iter().position(|p| p.focus_row() >= self.scroll),
            (None, false) => tools
                .iter()
                .rposition(|p| p.focus_row() < self.scroll.saturating_add(height)),
            (Some(i), true) => Some((i + 1).min(tools.len().saturating_sub(1))),
            (Some(i), false) => Some(i.saturating_sub(1)),
        };
        if let Some(p) = next.and_then(|i| tools.get(i)) {
            self.focused = Some(p.id);
            self.align_heading = true;
            self.scroll = p.focus_row();
        }
        self.focused != previous
    }

    /// After a prepend, only consider newly added native items. A layout
    /// change or an indexed excerpt is not a match from the older page.
    pub fn focus_last_prepended(&mut self, count: usize, height: usize) -> bool {
        let Some(item) = self
            .placed
            .iter()
            .rfind(|p| p.id < count as ItemId && p.focusable())
        else {
            return false;
        };
        if height == 0 {
            return false;
        }
        self.focused = Some(item.id);
        self.align_heading = true;
        self.scroll = item.focus_row();
        true
    }

    /// Re-resolve after layout: wrapping, folding and prepends can move the heading.
    pub fn focused_row(&self) -> Option<usize> {
        self.highlighted_row
    }

    /// The name of the latest tool call still running, if any.
    pub fn running_tool(&self) -> Option<&str> {
        self.items.iter().rev().find_map(|item| match &item.body {
            ItemBody::Tool(t) if t.status == crate::model::ToolStatus::Running => {
                Some(t.name.as_str())
            }
            _ => None,
        })
    }

    pub fn toggle_focused(&mut self) {
        if let Some(id) = self.focused
            && self
                .placed
                .iter()
                .any(|p| p.id == id && p.tool && !p.chat_selectable)
        {
            self.toggle(id);
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/view.rs"]
mod tests;
