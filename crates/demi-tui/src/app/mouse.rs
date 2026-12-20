use super::message::Severity;
use super::{
    App, AtState, COPY_TOAST_DURATION, Focus, InputOwner, TranscriptDrag, WHEEL_ROWS,
    clipboard_unavailable,
};
use crossterm::event::{MouseButton::Left, MouseEventKind};
use demi_render::selection::selected_text;
use ratatui::layout::Position;
use std::time::Instant;

/// Wheel reports (including terminal-converted touch) pan text by this row
/// delta; lists use its sign to step the highlight. Left drag is not a wheel.
pub(super) fn wheel_delta(kind: MouseEventKind) -> Option<isize> {
    match kind {
        MouseEventKind::ScrollUp => Some(-(WHEEL_ROWS as isize)),
        MouseEventKind::ScrollDown => Some(WHEEL_ROWS as isize),
        _ => None,
    }
}

impl App {
    pub(super) fn paste(&mut self, text: &str) {
        self.cancel_older_step();
        let owner = self.input_owner();
        if owner != InputOwner::Panel {
            self.transcript_drag = None;
        }
        match owner {
            InputOwner::Confirmation => {
                if self.artifact_review_open()
                    && let Some(confirm) = &mut self.quit_confirmation
                {
                    confirm.disarmed.get_or_insert(super::ReviewDisarmed::Input);
                    confirm.clear_hits();
                    self.dirty = true;
                } else if let Some(confirm) = &mut self.quit_confirmation {
                    confirm.pressed_accept = false;
                }
            }
            InputOwner::DirectorCreate => {
                if let Some(dialog) = &mut self.director_create
                    && !dialog.repo_focused
                {
                    let before = dialog.name.len();
                    dialog
                        .name
                        .extend(text.chars().filter(|ch| !ch.is_control()));
                    if dialog.name.len() != before {
                        dialog.issue = None;
                        self.dirty = true;
                    }
                }
            }
            InputOwner::Direct => {}
            InputOwner::Picker => {
                self.sync_editor_agent();
                self.paste_model_picker_query(text);
            }
            InputOwner::Panel => {
                self.panel_paste(text);
            }
            InputOwner::Desk => {
                if !self.project_prompt_paste(text) {
                    self.desk_subject_paste(text);
                }
            }
            InputOwner::Pane => {
                self.sync_editor_agent();
                match self.focus {
                    Focus::Input if !self.topic_read_only() => {
                        self.editor.paste(text);
                        self.editor_revision += 1;
                    }
                    Focus::Inbox if self.inbox_editor_active() => {
                        self.inbox.editor.paste(text);
                        self.inbox.revision += 1;
                    }
                    _ => {}
                }
            }
            InputOwner::Message
            | InputOwner::Remove
            | InputOwner::ChatPicker
            | InputOwner::Help
            | InputOwner::Leader => {}
        }
    }

