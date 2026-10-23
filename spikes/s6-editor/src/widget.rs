//! ratatui rendering: bordered input box, mode label in the bottom border,
//! selection highlight, `gw` labels, mini-prompt. Returns the cursor cell.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Widget};
use unicode_width::UnicodeWidthChar;

use crate::layout::rows;
use crate::{Editor, Mode};

pub struct EditorView<'a> {
    pub editor: &'a Editor,
    /// Border colour for the current send mode (host-chosen).
    pub border: Color,
}

impl EditorView<'_> {
    /// Height the box wants for `width` (content rows + 2 borders), capped.
    pub fn desired_height(&self, width: u16, max_rows: u16) -> u16 {
        let n = rows(self.editor, width.saturating_sub(3) as usize).len() as u16;
        n.clamp(1, max_rows) + 2
    }

    /// Render and return the terminal cursor position (for `Frame::set_cursor_position`).
    pub fn render_with_cursor(self, area: Rect, buf: &mut Buffer) -> Option<Position> {
        let ed = self.editor;
        let (label, label_style) = match ed.mode() {
            Mode::Insert => (ed.mode_label(), Style::new().fg(Color::DarkGray)),
            Mode::Normal => (ed.mode_label(), Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Mode::Select => (ed.mode_label(), Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)),
        };
        let bottom = match ed.prompt() {
            Some((_, buf)) => Line::from(format!(" s/ {buf}█ ")).left_aligned(),
            None => Line::styled(format!(" {label} "), label_style).right_aligned(),
        };
        let block = Block::new().borders(Borders::ALL).border_style(Style::new().fg(self.border)).title_bottom(bottom);
        let inner = block.inner(area);
        block.render(area, buf);
        let width = inner.width.saturating_sub(1) as usize;
        let all = rows(ed, width);
        let cur = ed.cursor_offset();
        let cur_row = all
            .iter()
            .rposition(|r| r.doc_start <= cur)
            .unwrap_or(0);
        let scroll = cur_row.saturating_sub(inner.height.saturating_sub(1) as usize);
        let selected = |o: usize| ed.mode() == Mode::Select && ed.selection().iter().any(|r| r.from() <= o && o < r.to());
        let labels = ed.labels();
        let mut cursor_pos = None;
        for (y, row) in all.iter().skip(scroll).take(inner.height as usize).enumerate() {
            let y = inner.y + y as u16;
            let mut x = inner.x;
            for (i, ch) in row.text.chars().enumerate() {
                let off = row.doc_start + i;
                let mut style = Style::new();
                if selected(off) {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                let mut sym = ch.to_string();
                if let Some((ls, prefix)) = labels {
                    for (l, o) in ls {
                        let k = off.wrapping_sub(*o);
                        if k < 2 && prefix.is_none_or(|p| l.starts_with(p)) {
                            sym = l.chars().nth(k).unwrap().to_string();
                            style = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
                        }
                    }
                }
                if off == cur {
                    cursor_pos = Some(Position::new(x, y));
                }
                if x < inner.right() {
                    buf[(x, y)].set_symbol(&sym).set_style(style);
                }
                x += ch.width().unwrap_or(0) as u16;
            }
            let end = row.doc_start + row.text.chars().count();
            let next_row_starts_here = all.iter().any(|r| r.doc_start == end && r.line == row.line);
            if cursor_pos.is_none() && cur == end && !next_row_starts_here {
                cursor_pos = Some(Position::new(x.min(inner.right().saturating_sub(1)), y));
            }
        }
        cursor_pos
    }
}

impl Widget for EditorView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let _ = self.render_with_cursor(area, buf);
    }
}
