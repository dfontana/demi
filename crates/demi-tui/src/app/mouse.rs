use super::{
    App, AtState, COPY_TOAST_DURATION, Focus, TranscriptDrag, WHEEL_ROWS, clipboard_unavailable,
};
use crossterm::event::{MouseButton::Left, MouseEventKind};
use demi_render::selection::selected_text;
use ratatui::layout::Position;
use std::time::Instant;

/// A list scroll offset moved one wheel notch (`kind` is a wheel event).
fn wheel(scroll: usize, kind: MouseEventKind) -> usize {
    if kind == MouseEventKind::ScrollDown {
        scroll.saturating_add(WHEEL_ROWS)
    } else {
        scroll.saturating_sub(WHEEL_ROWS)
    }
}

impl App {
    pub(super) fn paste(&mut self, text: &str) {
        self.finish_sidebar_click();
        self.transcript_drag = None;
        if self.kill_armed() {
            self.cancel_kill();
            return;
        }
        if self.remove_dialog_swallows_pointer(false) {
            return;
        }
        if let Some(dialog) = &mut self.director_create {
            if !dialog.repo_focused {
                dialog
                    .name
                    .extend(text.chars().filter(|ch| !ch.is_control()));
                self.dirty = true;
            }
            return;
        }
        self.sync_editor_agent();
        if self.help {
            return;
        }
        if self
            .popup
            .picker
            .as_ref()
            .is_some_and(|picker| picker.kind == super::PickerKind::Model)
        {
            self.paste_model_picker_query(text);
        } else if self.focus == Focus::Input {
            self.editor.paste(text);
            self.editor_revision += 1;
        } else if self.focus == Focus::Inbox
            && self.inbox_editor_active()
            && (!self.hit_rects.narrow || self.inbox.detail_open)
        {
            self.inbox.editor.paste(text);
            self.inbox.revision += 1;
        }
    }

