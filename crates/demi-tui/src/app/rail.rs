//! Compact presentation of the existing director roots and wide sidebar mouse gestures.
use super::{App, Focus, TREE_MIN_WIDTH, WHEEL_ROWS, scroll_into_view};
use crossterm::event::{MouseButton::Left, MouseEventKind};
use demi_protocol::ids::AgentId;
use demi_render::{theme, wrap};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    text::Line,
    widgets::{Block, Paragraph},
};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

#[cfg(test)]
#[path = "rail_tests.rs"]
mod tests;

pub(super) const WIDTH: u16 = 9;
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Pull five columns past the ordinary minimum before releasing to collapse.
const SNAP_WIDTH: u16 = TREE_MIN_WIDTH - 5;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Selection {
    Tree(Option<AgentId>),
    Director(AgentId),
}

struct Click {
    at: Position,
    selection: Option<Selection>,
    time: Instant,
}

fn same_click_site(first: Position, second: Position) -> bool {
    first.y == second.y && first.x.abs_diff(second.x) <= 1
}

struct Press {
    click: Click,
    divider: bool,
    dragged: bool,
    preview_width: Option<u16>,
}

#[derive(Default)]
pub(super) struct DirectorRail {
    pub(super) collapsed: bool,
    pub(super) area: Rect,
    /// Clickable interior of each drawn rail row, independent of its label.
    labels: Vec<(Rect, AgentId)>,
    scroll: usize,
    height: usize,
    owner: Option<(usize, AgentId)>,
    pressed: Option<Press>,
    pending: Option<Click>,
}

impl DirectorRail {
    pub(super) fn clear_hits(&mut self) {
        self.area = Rect::default();
        self.labels.clear();
    }

    pub(super) fn cancel_click(&mut self) {
        self.pressed = None;
        self.pending = None;
    }

    pub(super) fn preview_width(&self) -> Option<u16> {
        self.pressed.as_ref()?.preview_width
    }
}

fn label(name: &str, width: usize) -> Line<'static> {
    let visible: String = name.chars().filter(|ch| !ch.is_control()).collect();
    let prefix: String = visible.graphemes(true).take(3).collect();
    wrap::truncate(Line::from(prefix), width).centered()
}

impl App {
    pub(super) fn side_tree_has_chat(&self) -> bool {
        !self.feature_review_open && !matches!(self.focus, Focus::Board | Focus::Inbox)
    }

    pub(super) fn draw_rail(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let block = Block::bordered()
            .title("Threads")
            .border_style(if self.focus == Focus::Tree {
                theme::ACCENT
            } else {
                theme::MUTED
            });
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let height = usize::from(inner.height);
        let width = usize::from(inner.width);
        if height == 0 || width == 0 {
            return;
        }
        let roots: Vec<_> = self
            .director_roots()
            .into_iter()
            .map(|root| (root.id.clone(), label(&root.name, width)))
            .collect();
        let owner = self
            .selected
            .as_ref()
            .and_then(|id| self.director_root_for(id))
            .and_then(|id| roots.iter().position(|(root, _)| root == &id).zip(Some(id)));
        if self.rail.owner != owner || self.rail.height != height {
            if let Some((index, _)) = &owner {
                scroll_into_view(&mut self.rail.scroll, *index, height);
            }
            self.rail.owner = owner;
            self.rail.height = height;
        }
        self.rail.scroll = self.rail.scroll.min(roots.len().saturating_sub(height));
        for (i, (root, label)) in roots
            .into_iter()
            .skip(self.rail.scroll)
            .take(height)
            .enumerate()
        {
            let row = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
            let style = if self.rail.owner.as_ref().is_some_and(|(_, id)| id == &root) {
                theme::SELECTED
            } else {
                theme::ACCENT
            };
            frame.render_widget(Paragraph::new(label.style(style)), row);
            self.rail.labels.push((row, root));
        }
    }

    fn sidebar_selection(&self, at: Position) -> Option<Selection> {
        if self.rail.collapsed {
            return self
                .rail
                .labels
                .iter()
                .find_map(|(row, id)| row.contains(at).then(|| Selection::Director(id.clone())));
        }
        let area = self.rail.area;
        let on_row = at.y > area.y
            && at.y.saturating_add(1) < area.bottom()
            && at.x.saturating_add(1) < area.right();
        let id = on_row
            .then(|| {
                let index = self.tree_scroll + usize::from(at.y.saturating_sub(area.y + 1));
                self.visible_agents()
                    .get(index)
                    .map(|tree| tree.row.id.clone())
            })
            .flatten();
        Some(Selection::Tree(id))
    }

