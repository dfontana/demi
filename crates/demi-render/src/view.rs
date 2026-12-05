//! Transcript layout with per-item line cache, expand/collapse state and row hit-testing.
//! Because every rendered `Line` fits the width, screen row y maps to `rows[scroll + y]`.
use crate::graphics::{Gfx, Kitty, Placement};
use crate::model::{Item, ItemBody, ItemId, Level};
use crate::project::{self, Activity, Groups, Projection, Scope};
use crate::selection::{CopyRow, Row};
use crate::theme;
use crate::wrap::{wrap_rows, wrap_rows_indent};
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
    len: usize,
    tool: bool,
}

/// How far tool, thinking and mail blocks sit right of prose.
pub(crate) const BLOCK_INDENT: usize = 2;

#[derive(Debug, PartialEq, Eq)]
struct Key {
    rev: u64,
    width: usize,
    expanded: bool,
    graphics: Option<Kitty>,
    projection: Projection,
}

struct Rendered {
    key: Key,
    lines: Vec<Row>,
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
    general: Option<Scope>,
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

fn render_item(item: &Item, width: usize, expanded: bool, gfx: Option<&mut Gfx<'_>>) -> Vec<Row> {
    // Blocks render narrower, then shift right (only once there's room to).
    let block = class(&item.body) == Class::Block;
    let indent = if block && width > BLOCK_INDENT + 1 {
        BLOCK_INDENT
    } else {
        0
    };
    let inner = width - indent;
    match &item.body {
        // Pushed results, agent messages and requests arrive as user prompts:
        // one collapsed row each; the owner's own text stays verbatim.
        ItemBody::Mail(text) => {
            indented(crate::tool::mail_lines(text, inner, expanded, gfx), indent)
        }
        // `theme::OWNER`, flush left, so the owner's turns stand out.
        ItemBody::User(text) => wrap_rows_indent(
            Line::from(Span::raw(text.clone())).style(theme::OWNER),
            width,
            Some(0),
        ),
        ItemBody::Assistant(md) => crate::markdown::markdown_rows(md, width, gfx),
        ItemBody::Image(img) => crate::graphics::lines(img, width, gfx),
        ItemBody::Thinking { text } => {
            indented(crate::tool::thinking_rows(text, inner, expanded), indent)
        }
        ItemBody::Tool(t) => indented(crate::tool::tool_rows(t, inner, expanded, gfx), indent),
        ItemBody::Notice { level, text } => {
            let style = match level {
                Level::Info => theme::MUTED,
                Level::Warn => theme::ATTENTION,
                Level::Error => theme::ERROR,
            };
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
                .collect()
        }
    }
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
        if entries.len() < self.entries.len() {
            // A different transcript (e.g. re-hydrated): start over. Item ids
            // and revisions restart too, so cached lines are no longer valid.
            self.entries.clear();
            self.items.clear();
            self.cache.clear();
            self.project_activity.clear();
            self.stamp = None;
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
            if let Some(activity) = crate::acp::project_activity(e) {
                self.project_activity.insert(i as ItemId, activity);
            } else {
                self.project_activity.remove(&(i as ItemId));
            }
        }
    }

    /// Project General using the current director and its live lead labels.
    /// Quiet suppresses generic machinery, not correspondence. A transcript
    /// outside General uses the native layout unchanged.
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

