//! Transcript layout with per-item line cache, expand/collapse state and row hit-testing.
//! Because every rendered `Line` fits the width, screen row y maps to `rows[scroll + y]`.
use crate::graphics::{Gfx, Kitty, Placement};
use crate::model::{Item, ItemBody, ItemId, Level};
use crate::selection::{CopyRow, Row};
use crate::theme;
use crate::wrap::{wrap_rows as wrap_line, wrap_rows_indent as wrap_line_indent};
use demi_protocol::event::TranscriptEntry;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    rev: u64,
    width: usize,
    expanded: bool,
    focused: bool,
    graphics: Option<Kitty>,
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

fn render_item(
    item: &Item,
    width: usize,
    expanded: bool,
    focused: bool,
    gfx: Option<&mut Gfx<'_>>,
) -> Vec<Row> {
    // Blocks render narrower, then shift right (only once there's room to).
    let block = class(&item.body) == Class::Block;
    let indent = if block && width > crate::tool::BLOCK_INDENT + 1 {
        crate::tool::BLOCK_INDENT
    } else {
        0
    };
    let inner = width - indent;
    let mut lines = match &item.body {
        // Pushed results, agent messages and requests arrive as user prompts:
        // one collapsed row each; the owner's own text stays verbatim.
        ItemBody::Mail(text) => {
            indented(crate::tool::mail_lines(text, inner, expanded, gfx), indent)
        }
        // Bold in the agent name's cyan, flush left, so the owner's turns stand out.
        ItemBody::User(text) => wrap_line_indent(
            Line::from(Span::raw(text.clone())).style(theme::OWNER),
            width,
            Some(0),
        ),
        ItemBody::Assistant(md) => crate::markdown::markdown_gfx(md, width, gfx),
        ItemBody::Image(img) => crate::graphics::lines(img, width, gfx)
            .into_iter()
            .map(Row::image)
            .collect(),
        ItemBody::Thinking { text } => {
            indented(crate::tool::thinking_rows(text, inner, expanded), indent)
        }
        ItemBody::Tool(t) => indented(crate::tool::tool_lines_gfx(t, inner, expanded, gfx), indent),
        ItemBody::Notice { level, text } => {
            let style = match level {
                Level::Info => theme::MUTED,
                Level::Warn => theme::ATTENTION,
                Level::Error => theme::ERROR,
            };
            text.lines()
                .flat_map(|l| {
                    wrap_line(
                        Line::from(Span::styled(
                            format!("{}{l}", theme::MIDDLE_DOT_PREFIX),
                            style,
                        )),
                        width,
                    )
                })
                .collect()
        }
    };
    if focused
        && block
        && let Some(first) = lines.first_mut()
    {
        first.line.style = first.line.style.patch(theme::HIGHLIGHT);
    }
    lines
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
        let mut previous = None;
        let mut after_owner = false;
        for item in &self.items {
            // A notice between prose and a block doesn't hide the change; the
            // owner's own messages always get a blank row above and below.
            let here = class(&item.body);
            let changed = here != Class::Notice && previous.is_some_and(|before| before != here);
            let owner = matches!(item.body, ItemBody::User(_));
            if changed || after_owner || owner && !self.rows.is_empty() {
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
                expanded: self.expanded.contains(&item.id),
                focused: self.focused == Some(item.id),
                graphics: self.graphics,
            };
            let render = || {
                let mut images = Vec::new();
                let mut gfx = key.graphics.map(|kitty| Gfx {
                    kitty,
                    placed: &mut images,
                });
                let lines = render_item(item, key.width, key.expanded, key.focused, gfx.as_mut());
                Rendered { key, lines, images }
            };
            // Vacant entries render once, even if the result has no lines.
            let entry = self
                .cache
                .entry(item.id)
                .and_modify(|entry| {
                    if entry.key != key {
                        *entry = render();
                    }
                })
                .or_insert_with(render);
            self.placed.push(Placed {
                id: item.id,
                start: self.rows.len(),
                len: entry.lines.len(),
                tool: here == Class::Block,
            });
            self.rows
                .extend(entry.lines.iter().map(|row| row.line.clone()));
            self.copy_rows
                .extend(entry.lines.iter().map(|row| row.copy.clone()));
        }
        &self.rows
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
mod tests {
    use super::*;
    use demi_protocol::acp::{ContentBlock, ContentChunk, SessionUpdate, TextContent};
    use demi_protocol::ids::Timestamp;
    use ratatui::style::Modifier;

    fn view(bodies: Vec<ItemBody>) -> TranscriptView {
        TranscriptView::new(
            bodies
                .into_iter()
                .enumerate()
                .map(|(id, body)| Item {
                    id: id as ItemId,
                    rev: 0,
                    body,
                })
                .collect(),
        )
    }

    fn plain(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn vacant_items_render_and_empty_results_stay_cached_until_invalidated() {
        let mut v = view(vec![
            ItemBody::Notice {
                level: Level::Info,
                text: String::new(),
            },
            ItemBody::Assistant("reply".into()),
        ]);
        assert_eq!(plain(v.layout(40)), ["reply"]);
        assert!(v.cache[&0].lines.is_empty());
        assert_eq!(v.placed[0].len, 0);
        assert_eq!(v.hit(0), Some(Hit::Item(1)));

        // Bodies without a revision bump must stay cached, including empty
        // bodies. Bump another item to bypass the whole-layout stamp.
        v.items[0].body = ItemBody::Notice {
            level: Level::Info,
            text: "new notice".into(),
        };
        v.items[1].rev += 1;
        assert_eq!(plain(v.layout(40)), ["reply"]);
        assert!(v.cache[&0].lines.is_empty());

        v.items[0].rev += 1;
        assert_eq!(plain(v.layout(40)), ["· new notice", "reply"]);
        assert_eq!(v.hit(0), Some(Hit::Item(0)));
    }

    #[test]
    fn named_key_invalidates_revision_width_focus_expansion_and_graphics() {
        let mut v = view(vec![ItemBody::Thinking {
            text: "first\n\nsecond".into(),
        }]);
        let collapsed = v.layout(40).to_vec();
        assert_eq!(collapsed.len(), 1);
        assert_eq!(
            v.cache[&0].key,
            Key {
                rev: 0,
                width: 40,
                expanded: false,
                focused: false,
                graphics: None,
            }
        );
        v.focus_step(true, 10);
        let focused = v.layout(40).to_vec();
        assert!(focused[0].style.add_modifier.contains(Modifier::REVERSED));
        assert!(v.cache[&0].key.focused);
        assert!(
            !focused[0].spans[0]
                .style
                .add_modifier
                .contains(Modifier::REVERSED)
        );

        v.toggle_focused();
        assert!(v.layout(40).len() > collapsed.len());
        assert!(v.cache[&0].key.expanded);
        v.items[0].body = ItemBody::Thinking {
            text: "changed".into(),
        };
        v.items[0].rev += 1;
        assert!(plain(v.layout(40)).join("\n").contains("changed"));
        assert_eq!(v.cache[&0].key.rev, 1);

        for width in 0..=4 {
            assert!(v.layout(width).iter().all(|line| line.width() <= width));
            if width == 0 {
                assert!(v.placed.is_empty());
                assert_eq!(v.hit(0), None);
            } else {
                assert_eq!(v.cache[&0].key.width, width);
                assert_eq!(v.hit(0), Some(Hit::Tool(0)));
            }
        }
        v.graphics = Some(Kitty::default());
        v.layout(40);
        assert_eq!(v.cache[&0].key.graphics, v.graphics);
        v.focused = None;
        v.expanded.clear();
        v.graphics = None;
        assert_eq!(plain(v.layout(40)), ["  changed"]);
        assert!(!v.cache[&0].key.focused);
        assert!(!v.cache[&0].key.expanded);
        assert_eq!(v.cache[&0].key.graphics, None);
    }

    #[test]
    fn cached_classes_preserve_owner_notice_spacing_and_block_hits() {
        let mut v = view(vec![
            ItemBody::User("owner".into()),
            ItemBody::Assistant("reply".into()),
            ItemBody::Notice {
                level: Level::Info,
                text: "notice".into(),
            },
            ItemBody::Thinking {
                text: "thought".into(),
            },
            ItemBody::Notice {
                level: Level::Warn,
                text: "warning".into(),
            },
            ItemBody::Mail("mail".into()),
            ItemBody::Assistant("answer".into()),
            ItemBody::User("next".into()),
            ItemBody::User("last".into()),
        ]);
        let expected = [
            "owner",
            "",
            "reply",
            "· notice",
            "",
            "  thought",
            "· warning",
            "  mail",
            "",
            "answer",
            "",
            "next",
            "",
            "last",
        ];
        assert_eq!(plain(v.layout(40)), expected);
        for row in [1, 4, 8, 10, 12] {
            assert_eq!(v.hit(row), None);
            assert!(!v.click(row));
        }
        assert_eq!(v.hit(3), Some(Hit::Item(2)));
        assert_eq!(v.hit(5), Some(Hit::Tool(3)));
        assert_eq!(v.hit(7), Some(Hit::Tool(5)));
        assert_eq!(v.hit(13), Some(Hit::Item(8)));
        v.scroll = 5;
        assert_eq!(v.hit(0), Some(Hit::Tool(3)));
        v.focus_step(true, 3);
        assert_eq!(v.focused, Some(3));
        v.focus_step(true, 3);
        assert_eq!(v.focused, Some(5));
        assert!(v.click(0));
        assert!(v.expanded.contains(&3));
        assert_eq!(v.hit(usize::MAX), None);
    }

    #[test]
    fn cached_image_placements_survive_reflatten_and_clear_at_zero_width() {
        // The adapter fixture's 1×1 PNG: no file or terminal access.
        let mut v = view(vec![
            ItemBody::Image(crate::model::Image {
                mime: "image/png".into(),
                data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==".into(),
            }),
            ItemBody::Assistant("reply".into()),
        ]);
        v.graphics = Some(Kitty::default());
        v.layout(40);
        let image = v.visible_images(1).pop().unwrap();
        assert_eq!(v.image_ids(), [image.id].into());
        assert_eq!(v.hit(0), Some(Hit::Item(0)));
        v.items[1].rev += 1;
        v.layout(40);
        assert!(Arc::ptr_eq(&image, &v.visible_images(1)[0]));
        v.scroll = 1;
        assert!(v.visible_images(1).is_empty());
        assert_eq!(v.image_ids(), [image.id].into());
        assert!(v.layout(0).is_empty());
        assert!(v.visible_images(10).is_empty());
        assert!(v.image_ids().is_empty());
        v.scroll = 0;
        v.layout(40);
        assert!(Arc::ptr_eq(&image, &v.visible_images(1)[0]));
        v.graphics = None;
        assert_eq!(plain(v.layout(40)), ["[image: image/png 1×1]", "reply"]);
        assert!(v.image_ids().is_empty());
    }

    #[test]
    fn sync_replacement_and_shrink_cannot_reuse_old_lines_or_hits() {
        let entry = |text: &str| TranscriptEntry {
            at: Timestamp(1),
            update: SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                TextContent::new(text),
            ))),
        };
        let mut v = TranscriptView::from_entries(&[entry("old"), entry("tail")]);
        assert_eq!(plain(v.layout(40)), ["old", "tail"]);
        v.sync(&[entry("replacement"), entry("tail")]);
        assert_eq!(plain(v.layout(40)), ["replacement", "tail"]);
        assert_eq!(v.cache[&0].key.rev, 1);
        assert_eq!(v.cache[&1].key.rev, 0);
        v.sync(&[entry("short")]);
        assert_eq!(plain(v.layout(40)), ["short"]);
        assert_eq!(v.cache[&0].key.rev, 0);
        assert_eq!(v.cache.len(), 1);
        assert_eq!(v.hit(0), Some(Hit::Item(0)));
        assert_eq!(v.hit(1), None);
        v.sync(&[]);
        assert!(v.layout(40).is_empty());
        assert!(v.cache.is_empty());
        assert!(v.placed.is_empty());
        assert_eq!(v.hit(0), None);
    }
}
