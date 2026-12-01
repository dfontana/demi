//! One in-memory notification, with a selectable view of that same message.

use super::{
    App, Focus, PAGE_ROWS, board::safe_inline, centered_rect, mouse::wheel_delta, plain_text,
};
use crossterm::event::{KeyCode, KeyEvent, MouseButton::Left, MouseEventKind};
use demi_render::{
    selection::{CopyRow, selected_cells, selected_text},
    theme, wrap,
};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Stylize,
    text::Line,
    widgets::{Block, Clear, Paragraph},
};
use std::time::{Duration, Instant};

const LIFETIME: Duration = Duration::from_secs(10);

type Cell = (usize, usize);

#[derive(Default)]
pub(super) struct MessageToast {
    until: Option<Instant>,
    preview: Rect,
    overlay: Option<MessageOverlay>,
}

#[derive(Default)]
struct MessageOverlay {
    area: Rect,
    inner: Rect,
    scroll: usize,
    max_scroll: usize,
    rows: Vec<CopyRow>,
    drag: Option<(Cell, Cell)>,
}

impl MessageToast {
    pub(super) fn replace(&mut self, transient: bool, now: Instant) {
        *self = Self {
            until: transient.then(|| now + LIFETIME),
            ..Self::default()
        };
    }

    pub(super) fn available(&self) -> bool {
        self.until.is_some()
    }

    pub(super) fn open(&mut self) -> bool {
        if !self.available() {
            return false;
        }
        self.preview = Rect::default();
        self.overlay = Some(MessageOverlay::default());
        true
    }

    pub(super) fn is_open(&self) -> bool {
        self.overlay.is_some()
    }

    pub(super) fn preview(&self) -> Rect {
        self.preview
    }

    pub(super) fn close(&mut self) {
        self.overlay = None;
    }

    pub(super) fn invalidate_hits(&mut self) {
        self.preview = Rect::default();
        if let Some(overlay) = &mut self.overlay {
            *overlay = MessageOverlay {
                scroll: overlay.scroll,
                ..MessageOverlay::default()
            };
        }
    }
}

impl App {
    pub(super) fn expire_message(&mut self, now: Instant) -> bool {
        if self.message.until.is_some_and(|until| now >= until) {
            self.set_status(String::new());
            true
        } else {
            false
        }
    }

    pub(super) fn message_key(&mut self, key: KeyEvent) -> bool {
        if !self.message.is_open() {
            return false;
        }
        if self.expire_message(Instant::now()) {
            return true;
        }
        let mut overlay = self.message.overlay.take().expect("message open");
        overlay.drag = None;
        if key.code != KeyCode::Esc {
            match key.code {
                KeyCode::Down | KeyCode::Char('j') => overlay.scroll_by(1),
                KeyCode::Up | KeyCode::Char('k') => overlay.scroll_by(-1),
                KeyCode::PageDown => overlay.scroll_by(PAGE_ROWS as isize),
                KeyCode::PageUp => overlay.scroll_by(-(PAGE_ROWS as isize)),
                _ => {}
            }
            self.message.overlay = Some(overlay);
        }
        self.dirty = true;
        true
    }

    pub(super) fn message_mouse(
        &mut self,
        kind: MouseEventKind,
        at: Position,
        now: Instant,
    ) -> bool {
        let owned = self.message.is_open() || self.message.preview.contains(at);
        if self.expire_message(now) {
            return owned;
        }
        let Some(mut overlay) = self.message.overlay.take() else {
            // The passive preview is chrome, not part of a selectable transcript.
            return self.message.preview.contains(at);
        };
        let mut copy = None;
        match kind {
            MouseEventKind::Down(Left) => {
                if !overlay.area.is_empty() && !overlay.area.contains(at) {
                    self.dirty = true;
                    return true;
                }
                overlay.drag = None;
                if overlay.inner.contains(at) {
                    let cell = overlay.endpoint(at);
                    if overlay
                        .rows
                        .get(cell.0)
                        .is_some_and(|row| row.contains(cell.1))
                    {
                        overlay.drag = Some((cell, cell));
                    }
                }
            }
            MouseEventKind::Drag(Left) | MouseEventKind::Up(Left) => {
                if let Some((anchor, previous)) = overlay.drag.take() {
                    let end = overlay.endpoint(at);
                    if kind == MouseEventKind::Drag(Left) {
                        overlay.drag = Some((anchor, end));
                    } else if end != anchor || previous != anchor {
                        copy = Some(selected_text(&overlay.rows, anchor, end));
                    }
                }
            }
            _ => {
                if let Some(delta) = wheel_delta(kind).filter(|_| overlay.area.contains(at)) {
                    overlay.scroll_by(delta);
                }
            }
        }
        self.message.overlay = Some(overlay);
        if let Some(text) = copy {
            self.copy_selection(text, now);
        }
        self.dirty = true;
        true
    }

    pub(super) fn draw_message(&mut self, frame: &mut Frame<'_>, body: Rect) {
        self.message.preview = Rect::default();
        if !self.message.available() || self.panels.active() {
            return;
        }
        if let Some(overlay) = &mut self.message.overlay {
            let area = if body.width < 92 || body.height < 6 {
                body
            } else {
                centered_rect(88, 80, body)
            };
            overlay.draw(frame, area, &self.status, self.copied_until.is_some());
        } else {
            // Leave the chat address and workspace visible. Stay one row high.
            let y = if matches!(self.focus, Focus::Board | Focus::Inbox) {
                body.y.saturating_add(1)
            } else {
                body.y + self.chat_header.height().unwrap_or(0).min(body.height)
            };
            if y >= body.bottom() {
                return;
            }
            let width = usize::from(body.width).saturating_sub(1).min(80);
            let first = self.status.lines().next().unwrap_or_default();
            let extra = if self.status.lines().nth(1).is_some() {
                " …"
            } else {
                ""
            };
            let preview = wrap::truncate(
                Line::styled(
                    format!(" {}{extra} ", safe_inline(&plain_text(first))),
                    theme::FOOTER_BADGE,
                ),
                width,
            );
            let width = preview.width() as u16;
            let area = Rect::new(body.right() - width, y, width, 1);
            self.message.preview = area;
            frame.render_widget(Clear, area);
            frame.render_widget(Paragraph::new(preview), area);
        }
    }
}

