//! Transcript layout with per-item line cache, expand/collapse state and row hit-testing.
//! Because every rendered `Line` fits the width, screen row y maps to `rows[scroll + y]`.
use crate::graphics::{Gfx, Kitty, Placement};
use crate::model::{Item, ItemBody, ItemId, Level, Reply, ReplyBody};
use crate::project::{self, Activity, Groups, Projection, Scope, SourceIndex};
use crate::selection::{CopyRow, Row};
use crate::theme;
use crate::wrap::{truncate, wrap_rows, wrap_rows_indent};
use demi_protocol::chat::ChatBlockKey;
use demi_protocol::event::TranscriptEntry;
use demi_protocol::ids::AgentId;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::collections::{HashMap, HashSet};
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
    heading: usize,
    len: usize,
    body_start: usize,
    body_len: usize,
    gutter: Option<std::ops::Range<usize>>,
    indicator: Option<std::ops::Range<usize>>,
    auto_body: bool,
    tool: bool,
    reply: bool,
    chat_selectable: bool,
}

impl Placed {
    fn focus_row(&self) -> usize {
        self.start
            + if self.chat_selectable {
                self.heading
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

#[derive(Debug, PartialEq, Eq)]
struct Key {
    rev: u64,
    width: usize,
    expanded: bool,
    folded: bool,
    chat_seen: Option<Option<bool>>,
    graphics: Option<Kitty>,
    projection: Projection,
    direct_excerpt: bool,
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
    /// Indexed `Reply` fallbacks and folded summaries are not proof of a full body.
    auto_body: bool,
    /// Images the lines draw (kitty placeholders).
    images: Vec<Arc<Placement>>,
}

#[derive(Default)]
pub struct TranscriptView {
    pub items: Vec<Item>,
    pub expanded: HashSet<ItemId>,
    pub focused: Option<ItemId>,
    pub scroll: usize,
    /// Set when the terminal confirmed kitty graphics: images and complete
    /// Mermaid blocks draw as images. `None` keeps text placeholders.
    pub graphics: Option<Kitty>,
    cache: HashMap<ItemId, Rendered>,
    // Typed projection evidence stays beside stable transcript item IDs.
    project_activity: HashMap<ItemId, Activity>,
    project_sources: SourceIndex,
    general: Option<Scope>,
    /// Durable chat state keyed by item ID; outer presence means selectable,
    /// `Some(true)` means seen/folded and `Some(false)` means deliberately unread/open.
    /// `None` is mapped but untouched, preserving native/local expansion state.
    chat_blocks: HashMap<ItemId, Option<bool>>,
    /// Presentation-only indexed excerpts appended after normalized items in Quiet.
    indexed_chat_blocks: Vec<Item>,
    /// The entries the items were last built from (see [`Self::sync`]).
    entries: Vec<TranscriptEntry>,
    rows: Vec<Line<'static>>,
    copy_rows: Vec<CopyRow>,
    placed: Vec<Placed>,
    /// What `rows` was last built from; an unchanged view skips re-flattening.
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
    let (marker, style) = project::receipt_marker(seen);
    Row::image(truncate(
        Line::styled(format!("{marker} · {label}"), style),
        width,
    ))
}

fn native_chat_speaker(item: &Item) -> &str {
    match &item.body {
        ItemBody::Assistant(_) => "Assistant",
        ItemBody::Reply(reply) => &reply.label,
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

/// The generated receipt heading may be truncated or may wrap. Never make a
/// clipped marker (or any part of a speaker label, gutter or body) actionable.
fn indicator_columns(
    rendered: &project::RenderedRows,
    seen: Option<Option<bool>>,
) -> Option<std::ops::Range<usize>> {
    let (marker, _) = project::receipt_marker(seen?.unwrap_or(false));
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
        .then_some(start..start + marker.len())
}

fn render_item(
    item: &Item,
    width: usize,
    expanded: bool,
    chat_state: Option<Option<bool>>,
    gfx: Option<&mut Gfx<'_>>,
) -> project::RenderedRows {
    let seen = chat_state.map(|state| state.unwrap_or(false));
    if let Some(seen) = seen
        && !matches!(item.body, ItemBody::Reply(_))
    {
        let heading = chat_heading(native_chat_speaker(item), seen, width);
        if chat_state == Some(Some(true)) {
            return project::RenderedRows {
                rows: vec![heading],
                body: 1..1,
                heading: 0,
                gutter: None,
            };
        }
        let mut rendered = render_native_body(item, width, expanded, None, gfx);
        rendered.rows.insert(0, heading);
        rendered.body.start += 1;
        rendered.body.end += 1;
        return rendered;
    }
    render_native_body(item, width, expanded, chat_state, gfx)
}

fn render_native_body(
    item: &Item,
    width: usize,
    expanded: bool,
    chat_state: Option<Option<bool>>,
    gfx: Option<&mut Gfx<'_>>,
) -> project::RenderedRows {
    // Blocks render narrower, then shift right (only once there's room to).
    let block = class(&item.body) == Class::Block;
    let indent = if block && width > BLOCK_INDENT + 1 {
        BLOCK_INDENT
    } else {
        0
    };
    let inner = width - indent;
    let folded = chat_state == Some(Some(true));
    let seen = chat_state.map(|state| state.unwrap_or(false));
    let (rows, body_start) = match &item.body {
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
        ItemBody::AgentMail { name, markdown } => {
            let display = project::display_name(name, "Agent");
            let mut lines = wrap_rows(
                Line::styled(
                    format!("{display} · message"),
                    theme::STRONG.patch(theme::MUTED),
                ),
                width,
            );
            for row in &mut lines {
                row.copy = CopyRow::default();
            }
            let start = lines.len();
            lines.extend(project::correspondence_rows(markdown, width, gfx));
            (lines, start)
        }
        ItemBody::Assistant(md) => (crate::markdown::markdown_rows(md, width, gfx), 0),
        ItemBody::Reply(reply) => {
            let lines = reply_rows(reply, width, folded, seen.unwrap_or(reply.read), gfx);
            (lines, 1)
        }
        ItemBody::Image(img) => (crate::graphics::lines(img, width, gfx), 0),
        ItemBody::Thinking { text } => {
            let lines = indented(crate::tool::thinking_rows(text, inner, expanded), indent);
            let body_start = if expanded { 1 } else { lines.len() };
            (lines, body_start)
        }
        ItemBody::Tool(tool) => {
            let lines = indented(crate::tool::tool_rows(tool, inner, expanded, gfx), indent);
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
    let end = rows.len();
    project::RenderedRows {
        rows,
        body: body_start.min(end)..end,
        heading: 0,
        gutter: None,
    }
}

fn reply_rows(
    reply: &Reply,
    width: usize,
    folded: bool,
    seen: bool,
    gfx: Option<&mut Gfx<'_>>,
) -> Vec<Row> {
    let (marker, style) = project::receipt_marker(seen);
    let mut heading = Line::styled(format!("{marker} · {} ", reply.label), style);
    heading.spans.push(Span::styled(
        "━".repeat(width.saturating_sub(heading.width())),
        style,
    ));
    let mut rows = vec![Row::image(truncate(heading, width))];
    if folded {
        return rows;
    }
    match &reply.body {
        ReplyBody::Markdown(md) => rows.extend(crate::markdown::markdown_rows(md, width, gfx)),
        ReplyBody::Indexed { label, text } => {
            rows.extend(wrap_rows(
                Line::styled(label.clone(), theme::ATTENTION),
                width,
            ));
            rows.extend(
                text.split('\n')
                    .flat_map(|s| wrap_rows(Line::raw(s.to_owned()), width)),
            );
        }
    }
    rows
}

impl TranscriptView {
    pub fn new(items: Vec<Item>) -> Self {
        Self {
            items,
            ..Default::default()
        }
    }

    /// A view of normalized transcript entries.
    pub fn from_entries(entries: &[TranscriptEntry]) -> Self {
        let mut v = Self::default();
        v.sync(entries);
        v
    }

    /// Brings the items up to date with the agent's entries: new entries
    /// become items, changed ones (a tool call that finished, a message that
    /// grew) get a new revision, so only they are re-rendered.
    pub fn sync(&mut self, entries: &[TranscriptEntry]) {
        let mut changed = false;
        if entries.len() < self.entries.len() {
            // A different transcript (e.g. re-hydrated): start over. Item ids
            // and revisions restart too, so cached lines are no longer valid.
            self.entries.clear();
            self.items.clear();
            self.cache.clear();
            self.project_activity.clear();
            self.stamp = None;
            changed = true;
        }
        for (i, e) in entries.iter().enumerate() {
            match self.entries.get(i) {
                Some(old) if old == e => continue,
                Some(_) => {
                    let rev = self.items[i].rev + 1;
                    self.items[i] = crate::acp::item(i as ItemId, rev, e);
                    self.entries[i] = e.clone();
                }
                None => {
                    self.items.push(crate::acp::item(i as ItemId, 0, e));
                    self.entries.push(e.clone());
                }
            }
            changed = true;
            if let Some(activity) = crate::acp::project_activity(e) {
                self.project_activity.insert(i as ItemId, activity);
            } else {
                self.project_activity.remove(&(i as ItemId));
            }
        }
        if changed {
            self.project_sources = SourceIndex::new(&self.project_activity);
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

    /// The live direct-child names decorate already verified sources. Quiet suppresses
    /// generic machinery, not correspondence; native layout is unchanged without a scope.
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

    /// Supply durable user-seen state for chat blocks. Both `HashMap<ItemId, bool>`
    /// and `HashMap<ItemId, Option<bool>>` are accepted: `true` means seen/folded,
    /// `false` means deliberately unread/open, and `None` means untouched while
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

    /// Whether `id` has an explicit durable chat block state entry.
    pub fn chat_block_is_selectable(&self, id: ItemId) -> bool {
        if !self.chat_blocks.contains_key(&id) {
            return false;
        }
        let requires_child_source = self.entries.get(id as usize).is_some_and(|entry| {
            matches!(
                entry.update,
                demi_protocol::acp::SessionUpdate::UserMessageChunk(_)
                    | demi_protocol::acp::SessionUpdate::ToolCall(_)
            )
        });
        !requires_child_source
            || self.general.as_ref().is_some_and(|scope| {
                self.project_sources
                    .source(&scope.root, id, self.project_activity.get(&id))
                    .is_some()
            })
    }

    /// Marker hit geometry from the most recent layout: absolute transcript
    /// row and transcript-local columns. The caller owns paint/viewport and
    /// overlay validation before acting on a hit.
    pub fn chat_indicators(
        &self,
    ) -> impl Iterator<Item = (ItemId, usize, std::ops::Range<usize>)> + '_ {
        self.placed
            .iter()
            .filter_map(|p| Some((p.id, p.start + p.heading, p.indicator.clone()?)))
    }

    /// Append exact indexed fallback replies after normalized items in Quiet.
    /// They remain separate from [`Self::items`] so `sync` keeps positional IDs intact.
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

    /// Re-flatten (cheap: cached per item by revision/width/view state).
    pub fn layout(&mut self, width: usize) -> &[Line<'static>] {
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
            return &self.rows;
        }
        self.stamp = Some(Stamp {
            width,
            graphics: self.graphics,
            focused: self.focused,
            expanded: self.expanded.clone(),
            items: items.iter().map(|item| (item.id, item.rev)).collect(),
        });
        self.rows.clear();
        self.copy_rows.clear();
        self.placed.clear();
        let live_ids: HashSet<_> = items.iter().map(|item| item.id).collect();
        self.cache.retain(|id, _| live_ids.contains(id));
        if width == 0 {
            return &self.rows;
        }
        let groups = Groups::new(
            scope,
            self.items.iter().map(|item| item.id),
            &self.project_sources,
            &self.project_activity,
        );
        let mut previous = None;
        let mut after_prompt = false;
        for item in items {
            let activity = self.project_activity.get(&item.id);
            let projection = groups.project(scope, item.id, activity);
            let chat_state = self
                .chat_block_is_selectable(item.id)
                .then(|| self.chat_blocks[&item.id]);
            let chat_selectable = chat_state.is_some();
            let folded = chat_state == Some(Some(true));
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
                            || matches!(&item.body, ItemBody::Tool(t) if !project::plausible_mail(t)))
                    {
                        continue;
                    }
                    class(&item.body)
                }
                Projection::Source { raw: true, .. } => Class::Block,
                _ => Class::Project,
            };
            // A notice between prose and a block doesn't hide the change; the
            // owner's own messages always get a blank row above and below.
            let changed = here != Class::Notice && previous.is_some_and(|before| before != here);
            let prompt = projection == Projection::Native
                && matches!(item.body, ItemBody::User(_) | ItemBody::DirectorInput(_));
            if changed
                || after_prompt
                || (prompt || here == Class::Project) && !self.rows.is_empty()
            {
                self.rows.push(Line::default());
                self.copy_rows.push(CopyRow {
                    newline: true,
                    ..CopyRow::default()
                });
            }
            if here != Class::Notice {
                previous = Some(here);
            }
            after_prompt = prompt;
            let key = Key {
                rev: item.rev,
                width,
                expanded: here == Class::Block && expanded,
                folded,
                chat_seen: chat_state,
                graphics: self.graphics,
                projection,
                direct_excerpt: scope.is_some() && matches!(item.body, ItemBody::Reply(_)),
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
                    let rendered = match &key.projection {
                        Projection::Native => {
                            // Indexed excerpts are the selected agent's own
                            // settlement, but never proof of live body paint.
                            let indent = if key.direct_excerpt {
                                project::rail_indent(width)
                            } else {
                                0
                            };
                            let rendered = render_item(
                                item,
                                width - indent,
                                key.expanded,
                                key.chat_seen,
                                gfx.as_mut(),
                            );
                            if indent > 0 {
                                project::with_rail(
                                    rendered.rows,
                                    rendered.body,
                                    indent,
                                    project::DIRECT_RAIL,
                                )
                            } else {
                                rendered
                            }
                        }
                        projection => project::rows(
                            projection,
                            &item.body,
                            width,
                            key.expanded,
                            key.chat_seen,
                            gfx.as_mut(),
                        ),
                    };
                    let proof = !key.folded
                        && !matches!(item.body, ItemBody::Reply(_))
                        && !matches!(
                            &key.projection,
                            Projection::Source { raw: true, .. } if !key.expanded
                        )
                        && rendered.body.start < rendered.body.end;
                    entry
                        .insert_entry(Rendered {
                            indicator: indicator_columns(&rendered, key.chat_seen),
                            heading: rendered.heading,
                            key,
                            lines: rendered.rows,
                            body: rendered.body,
                            gutter: rendered.gutter,
                            auto_body: proof,
                            images,
                        })
                        .into_mut()
                }
            };
            let start = self.rows.len();
            let placed = Placed {
                id: item.id,
                start,
                heading: entry.heading,
                len: entry.lines.len(),
                body_start: entry.body.start,
                body_len: entry.body.end.saturating_sub(entry.body.start),
                gutter: entry.gutter.clone(),
                indicator: entry.indicator.clone(),
                auto_body: entry.auto_body,
                tool: here == Class::Block,
                reply: matches!(item.body, ItemBody::Reply(_)),
                chat_selectable,
            };
            let focus_row = placed.focus_row();
            self.placed.push(placed);
            self.rows
                .extend(entry.lines.iter().map(|row| row.line.clone()));
            // A focused selectable header is highlighted outside the line cache.
            if self.focused == Some(item.id)
                && (here == Class::Block
                    || matches!(item.body, ItemBody::Reply(_))
                    || chat_selectable)
                && let Some(first) = self.rows.get_mut(focus_row)
            {
                first.style = first.style.patch(theme::HIGHLIGHT);
            }
            self.copy_rows
                .extend(entry.lines.iter().map(|row| row.copy.clone()));
        }
        if scope.is_some()
            && self.focused.is_some_and(|id| {
                !self
                    .placed
                    .iter()
                    .any(|p| p.id == id && (p.tool || p.reply || p.chat_selectable))
            })
        {
            self.focused = None;
            if let Some(stamp) = &mut self.stamp {
                stamp.focused = None;
            }
        }
        &self.rows
    }

    /// First item at or after the top of the viewport (including a possible
    /// separator immediately before it).
    pub fn scroll_anchor(&self) -> Option<ScrollAnchor> {
        let item = self.placed.iter().find(|p| p.start + p.len > self.scroll)?;
        Some(ScrollAnchor(
            item.id,
            self.scroll as isize - item.start as isize,
        ))
    }

    pub fn restore_anchor(&mut self, ScrollAnchor(id, offset): ScrollAnchor) {
        if let Some(item) = self.placed.iter().find(|p| p.id == id) {
            self.scroll = item
                .start
                .saturating_add_signed(offset.min(item.len.saturating_sub(1) as isize));
        }
    }

    pub fn item_start(&self, id: ItemId) -> Option<usize> {
        self.placed.iter().find(|p| p.id == id).map(|p| p.start)
    }

    /// The row a keyboard receipt action targets, not an enclosing tool header.
    pub fn chat_heading_row(&self, id: ItemId) -> Option<usize> {
        self.placed
            .iter()
            .find(|p| p.id == id && p.chat_selectable)
            .map(Placed::focus_row)
    }

    pub fn item_visible(&self, id: ItemId, height: usize) -> bool {
        self.placed.iter().any(|p| {
            p.id == id
                && p.start < self.scroll.saturating_add(height)
                && p.start + p.len > self.scroll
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
        self.placed.iter().filter_map(move |p| {
            let end = p.start.saturating_add(p.len);
            (p.len != 0 && p.start >= self.scroll && end <= bottom)
                .then(|| (p.id, p.start - self.scroll..end - self.scroll))
        })
    }

    /// Complete, unfolded message bodies whose physical rows fit in the viewport.
    /// Each tuple is `(item_id, viewport_row_range, gutter_columns)`: row indices
    /// address the prewrapped physical `Line`s, while gutter columns identify a
    /// projected rail that must also be visible for exact automatic-receipt proof.
    /// Indexed `ItemBody::Reply` fallbacks and folded summaries are deliberately excluded.
    pub fn fully_visible_bodies(
        &self,
        height: usize,
    ) -> impl Iterator<
        Item = (
            ItemId,
            std::ops::Range<usize>,
            Option<std::ops::Range<usize>>,
        ),
    > + '_ {
        let bottom = self.scroll.saturating_add(height);
        self.placed.iter().filter_map(move |p| {
            let start = p.start.saturating_add(p.body_start);
            let end = start.saturating_add(p.body_len);
            (p.auto_body && p.body_len != 0 && start >= self.scroll && end <= bottom).then(|| {
                (
                    p.id,
                    start - self.scroll..end - self.scroll,
                    p.gutter.clone(),
                )
            })
        })
    }

    pub fn visible(&self, height: usize) -> &[Line<'static>] {
        let s = self.scroll.min(self.rows.len());
        &self.rows[s..s.saturating_add(height).min(self.rows.len())]
    }

    /// Copy provenance for exactly the same visible rows as [`Self::visible`].
    pub fn visible_copy_rows(&self, height: usize) -> &[CopyRow] {
        let start = self.scroll.min(self.copy_rows.len());
        &self.copy_rows[start..start.saturating_add(height).min(self.copy_rows.len())]
    }

    /// Images drawn by items that overlap the viewport (as last laid out):
    /// the host transmits these before the rows reach the terminal.
    pub fn visible_images(&self, height: usize) -> Vec<Arc<Placement>> {
        let (top, bottom) = (self.scroll, self.scroll.saturating_add(height));
        self.placed
            .iter()
            .filter(|p| p.start < bottom && p.start + p.len > top)
            .filter_map(|p| self.cache.get(&p.id))
            .flat_map(|r| r.images.iter().cloned())
            .collect()
    }

    /// Ids of every image the current layout draws, visible or not; the host
    /// deletes transmitted images that are no longer among them.
    pub fn image_ids(&self) -> HashSet<u32> {
        self.placed
            .iter()
            .filter_map(|p| self.cache.get(&p.id))
            .flat_map(|r| r.images.iter().map(|i| i.id))
            .collect()
    }

    pub fn max_scroll(&self, height: usize) -> usize {
        self.rows.len().saturating_sub(height)
    }

    /// Viewport row -> item. The separate wait result in All is a message
    /// hit, not the enclosing tool's expansion control.
    pub(crate) fn hit(&self, y: usize) -> Option<Hit> {
        let row = self.scroll.checked_add(y)?;
        let i = self.placed.partition_point(|p| p.start + p.len <= row);
        let p = self.placed.get(i).filter(|p| row >= p.start)?;
        Some(if p.tool && (p.heading == 0 || row == p.start) {
            Hit::Tool(p.id)
        } else {
            Hit::Item(p.id)
        })
    }

    pub fn toggle(&mut self, id: ItemId) {
        if !self.expanded.remove(&id) {
            self.expanded.insert(id);
        }
    }

    /// Click a mapped message to select it without changing its read state.
    /// Bare tool chrome (including All's verified wait) expands locally.
    pub fn click(&mut self, y: usize) -> bool {
        match self.hit(y) {
            Some(Hit::Tool(id)) => {
                self.focused = Some(id);
                if !self.placed.iter().any(|p| {
                    p.id == id
                        && p.chat_selectable
                        && (p.heading == 0 || self.chat_blocks.get(&id) == Some(&Some(true)))
                }) {
                    self.toggle(id);
                }
                true
            }
            Some(Hit::Item(id))
                if self
                    .placed
                    .iter()
                    .any(|p| p.id == id && (p.reply || p.chat_selectable)) =>
            {
                self.focused = Some(id);
                true
            }
            _ => false,
        }
    }

    /// Move focus between tools, replies and mapped chat blocks. Returns
    /// whether a different item was selected, not just revealed.
    pub fn focus_step(&mut self, forward: bool, height: usize) -> bool {
        if height == 0 {
            return false;
        }
        let previous = self.focused;
        let tools: Vec<&Placed> = self
            .placed
            .iter()
            .filter(|p| p.tool || p.reply || p.chat_selectable)
            .collect();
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
            self.reveal_focus(height);
        }
        self.focused != previous
    }

    /// After a prepend, only consider newly added native items. A layout
    /// change or an indexed excerpt is not a match from the older page.
    pub fn focus_last_prepended(&mut self, count: usize, height: usize) -> bool {
        let Some(item) = self
            .placed
            .iter()
            .rfind(|p| p.id < count as ItemId && (p.tool || p.reply || p.chat_selectable))
        else {
            return false;
        };
        self.focused = Some(item.id);
        self.reveal_focus(height);
        true
    }

    /// Scroll just enough to show the selected heading.
    pub fn reveal_focus(&mut self, height: usize) {
        if let Some(start) = self
            .focused
            .and_then(|id| self.chat_heading_row(id).or_else(|| self.item_start(id)))
        {
            if start < self.scroll {
                self.scroll = start;
            } else if height != 0 && start >= self.scroll.saturating_add(height) {
                self.scroll = start + 1 - height;
            }
        }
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