    pub(super) fn mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) {
        self.mouse_at(kind, x, y, Instant::now());
    }

    pub(super) fn mouse_at(&mut self, kind: MouseEventKind, x: u16, y: u16, now: Instant) {
        if self.kill_armed() {
            self.rail.cancel_click();
            self.transcript_drag = None;
            self.tree_resizing = false;
            self.cancel_kill();
            return;
        }
        if self.remove_dialog_swallows_pointer(matches!(kind, MouseEventKind::Down(Left))) {
            self.rail.cancel_click();
            self.transcript_drag = None;
            self.tree_resizing = false;
            return;
        }
        // Modal overlays own the screen; clicks never reach the panes behind.
        if self.director_create.is_some() || self.help || self.popup.picker.is_some() {
            self.rail.cancel_click();
            self.transcript_drag = None;
            self.tree_resizing = false;
            return;
        }
        if self.leader_deadline.is_some() || !self.side_tree_has_chat() {
            self.rail.cancel_click();
        } else if self.rail_mouse(kind, Position::new(x, y), now) {
            self.transcript_drag = None;
            self.tree_resizing = false;
            return;
        }
        if self.resize_tree(kind, x, y) {
            return;
        }
        if self.drag_mouse(kind, x, y, now) {
            return;
        }
        if self.focus == Focus::Board {
            match kind {
                MouseEventKind::ScrollDown | MouseEventKind::ScrollUp
                    if self.hit_rects.board_content.contains(Position::new(x, y)) =>
                {
                    let delta = if kind == MouseEventKind::ScrollDown {
                        WHEEL_ROWS as isize
                    } else {
                        -(WHEEL_ROWS as isize)
                    };
                    if self.board.is_detail() {
                        self.board.scroll_detail(delta);
                    } else {
                        self.board.scroll_list(delta);
                    }
                    self.dirty = true;
                }
                MouseEventKind::Down(Left)
                    if self.hit_rects.tree_rect.contains(Position::new(x, y)) =>
                {
                    let row = self.tree_scroll
                        + y.saturating_sub(self.hit_rects.tree_rect.y + 1) as usize;
                    if let Some(tree) = self.visible_agents().get(row) {
                        self.selected = Some(tree.row.id.clone());
                        self.open_board();
                    }
                }
                _ => {}
            }
            return;
        }
        if self.focus == Focus::Inbox
            && let MouseEventKind::Down(Left) = kind
            && self.hit_rects.inbox_list_rect.contains(Position::new(x, y))
        {
            let index =
                self.inbox.scroll + y.saturating_sub(self.hit_rects.inbox_list_rect.y) as usize;
            if index < self.inbox.requests.len() {
                self.inbox.awaiting_custom_step = None;
                if index != self.inbox.index {
                    self.inbox.index = index;
                    self.refresh_form();
                    self.reset_inbox_editor();
                } else {
                    self.inbox.free_scroll = false;
                }
                self.dirty = true;
            }
            return;
        }
        if self.focus == Focus::Inbox
            && matches!(kind, MouseEventKind::ScrollDown | MouseEventKind::ScrollUp)
            && self.hit_rects.inbox_list_rect.contains(Position::new(x, y))
        {
            self.inbox.scroll = wheel(self.inbox.scroll, kind);
            self.inbox.free_scroll = true;
            self.dirty = true;
            return;
        }
        if let MouseEventKind::Down(Left) = kind
            && let Some((popup, start)) = self.hit_rects.slash_popup
            && popup.contains(Position::new(x, y))
        {
            let row = y.saturating_sub(popup.y + 1) as usize;
            let count = match self.at_matches() {
                Some((_, _, AtState::Ready(matches))) => matches.len(),
                _ => self.slash_matches().map_or(0, |m| m.len()),
            };
            if row < popup.height.saturating_sub(2) as usize && start + row < count {
                self.popup.slash_index = start + row;
                self.popup.slash_chosen = true;
            }
            return;
        }
        if matches!(kind, MouseEventKind::Down(_)) {
            self.tree_free_scroll = false;
        }
        match kind {
            MouseEventKind::Down(Left) => {
                if self.hit_rects.tree_rect.contains(Position::new(x, y)) {
                    // Only drawn rows select: the borders (the bottom one
                    // shows the selected name) just focus the tree.
                    let tree = self.hit_rects.tree_rect;
                    let on_row = y > tree.y && y + 1 < tree.bottom();
                    let row = self.tree_scroll + y.saturating_sub(tree.y + 1) as usize;
                    if let Some(tree) = self.visible_agents().get(row).filter(|_| on_row) {
                        self.selected = Some(tree.row.id.clone());
                        // On a narrow terminal a tap opens the agent: only one
                        // pane shows, so selecting alone would change nothing.
                        self.focus = if self.hit_rects.narrow {
                            Focus::Transcript
                        } else {
                            Focus::Tree
                        };
                    } else {
                        self.focus = Focus::Tree;
                    }
                } else if self.transcript_visible(x, y) {
                    // The toast is chrome, not transcript text. A new drag dismisses it.
                    if self.copied_until.take().is_some()
                        && y == self.hit_rects.transcript_inner.y
                        && self.hit_rects.transcript_inner.width >= 7
                        && x >= self.hit_rects.transcript_inner.right() - 7
                    {
                        return;
                    }
                    let row = y.saturating_sub(self.hit_rects.transcript_inner.y) as usize;
                    let rows = self
                        .transcript
                        .view
                        .visible_copy_rows(self.hit_rects.transcript_inner.height as usize)
                        .to_vec();
                    let column = usize::from(x - self.hit_rects.transcript_inner.x);
                    let selectable = rows.get(row).is_some_and(|r| r.contains(column));
                    self.transcript_drag = Some(TranscriptDrag {
                        rows,
                        rect: self.hit_rects.transcript_inner,
                        scroll: self.transcript.view.scroll,
                        agent: self.selected.clone(),
                        anchor: (row, column),
                        end: (row, column),
                        selectable,
                        moved: false,
                    });
                    self.focus = Focus::Transcript;
                } else if self.hit_rects.input_rect.contains(Position::new(x, y)) {
                    self.focus = Focus::Input;
                }
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp
                if self.hit_rects.tree_rect.contains(Position::new(x, y)) =>
            {
                self.tree_scroll = wheel(self.tree_scroll, kind);
                self.tree_free_scroll = true;
            }
            MouseEventKind::ScrollDown if self.transcript_visible(x, y) => {
                self.transcript.view.scroll += WHEEL_ROWS;
            }
            MouseEventKind::ScrollUp if self.transcript_visible(x, y) => {
                self.scroll_up(WHEEL_ROWS);
            }
            _ => {}
        }
    }

    /// A left-button drag from the side tree's right border sets its width
    /// for this session. Returns whether the event was the resize's.
    fn resize_tree(&mut self, kind: MouseEventKind, x: u16, y: u16) -> bool {
        let tree = self.hit_rects.tree_rect;
        match kind {
            MouseEventKind::Down(Left)
                if !self.hit_rects.narrow
                    && tree.width > 0
                    && x + 1 == tree.right()
                    && (tree.y..tree.bottom()).contains(&y) =>
            {
                self.transcript_drag = None;
                self.tree_resizing = true;
                self.focus = Focus::Tree;
                self.dirty = true;
                true
            }
            MouseEventKind::Drag(Left) | MouseEventKind::Up(Left) if self.tree_resizing => {
                // The narrow layout has no divider: drop the gesture.
                if self.hit_rects.narrow {
                    self.tree_resizing = false;
                    return true;
                }
                // The release point counts too: terminals may report no
                // motion between press and release.
                let width = (x + 1).saturating_sub(tree.x);
                if self.tree_width != Some(width) {
                    self.tree_width = Some(width);
                    self.dirty = true;
                }
                if matches!(kind, MouseEventKind::Up(Left)) {
                    self.tree_resizing = false;
                }
                true
            }
            MouseEventKind::Moved => false,
            _ => {
                self.tree_resizing = false;
                false
            }
        }
    }

    /// Drag/release is captured even outside the transcript, never activating another pane.
    pub(super) fn drag_mouse(
        &mut self,
        kind: MouseEventKind,
        x: u16,
        y: u16,
        now: Instant,
    ) -> bool {
        if !matches!(kind, MouseEventKind::Drag(Left) | MouseEventKind::Up(Left)) {
            if !matches!(kind, MouseEventKind::Moved) {
                self.transcript_drag = None;
            }
            return false;
        }
        let Some(mut drag) = self.transcript_drag.take() else {
            return false;
        };
        if !self.drag_matches(&drag) {
            return true;
        }
        drag.end = drag.endpoint(x, y);
        drag.moved |= drag.end != drag.anchor;
        if kind == MouseEventKind::Up(Left) {
            if drag.moved && drag.selectable {
                let text = selected_text(&drag.rows, drag.anchor, drag.end);
                if !text.is_empty() {
                    self.copied_until = None;
                    match self.clipboard.set_text(text) {
                        Ok(()) => self.copied_until = Some(now + COPY_TOAST_DURATION),
                        Err(error) => self.status = clipboard_unavailable(error),
                    }
                }
            } else if !drag.moved && self.transcript_visible(x, y) {
                // Defer a click until release: expanding on press would reflow a selection.
                self.transcript.view.click(drag.anchor.0);
            }
        } else {
            self.transcript_drag = Some(drag);
        }
        self.dirty = true;
        true
    }

    pub(super) fn drag_matches(&self, drag: &TranscriptDrag) -> bool {
        !self.hit_rects.transcript_hidden
            && drag.rect == self.hit_rects.transcript_inner
            && drag.scroll == self.transcript.view.scroll
            && drag.agent == self.selected
            && drag.rows
                == self
                    .transcript
                    .view
                    .visible_copy_rows(self.hit_rects.transcript_inner.height as usize)
    }

    fn transcript_visible(&self, x: u16, y: u16) -> bool {
        !self.hit_rects.transcript_hidden
            && self
                .hit_rects
                .transcript_inner
                .contains(Position::new(x, y))
    }

    /// Scrolling up past the top fetches the preceding page.
    pub(super) fn scroll_up(&mut self, rows: usize) {
        if self.transcript.view.scroll == 0 && self.transcript.older.is_some() {
            self.transcript.older_due = true;
            self.set_status("Loading older history…".into());
        }
        self.transcript.view.scroll = self.transcript.view.scroll.saturating_sub(rows);
    }
}