    pub(super) fn mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) {
        self.mouse_at(kind, x, y, Instant::now());
    }

    pub(super) fn mouse_at(&mut self, kind: MouseEventKind, x: u16, y: u16, now: Instant) {
        if matches!(
            kind,
            MouseEventKind::Down(_) | MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            self.cancel_older_step();
            self.cancel_chat_block_intent();
        }
        let at = Position::new(x, y);
        let wheel = wheel_delta(kind);
        if !self.chat_controls_visible() {
            self.discard_indicator_drag();
        }
        // A modal also consumes gestures outside its painted hit areas.
        match self.input_owner() {
            InputOwner::Confirmation => self.confirmation_mouse(kind, at),
            InputOwner::Message => {
                self.message_mouse(kind, at, now);
            }
            InputOwner::Direct => self.direct_mouse(kind, at),
            InputOwner::DirectorCreate => {
                self.transcript_drag = None;
                if let Some(delta) = wheel.filter(|_| self.hit_rects.director_repos.contains(at))
                    && let Some(dialog) = &mut self.director_create
                    && dialog.repo_focused
                    && let Some(Ok(repos)) = &dialog.repos
                {
                    dialog.repo_cursor = dialog
                        .repo_cursor
                        .saturating_add_signed(delta.signum())
                        .min(repos.len().saturating_sub(1));
                    self.dirty = true;
                }
            }
            InputOwner::Remove => {
                self.transcript_drag = None;
                if let Some(delta) = wheel.filter(|_| self.hit_rects.remove_result.contains(at)) {
                    self.scroll_remove_result(delta as i16);
                }
                self.remove_dialog_swallows_pointer(matches!(kind, MouseEventKind::Down(Left)));
            }
            InputOwner::ChatPicker => {
                self.chat_header_mouse(kind, at);
            }
            InputOwner::Picker => self.model_picker_mouse(kind, at, wheel),
            InputOwner::Help => {
                self.transcript_drag = None;
                if let Some(delta) = wheel.filter(|_| self.hit_rects.help.contains(at)) {
                    // A wheel step must not skip shortcuts in a short popup.
                    let rows = self.hit_rects.help_rows as i16;
                    self.help_scroll = self
                        .help_scroll
                        .saturating_add_signed((delta as i16).clamp(-rows, rows));
                    self.dirty = true;
                }
            }
            InputOwner::Leader => {
                if let Some(delta) = wheel.filter(|_| self.hit_rects.leader.contains(at))
                    && let Some(leader) = &mut self.leader
                {
                    leader.scroll = leader.scroll.saturating_add_signed(delta as i16);
                    leader.quiet_painted = false;
                    self.dirty = true;
                }
            }
            InputOwner::Panel => {
                self.panel_mouse(wheel, at);
            }
            InputOwner::Desk => self.desk_mouse(kind, at),
            InputOwner::Pane => self.pane_mouse(kind, at, wheel, now),
        }
    }

    fn model_picker_mouse(&mut self, kind: MouseEventKind, at: Position, wheel: Option<isize>) {
        let Some(picker) = &mut self.popup.picker else {
            return;
        };
        let row = self
            .hit_rects
            .picker_rows
            .filter(|(rows, _)| rows.contains(at))
            .map(|(rows, start)| {
                (
                    ratatui::layout::Rect::new(rows.x, at.y, rows.width, 1),
                    start + usize::from(at.y - rows.y),
                )
            });
        let reviewed = row.filter(|&(_, index)| {
            self.hit_rects.project_picker_choice == Some(index) && picker.index == index
        });
        let old_press = picker.project_press.take();
        if let Some(delta) = wheel.filter(|_| self.hit_rects.picker.contains(at)) {
            picker.index = picker
                .index
                .saturating_add_signed(delta.signum())
                .min(picker.options.len().saturating_sub(1));
            self.dirty = true;
        } else {
            match kind {
                MouseEventKind::Down(Left) => {
                    if let Some((_, index)) = row.filter(|(_, index)| *index < picker.options.len())
                    {
                        // A new highlight shows its exact identity first. A
                        // fresh press/release on that painted row can choose.
                        picker.project_press = reviewed;
                        picker.index = index;
                        self.dirty = true;
                    }
                }
                MouseEventKind::Up(Left) if old_press.is_some() && reviewed == old_press => {
                    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
                    self.picker_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
                MouseEventKind::Moved => picker.project_press = old_press,
                _ => {}
            }
        }
    }

    fn confirmation_mouse(&mut self, kind: MouseEventKind, at: Position) {
        self.refresh_confirmation();
        if let Some(confirm) = &mut self.quit_confirmation {
            match kind {
                MouseEventKind::Down(Left) => {
                    confirm.pressed_accept =
                        confirm.kind.can_accept_with_pointer() && confirm.accept.contains(at);
                    if confirm.cancel.contains(at)
                        || (!confirm.area.is_empty() && !confirm.area.contains(at))
                    {
                        self.cancel_confirmation();
                    }
                }
                MouseEventKind::Up(Left) => {
                    if std::mem::take(&mut confirm.pressed_accept) && confirm.accept.contains(at) {
                        self.accept_confirmation();
                    }
                }
                MouseEventKind::Drag(Left)
                    if !matches!(confirm.kind, super::ConfirmationKind::Artifact(_))
                        && confirm.accept.contains(at) => {}
                _ => confirm.pressed_accept = false,
            }
        }
        self.dirty = true;
    }

    fn pane_mouse(
        &mut self,
        kind: MouseEventKind,
        at: Position,
        wheel: Option<isize>,
        now: Instant,
    ) {
        let Position { x, y } = at;
        if self.focus == Focus::Artifacts {
            if let Some(delta) = wheel.filter(|_| self.hit_rects.artifact_rows.contains(at)) {
                self.artifacts.wheel(delta);
                self.dirty = true;
            }
            return;
        }
        if self.drag_mouse(kind, x, y, now) {
            return;
        }
        if self.message_mouse(kind, at, now)
            || self.chat_header_mouse(kind, at)
            || self.composer_chrome_mouse(kind, at)
        {
            return;
        }
        if matches!(self.focus, Focus::Input | Focus::Transcript)
            && self.active_topic_mouse(kind, at)
        {
            return;
        }
        if self.focus == Focus::Board {
            if let Some(delta) = wheel.filter(|_| self.hit_rects.board_content.contains(at)) {
                let height = self.hit_rects.board_content.height as isize;
                let delta = delta.clamp(-height, height);
                self.board.wheel(delta);
                self.dirty = true;
            }
            return;
        }
        if self.focus == Focus::Inbox
            && let Some(delta) = wheel
        {
            self.inbox_wheel(at, delta);
            return;
        }
        if self.completion_popup_mouse(kind, at) {
            return;
        }
        match kind {
            MouseEventKind::Down(Left) => {
                if self.transcript_visible(x, y) {
                    // The toast is chrome, not transcript text. A new drag dismisses it.
                    if self.copied_until.take().is_some()
                        && y == self.hit_rects.transcript_inner.y
                        && self.hit_rects.transcript_inner.width >= 7
                        && x >= self.hit_rects.transcript_inner.right() - 7
                    {
                        return;
                    }
                    let row = y.saturating_sub(self.hit_rects.transcript_inner.y) as usize;
                    let rows: Vec<_> = self
                        .transcript
                        .view
                        .visible_copy_rows(self.hit_rects.transcript_inner.height as usize)
                        .cloned()
                        .collect();
                    let column = usize::from(x - self.hit_rects.transcript_inner.x);
                    let selectable = rows.get(row).is_some_and(|r| r.contains(column));
                    let indicator = self.press_chat_indicator(at);
                    // A text press while typing might become a selection. Only
                    // a confirmed click should take focus from that composer.
                    let focus_on_click = (indicator.is_none()
                        && selectable
                        && self.composer_owns_input()
                        && self.editor.is_inserting())
                    .then_some(at);
                    // A fold marker keeps focus and layout until a matching release.
                    if indicator.is_none() && focus_on_click.is_none() {
                        self.project_layout_only();
                        self.focus = Focus::Transcript;
                    }
                    self.transcript_drag = Some(TranscriptDrag {
                        rows,
                        rect: self.hit_rects.transcript_inner,
                        scroll: self.transcript.view.scroll,
                        agent: self.selected.clone(),
                        anchor: (row, column),
                        end: (row, column),
                        selectable,
                        moved: false,
                        focus_on_click,
                        indicator,
                    });
                } else if self.hit_rects.input_rect.contains(at) && !self.topic_read_only() {
                    self.cancel_chat_intent();
                    self.focus = Focus::Input;
                }
            }
            _ if self.transcript_visible(x, y) => {
                if let Some(delta) = wheel {
                    if delta < 0 {
                        self.scroll_up(delta.unsigned_abs());
                    } else {
                        self.scroll_down(delta as usize);
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn completion_popup_mouse(&mut self, kind: MouseEventKind, at: Position) -> bool {
        let Some((popup, start)) = self
            .hit_rects
            .slash_popup
            .filter(|(area, _)| area.contains(at))
        else {
            return false;
        };
        let wheel = wheel_delta(kind);
        if matches!(kind, MouseEventKind::Down(Left)) || wheel.is_some() {
            let count = match self.at_matches() {
                Some((_, _, AtState::Ready(matches))) => matches.len(),
                Some(_) => 0,
                None => self.slash_matches().map_or(0, |m| m.len()),
            };
            if let Some(delta) = wheel.map(isize::signum) {
                let last = count.saturating_sub(1);
                let index = self.popup.slash_index.min(last);
                if index.saturating_add_signed(delta).min(last) != index {
                    self.step_popup(delta, count);
                }
            } else if at.y > popup.y || self.project_prompt_root().is_none() {
                let row = usize::from(at.y.saturating_sub(popup.y + 1));
                if row < usize::from(popup.height.saturating_sub(2)) && start + row < count {
                    self.popup.slash_index = start + row;
                    self.popup.slash_chosen = true;
                }
            }
            self.dirty = true;
        }
        true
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
        let at = Position::new(x, y);
        drag.end = drag.endpoint(x, y);
        // Moving into a clamped gutter and back is still a drag, not a click.
        drag.moved |= drag.end != drag.anchor || drag.focus_on_click.is_some_and(|from| from != at);
        if (drag.moved || kind == MouseEventKind::Drag(Left)) && drag.indicator.take().is_some() {
            // Once this is a drag, never promote it back into a marker click.
            drag.moved = true;
            self.focus = Focus::Transcript;
            self.project_layout_only();
        }
        if kind == MouseEventKind::Up(Left) {
            if drag.moved && drag.selectable {
                let text = selected_text(&drag.rows, drag.anchor, drag.end);
                self.copy_selection(text, now);
            } else if !drag.moved && self.transcript_visible(x, y) {
                if let Some(press) = drag.indicator {
                    self.release_chat_indicator(press, at);
                } else {
                    if drag.focus_on_click.is_some() {
                        self.focus = Focus::Transcript;
                    }
                    // Defer a click until release: expanding on press would reflow a selection.
                    self.transcript.view.click(drag.anchor.0);
                    self.cancel_chat_intent();
                    self.project_layout_only();
                }
            }
        } else {
            self.transcript_drag = Some(drag);
        }
        self.dirty = true;
        true
    }

    pub(super) fn discard_indicator_drag(&mut self) {
        if self
            .transcript_drag
            .as_ref()
            .is_some_and(|drag| drag.indicator.is_some())
        {
            self.transcript_drag = None;
        }
    }

    pub(super) fn copy_selection(&mut self, text: String, now: Instant) {
        if !text.is_empty() {
            self.copied_until = None;
            match self.clipboard.set_text(text) {
                Ok(()) => self.copied_until = Some(now + COPY_TOAST_DURATION),
                Err(error) => self.notice(Severity::Error, clipboard_unavailable(error)),
            }
            self.dirty = true;
        }
    }

    pub(super) fn drag_matches(&self, drag: &TranscriptDrag) -> bool {
        !self.hit_rects.transcript_hidden
            && drag.rect == self.hit_rects.transcript_inner
            && drag.scroll == self.transcript.view.scroll
            && drag.agent == self.selected
            && drag.rows.iter().eq(self
                .transcript
                .view
                .visible_copy_rows(self.hit_rects.transcript_inner.height as usize))
    }

    fn transcript_visible(&self, x: u16, y: u16) -> bool {
        !self.hit_rects.transcript_hidden
            && self
                .hit_rects
                .transcript_inner
                .contains(Position::new(x, y))
    }

    pub(super) fn scroll_down(&mut self, rows: usize) {
        self.project_layout_only();
        let view = &mut self.transcript.view;
        // While backing out of a short tail, allow a return to the heading,
        // but never scroll farther into blank space.
        let bottom = self.transcript.previous_max;
        let limit = if view.scroll > bottom {
            view.focused_row().unwrap_or(view.scroll).max(view.scroll)
        } else {
            bottom
        };
        if view.scroll < limit || view.scroll == bottom {
            view.align_heading = false;
            view.scroll = view.scroll.saturating_add(rows).min(limit);
        }
        self.dirty = true;
    }

    /// Scrolling up past the top fetches the preceding page.
    pub(super) fn scroll_up(&mut self, rows: usize) {
        self.project_layout_only();
        if self.command_worker_open()
            && self.transcript.view.scroll == 0
            && self.transcript.older.is_some()
            && self.transcript.older_fetch.is_none()
        {
            self.transcript.older_due = true;
            self.dirty = true;
        }
        self.transcript.view.align_heading = false;
        self.transcript.view.scroll = self.transcript.view.scroll.saturating_sub(rows);
    }
}
