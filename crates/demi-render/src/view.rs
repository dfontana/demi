//! Transcript layout with per-item line cache, expand/collapse state and row hit-testing.
//! Because every rendered `Line` fits the width, screen row y maps to `rows[scroll + y]`.
use crate::model::{Item, ItemBody, ItemId, Level};
use crate::wrap::{wrap_line, wrap_line_indent};
use demi_protocol::event::TranscriptEntry;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// A tool or thinking row (header or expanded body): these expand.
    Tool(ItemId),
    Item(ItemId),
}

struct Placed {
    id: ItemId,
    start: usize,
    len: usize,
    tool: bool,
}
type Key = (u64, usize, bool, bool); // rev, width, expanded, focused

#[derive(Default)]
pub struct TranscriptView {
    pub items: Vec<Item>,
    pub expanded: HashSet<ItemId>,
    pub focused: Option<ItemId>,
    pub scroll: usize,
    cache: HashMap<ItemId, (Key, Vec<Line<'static>>)>,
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
    focused: Option<ItemId>,
    expanded: HashSet<ItemId>,
    items: Vec<(ItemId, u64)>,
}

fn render_item(item: &Item, width: usize, expanded: bool, focused: bool) -> Vec<Line<'static>> {
    match &item.body {
        // Pushed results and agent messages arrive as user prompts: render Demi's
        // envelopes; the owner's own text stays verbatim.
        ItemBody::User(text) if width > 2 && crate::markup::envelopes(text).is_some() => {
            crate::markdown(text, width - 2)
                .into_iter()
                .enumerate()
                .map(|(i, mut l)| {
                    l.spans
                        .insert(0, Span::raw(if i == 0 { "› " } else { "  " }));
                    l
                })
                .collect()
        }
        ItemBody::User(text) => wrap_line_indent(
            Line::from(vec![Span::raw("› "), Span::raw(text.clone())]).bold(),
            width,
            Some(2),
        ),
        ItemBody::Assistant(md) => crate::markdown(md, width),
        ItemBody::Thinking { text, redacted } => {
            crate::tool::thinking_lines(text, *redacted, width, expanded, focused)
        }
        ItemBody::Tool(t) => crate::tool::tool_lines(t, width, expanded, focused),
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
            let tool = matches!(item.body, ItemBody::Tool(_) | ItemBody::Thinking { .. });
            let key = (
                item.rev,
                width,
                self.expanded.contains(&item.id),
                self.focused == Some(item.id),
            );
            let entry = self
                .cache
                .entry(item.id)
                .or_insert_with(|| (key, Vec::new()));
            if entry.0 != key || entry.1.is_empty() {
                *entry = (key, render_item(item, width, key.2, key.3));
            }
            self.placed.push(Placed {
                id: item.id,
                start: self.rows.len(),
                len: entry.1.len(),
                tool,
            });
            self.rows.extend(entry.1.iter().cloned());
        }
        &self.rows
    }

    pub fn visible(&self, height: usize) -> &[Line<'static>] {
        let s = self.scroll.min(self.rows.len());
        &self.rows[s..s.saturating_add(height).min(self.rows.len())]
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

    /// Mouse click: focus + toggle a tool or thinking row. Returns whether anything changed.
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

    /// `,`/`.`: move focus between tool and thinking rows and keep the header on screen.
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
