use super::*;

impl App {
    pub(super) fn paste(&mut self, text: &str) {
        self.transcript_drag = None;
        if self.kill_armed() {
            self.cancel_kill();
            return;
        }
        self.sync_editor_agent();
        if self.popup.help {
            return;
        }
        if self.focus == Focus::Input {
            self.editor.paste(text);
            self.editor_revision += 1;
        } else if self.focus == Focus::Inbox
            && self.inbox_editor_active()
            && (!self.hit_rects.narrow || self.inbox.inbox_detail_open)
        {
            self.inbox.inbox_editor.paste(text);
            self.inbox.inbox_revision += 1;
        }
    }

    pub(super) fn mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) {
        if self.kill_armed() {
            self.transcript_drag = None;
            self.cancel_kill();
            return;
        }
        // Modal overlays own the screen; clicks never reach the panes behind.
        if self.popup.help || self.popup.picker.is_some() {
            self.transcript_drag = None;
            return;
        }
        if self.drag_mouse(kind, x, y, Instant::now()) {
            return;
        }
        if self.focus == Focus::Inbox
            && let MouseEventKind::Down(crossterm::event::MouseButton::Left) = kind
            && self.hit_rects.inbox_list_rect.contains(Position::new(x, y))
        {
            let index = self.inbox.inbox_scroll
                + y.saturating_sub(self.hit_rects.inbox_list_rect.y) as usize;
            if index < self.inbox.requests.len() {
                if index != self.inbox.inbox_index {
                    self.inbox.inbox_index = index;
                    self.reset_inbox_editor();
                } else {
                    self.inbox.inbox_free_scroll = false;
                }
                self.dirty = true;
            }
            return;
        }
        if self.focus == Focus::Inbox
            && kind == MouseEventKind::ScrollDown
            && self.hit_rects.inbox_list_rect.contains(Position::new(x, y))
        {
            self.inbox.inbox_scroll = self.inbox.inbox_scroll.saturating_add(WHEEL_ROWS);
            self.inbox.inbox_free_scroll = true;
            self.dirty = true;
            return;
        }
        if self.focus == Focus::Inbox
            && kind == MouseEventKind::ScrollUp
            && self.hit_rects.inbox_list_rect.contains(Position::new(x, y))
        {
            self.inbox.inbox_scroll = self.inbox.inbox_scroll.saturating_sub(WHEEL_ROWS);
            self.inbox.inbox_free_scroll = true;
            self.dirty = true;
            return;
        }
        if let MouseEventKind::Down(crossterm::event::MouseButton::Left) = kind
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
            MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                if self.hit_rects.tree_rect.contains(Position::new(x, y)) {
                    let row = self.tree_scroll
                        + y.saturating_sub(self.hit_rects.tree_rect.y + 1) as usize;
                    if let Some((agent, _, _)) = self.visible_agents().get(row) {
                        self.selected = Some(agent.id.clone());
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
                        .transcript_state
                        .transcript
                        .visible_copy_rows(self.hit_rects.transcript_inner.height as usize)
                        .to_vec();
                    let column = usize::from(x - self.hit_rects.transcript_inner.x);
                    let selectable = rows.get(row).is_some_and(|r| r.contains(column));
                    self.transcript_drag = Some(TranscriptDrag {
                        rows,
                        rect: self.hit_rects.transcript_inner,
                        scroll: self.transcript_state.transcript.scroll,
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
            MouseEventKind::ScrollDown
                if self.hit_rects.tree_rect.contains(Position::new(x, y)) =>
            {
                self.tree_scroll = self.tree_scroll.saturating_add(WHEEL_ROWS);
                self.tree_free_scroll = true;
            }
            MouseEventKind::ScrollUp if self.hit_rects.tree_rect.contains(Position::new(x, y)) => {
                self.tree_scroll = self.tree_scroll.saturating_sub(WHEEL_ROWS);
                self.tree_free_scroll = true;
            }
            MouseEventKind::ScrollDown if self.transcript_visible(x, y) => {
                self.transcript_state.transcript.scroll += WHEEL_ROWS;
            }
            MouseEventKind::ScrollUp if self.transcript_visible(x, y) => {
                self.scroll_up(WHEEL_ROWS);
            }
            _ => {}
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
        use crossterm::event::MouseButton::Left;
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
                        Err(error) => self.status = format!("Clipboard unavailable: {error}"),
                    }
                }
            } else if !drag.moved && self.transcript_visible(x, y) {
                // Defer a click until release: expanding on press would reflow a selection.
                self.transcript_state.transcript.click(drag.anchor.0);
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
            && drag.scroll == self.transcript_state.transcript.scroll
            && drag.agent == self.selected
            && drag.rows
                == self
                    .transcript_state
                    .transcript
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
        if self.transcript_state.transcript.scroll == 0 && self.transcript_state.older.is_some() {
            self.transcript_state.older_due = true;
            self.set_status("Loading older history…".into());
        }
        self.transcript_state.transcript.scroll =
            self.transcript_state.transcript.scroll.saturating_sub(rows);
    }
}
