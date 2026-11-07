//! Transcript layout with per-item line cache, expand/collapse state and row hit-testing.
//! Because every rendered `Line` fits the width, screen row y maps to `rows[scroll + y]`.
use crate::graphics::{Gfx, Kitty, Placement};
use crate::model::{Item, ItemBody, ItemId, Level};
use crate::wrap::{wrap_line, wrap_line_indent};
use demi_protocol::event::TranscriptEntry;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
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
type Key = (u64, usize, bool, bool, Option<Kitty>); // rev, width, expanded, focused, graphics

struct Rendered {
    key: Key,
    lines: Vec<Line<'static>>,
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
    /// The band behind the agent's own replies (a director's), so they stand
    /// apart from the mail it receives (DESIGN §12).
    tint: Option<Style>,
    cache: HashMap<ItemId, Rendered>,
    /// The entries the items were last built from (see [`Self::sync`]).
    entries: Vec<TranscriptEntry>,
    rows: Vec<Line<'static>>,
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

/// `lines` on a full-width band; a span's or line's own colours win.
fn tinted(lines: Vec<Line<'static>>, width: usize, band: Style) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|mut l| {
            let pad = width.saturating_sub(l.width());
            if pad > 0 {
                l.spans.push(Span::raw(" ".repeat(pad)));
            }
            l.style = band.patch(l.style);
            l
        })
        .collect()
}

fn render_item(
    item: &Item,
    width: usize,
    expanded: bool,
    focused: bool,
    gfx: Option<&mut Gfx<'_>>,
    tint: Option<Style>,
) -> Vec<Line<'static>> {
    match &item.body {
        // Pushed results, agent messages and requests arrive as user prompts:
        // one collapsed row each; the owner's own text stays verbatim.
        ItemBody::Mail(text) => crate::tool::mail_lines(text, width, expanded, focused, gfx),
        ItemBody::User(text) => wrap_line_indent(
            Line::from(vec![Span::raw("› "), Span::raw(text.clone())]).bold(),
            width,
            Some(2),
        ),
        ItemBody::Assistant(md) => {
            let lines = crate::markdown::markdown_gfx(md, width, gfx);
            match tint {
                Some(band) => tinted(lines, width, band),
                None => lines,
            }
        }
        ItemBody::Image(img) => crate::graphics::lines(img, width, gfx),
        ItemBody::Thinking { text, redacted } => {
            crate::tool::thinking_lines(text, *redacted, width, expanded, focused)
        }
        ItemBody::Tool(t) => crate::tool::tool_lines_gfx(t, width, expanded, focused, gfx),
        ItemBody::Notice { level, text } => {
            let style = match level {
                Level::Info => Style::new().dim(),
                Level::Warn => Style::new().yellow(),
                Level::Error => Style::new().red(),
            };
            text.lines()
                .flat_map(|l| wrap_line(Line::from(Span::styled(format!("· {l}"), style)), width))
                .collect()
        }
    }
}

impl TranscriptView {
    /// Sets the replies' background band; a change re-renders every item.
    pub fn set_tint(&mut self, tint: Option<Style>) {
        if self.tint != tint {
            self.tint = tint;
            self.cache.clear();
            self.stamp = None;
        }
    }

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
        }
        for (i, e) in entries.iter().enumerate() {
            match self.entries.get(i) {
                Some(old) if old == e => {}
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
        self.placed.clear();
        let live_ids: HashSet<_> = self.items.iter().map(|item| item.id).collect();
        self.cache.retain(|id, _| live_ids.contains(id));
        if width == 0 {
            return &self.rows;
        }
        for item in &self.items {
            let tool = matches!(
                item.body,
                ItemBody::Tool(_) | ItemBody::Thinking { .. } | ItemBody::Mail(_)
            );
            let key = (
                item.rev,
                width,
                self.expanded.contains(&item.id),
                self.focused == Some(item.id),
                self.graphics,
            );
            let entry = self.cache.entry(item.id).or_insert_with(|| Rendered {
                key,
                lines: Vec::new(),
                images: Vec::new(),
            });
            if entry.key != key || entry.lines.is_empty() {
                let mut images = Vec::new();
                let mut gfx = self.graphics.map(|kitty| Gfx {
                    kitty,
                    placed: &mut images,
                });
                let lines = render_item(item, width, key.2, key.3, gfx.as_mut(), self.tint);
                *entry = Rendered { key, lines, images };
            }
            self.placed.push(Placed {
                id: item.id,
                start: self.rows.len(),
                len: entry.lines.len(),
                tool,
            });
            self.rows.extend(entry.lines.iter().cloned());
        }
        &self.rows
    }

    pub fn visible(&self, height: usize) -> &[Line<'static>] {
        let s = self.scroll.min(self.rows.len());
        &self.rows[s..s.saturating_add(height).min(self.rows.len())]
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
    pub fn hit(&self, y: usize) -> Option<Hit> {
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