    /// Run a pending single before a different deliberate action (e.g. clicking a
    /// row then typing). A second press on that same cell reserves it for a pair.
    pub(super) fn finish_sidebar_click(&mut self) {
        let pending = self.rail.pending.take();
        let pressed = self.rail.pressed.take().is_some();
        if pressed
            || !self.side_tree_has_chat()
            || self.director_create.is_some()
            || self.help
            || self.popup.picker.is_some()
            || self.remove.is_some()
            || self.kill_armed()
        {
            return;
        }
        let Some(click) = pending.filter(|click| self.rail.area.contains(click.at)) else {
            return;
        };
        match click.selection {
            Some(Selection::Tree(id)) => {
                if let Some(id) = id {
                    if !self.agents.iter().any(|row| row.id == id) {
                        return;
                    }
                    self.selected = Some(id);
                }
                self.tree_free_scroll = false;
                self.focus = Focus::Tree;
            }
            Some(Selection::Director(id)) => self.select_director_thread(&id),
            None => return,
        }
        self.dirty = true;
    }

    pub(super) fn expire_sidebar_click(&mut self, now: Instant) {
        if self.rail.pressed.is_none()
            && self
                .rail
                .pending
                .as_ref()
                .is_some_and(|click| now.duration_since(click.time) > DOUBLE_CLICK)
        {
            self.finish_sidebar_click();
        }
    }

    fn toggle_sidebar(&mut self) {
        self.rail.collapsed = !self.rail.collapsed;
        self.rail.cancel_click();
        self.rail.clear_hits();
        self.hit_rects.tree_rect = Rect::default();
        self.dirty = true;
    }

    /// A completed pair on the same sidebar row within a column toggles instead
    /// of selecting.
    /// Divider motion captures the drag and previews a regular resize; only the
    /// release can snap closed, without replacing the saved expanded width.
    pub(super) fn rail_mouse(&mut self, kind: MouseEventKind, at: Position, now: Instant) -> bool {
        match kind {
            MouseEventKind::Down(Left) => {
                if self.rail.pending.as_ref().is_some_and(|c| {
                    !same_click_site(c.at, at) || now.duration_since(c.time) > DOUBLE_CLICK
                }) {
                    self.finish_sidebar_click();
                }
                if !self.rail.area.contains(at) {
                    self.rail.cancel_click();
                    return false;
                }
                if self.rail.pressed.is_some() {
                    self.rail.cancel_click();
                }
                self.rail.pressed = Some(Press {
                    click: Click {
                        at,
                        selection: self.sidebar_selection(at),
                        time: now,
                    },
                    divider: !self.rail.collapsed
                        && at.x.saturating_add(1) == self.rail.area.right(),
                    dragged: false,
                    preview_width: None,
                });
                true
            }
            MouseEventKind::Drag(Left) if self.rail.pressed.is_some() => {
                self.rail.pending = None;
                let press = self.rail.pressed.as_mut().unwrap();
                press.dragged = true;
                if press.divider {
                    press.preview_width =
                        Some(at.x.saturating_sub(self.rail.area.x).saturating_add(1));
                    self.focus = Focus::Tree;
                    self.dirty = true;
                }
                true
            }
            MouseEventKind::Up(Left) => {
                let Some(press) = self.rail.pressed.take() else {
                    return false;
                };
                if press.divider && (press.dragged || at.x != press.click.at.x) {
                    let width = at.x.saturating_sub(self.rail.area.x).saturating_add(1);
                    self.focus = Focus::Tree;
                    if width <= SNAP_WIDTH {
                        self.toggle_sidebar();
                    } else {
                        self.tree_width = Some(width);
                        self.rail.pending = None;
                        self.dirty = true;
                    }
                    return true;
                }
                let first = self.rail.pending.take();
                if !press.dragged
                    && at == press.click.at
                    && self.rail.area.contains(at)
                    && now.duration_since(press.click.time) <= DOUBLE_CLICK
                    && self.sidebar_selection(at) == press.click.selection
                {
                    if first.is_some_and(|c| same_click_site(c.at, at)) {
                        self.toggle_sidebar();
                    } else {
                        self.rail.pending = Some(Click {
                            time: now,
                            ..press.click
                        });
                    }
                }
                true
            }
            MouseEventKind::Moved => false,
            _ => {
                self.finish_sidebar_click();
                if !self.rail.collapsed || !self.rail.area.contains(at) {
                    return false;
                }
                match kind {
                    MouseEventKind::ScrollDown => self.rail.scroll += WHEEL_ROWS,
                    MouseEventKind::ScrollUp => {
                        self.rail.scroll = self.rail.scroll.saturating_sub(WHEEL_ROWS)
                    }
                    _ => return false,
                }
                self.dirty = true;
                true
            }
        }
    }
}