    /// Re-flatten (cheap: cached per item by revision/width/view state).
    pub fn layout(&mut self, width: usize) -> &[Line<'static>] {
        if self.stamp.as_ref().is_some_and(|stamp| {
            stamp.width == width
                && stamp.graphics == self.graphics
                && stamp.focused == self.focused
                && stamp.expanded == self.expanded
                && stamp.items.len() == self.items.len()
                && stamp
                    .items
                    .iter()
                    .zip(&self.items)
                    .all(|(&(id, rev), item)| id == item.id && rev == item.rev)
        }) {
            return &self.rows;
        }
        self.stamp = Some(Stamp {
            width,
            graphics: self.graphics,
            focused: self.focused,
            expanded: self.expanded.clone(),
            items: self.items.iter().map(|item| (item.id, item.rev)).collect(),
        });
        self.rows.clear();
        self.copy_rows.clear();
        self.placed.clear();
        let live_ids: HashSet<_> = self.items.iter().map(|item| item.id).collect();
        self.cache.retain(|id, _| live_ids.contains(id));
        if width == 0 {
            return &self.rows;
        }
        let scope = self.general.as_ref();
        let quiet = scope.is_some_and(|s| !s.raw);
        let groups = Groups::new(
            scope,
            self.items
                .iter()
                .filter_map(|item| self.project_activity.get(&item.id).map(|a| (item.id, a))),
        );
        let mut previous = None;
        let mut after_owner = false;
        for item in &self.items {
            let activity = self.project_activity.get(&item.id);
            let projection = groups.project(scope, item.id, activity);
            let here = match &projection {
                Projection::Native => {
                    if quiet
                        && (matches!(item.body, ItemBody::Thinking { .. })
                            || matches!(&item.body, ItemBody::Tool(t) if activity.is_none() && !project::plausible_mail(t)))
                    {
                        continue;
                    }
                    class(&item.body)
                }
                Projection::Source { raw: true, .. } => Class::Block,
                Projection::OwnerText => Class::Prose,
                _ => Class::Project,
            };
            // A notice between prose and a block doesn't hide the change; the
            // owner's own messages always get a blank row above and below.
            let changed = here != Class::Notice && previous.is_some_and(|before| before != here);
            let owner = projection == Projection::OwnerText
                || projection == Projection::Native && matches!(item.body, ItemBody::User(_));
            if changed || after_owner || (owner || here == Class::Project) && !self.rows.is_empty()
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
            after_owner = owner;
            let key = Key {
                rev: item.rev,
                width,
                expanded: here == Class::Block && self.expanded.contains(&item.id),
                graphics: self.graphics,
                projection,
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
                    let lines = match &key.projection {
                        Projection::Native => render_item(item, width, key.expanded, gfx.as_mut()),
                        projection => {
                            project::rows(projection, &item.body, width, key.expanded, gfx.as_mut())
                        }
                    };
                    entry
                        .insert_entry(Rendered { key, lines, images })
                        .into_mut()
                }
            };
            self.placed.push(Placed {
                id: item.id,
                start: self.rows.len(),
                len: entry.lines.len(),
                tool: here == Class::Block,
            });
            let start = self.rows.len();
            self.rows
                .extend(entry.lines.iter().map(|row| row.line.clone()));
            // A focused block highlights its first row, outside the cache.
            if self.focused == Some(item.id)
                && here == Class::Block
                && let Some(first) = self.rows.get_mut(start)
            {
                first.style = first.style.patch(theme::HIGHLIGHT);
            }
            self.copy_rows
                .extend(entry.lines.iter().map(|row| row.copy.clone()));
        }
        if scope.is_some()
            && self
                .focused
                .is_some_and(|id| !self.placed.iter().any(|p| p.id == id && p.tool))
        {
            self.focused = None;
            if let Some(stamp) = &mut self.stamp {
                stamp.focused = None;
            }
        }
        &self.rows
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

    /// Viewport row -> item. Any row of a tool block (header or body) hits the tool.
    pub(crate) fn hit(&self, y: usize) -> Option<Hit> {
        let row = self.scroll.checked_add(y)?;
        let i = self.placed.partition_point(|p| p.start + p.len <= row);
        let p = self.placed.get(i).filter(|p| row >= p.start)?;
        Some(if p.tool {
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

    /// Mouse click: focus + toggle a tool, thinking or mail row. Returns whether anything changed.
    pub fn click(&mut self, y: usize) -> bool {
        match self.hit(y) {
            Some(Hit::Tool(id)) => {
                self.focused = Some(id);
                self.toggle(id);
                true
            }
            _ => false,
        }
    }

    /// `,`/`.`: move focus between tool, thinking and mail rows and keep the header on screen.
    pub fn focus_step(&mut self, forward: bool, height: usize) {
        if height == 0 {
            return;
        }
        let tools: Vec<&Placed> = self.placed.iter().filter(|p| p.tool).collect();
        let cur = self
            .focused
            .and_then(|f| tools.iter().position(|p| p.id == f));
        let next = match (cur, forward) {
            (None, true) => tools.iter().position(|p| p.start >= self.scroll),
            (None, false) => tools
                .iter()
                .rposition(|p| p.start < self.scroll.saturating_add(height)),
            (Some(i), true) => Some((i + 1).min(tools.len().saturating_sub(1))),
            (Some(i), false) => Some(i.saturating_sub(1)),
        };
        if let Some(p) = next.and_then(|i| tools.get(i)) {
            self.focused = Some(p.id);
            if p.start < self.scroll {
                self.scroll = p.start;
            }
            if p.start >= self.scroll.saturating_add(height) {
                self.scroll = p.start + 1 - height;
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
        if let Some(id) = self.focused {
            self.toggle(id);
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/view.rs"]
mod tests;