fn message_text(text: &str) -> String {
    // Render literal text, preserving newlines without passing control sequences to the terminal.
    text.split('\n')
        .map(|line| safe_inline(&plain_text(line.strip_suffix('\r').unwrap_or(line))))
        .collect::<Vec<_>>()
        .join("\n")
}

impl MessageOverlay {
    fn endpoint(&self, at: Position) -> Cell {
        super::selection_endpoint(self.inner, self.rows.len(), at.x, at.y)
    }

    fn scroll_by(&mut self, step: isize) {
        self.scroll = self.scroll.saturating_add_signed(step).min(self.max_scroll);
        self.inner = Rect::default();
        self.drag = None;
    }

    fn draw(&mut self, frame: &mut Frame<'_>, area: Rect, text: &str, copied: bool) {
        let block = Block::bordered()
            .border_style(theme::ACCENT)
            .title(" Message · drag to copy · esc close ");
        let block = if copied {
            block.title_bottom(" Copied ".green().bold())
        } else {
            block
        };
        let inner = block.inner(area);
        let clean = message_text(text);
        let rows: Vec<_> = clean
            .split('\n')
            .flat_map(|line| {
                wrap::wrap_selectable(Line::raw(line.to_owned()), inner.width as usize)
            })
            .collect();
        self.max_scroll = rows.len().saturating_sub(inner.height as usize);
        self.scroll = self.scroll.min(self.max_scroll);
        let (lines, rows): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .skip(self.scroll)
            .take(inner.height as usize)
            .unzip();
        if self.inner != inner || self.rows != rows {
            self.drag = None;
        }
        self.area = area;
        self.inner = inner;
        self.rows = rows;
        frame.render_widget(Clear, area);
        frame.render_widget(block, area);
        frame.render_widget(Paragraph::new(lines), inner);
        if let Some((a, b)) = self.drag.filter(|(a, b)| a != b) {
            for (y, columns) in selected_cells(&self.rows, a, b) {
                for x in columns.filter(|x| *x < inner.width as usize) {
                    frame.buffer_mut()[(inner.x + x as u16, inner.y + y as u16)]
                        .set_style(theme::HIGHLIGHT);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::TextClipboard;
    use crossterm::event::{KeyEventKind, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default, Clone)]
    struct Clipboard(Rc<RefCell<Vec<String>>>);

    impl TextClipboard for Clipboard {
        fn set_text(&mut self, text: String) -> Result<(), String> {
            self.0.borrow_mut().push(text);
            Ok(())
        }
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn latest_message_expires_monotonically_and_keeps_disconnect_visible() {
        let mut app = App::default();
        app.lost("Disconnected; reconnecting…".into());
        app.set_status("Old message".into());
        app.key(press(KeyCode::Char('m')));
        assert!(app.message.is_open());
        app.set_status("New message".into());
        assert!(!app.message.is_open());
        assert_eq!(app.footer_status(), "Disconnected; reconnecting…");
        let now = Instant::now();
        app.message.replace(true, now);
        app.key(press(KeyCode::Char('m')));
        assert!(!app.expire_message(now + Duration::from_millis(9_999)));
        assert!(app.expire_message(now + LIFETIME));
        assert!(!app.message.is_open() && !app.message.available() && app.status.is_empty());
        assert_eq!(app.footer_status(), "Disconnected; reconnecting…");
        app.key(press(KeyCode::Char('m')));
        assert!(!app.message.is_open());
    }

    #[test]
    fn overlay_copies_graphemes_and_resize_cancels_the_drag() {
        let mut app = App::default();
        let clipboard = Clipboard::default();
        app.clipboard = Box::new(clipboard.clone());
        app.set_status("one 界\nline two".into());
        app.key(press(KeyCode::Char('m')));
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let inner = app.message.overlay.as_ref().unwrap().inner;
        app.mouse(MouseEventKind::Down(Left), inner.x, inner.y);
        app.mouse(MouseEventKind::Drag(Left), inner.x + 4, inner.y + 1);
        app.mouse(MouseEventKind::Up(Left), inner.x + 4, inner.y + 1);
        assert_eq!(&*clipboard.0.borrow(), &["one 界\nline "]);
        app.mouse(MouseEventKind::Down(Left), inner.x, inner.y);
        app.terminal_resized();
        app.mouse(MouseEventKind::Up(Left), inner.x + 4, inner.y + 1);
        assert_eq!(clipboard.0.borrow().len(), 1);
        app.key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..press(KeyCode::Char('q'))
        });
        app.paste("never hits the composer");
        assert!(!app.quit && app.editor.text().is_empty());
        app.key(press(KeyCode::Esc));
        assert!(!app.message.is_open() && app.message.available());

        app.key(press(KeyCode::Char('m')));
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let inner = app.message.overlay.as_ref().unwrap().inner;
        app.mouse(MouseEventKind::Down(Left), inner.x, inner.y);
        app.mouse_at(
            MouseEventKind::Up(Left),
            inner.x + 4,
            inner.y + 1,
            Instant::now() + LIFETIME,
        );
        assert_eq!(clipboard.0.borrow().len(), 1, "expired drag cannot copy");
        assert!(!app.message.is_open() && !app.message.available());
    }
}
