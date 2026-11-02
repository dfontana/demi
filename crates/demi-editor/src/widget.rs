//! ratatui rendering: bordered input box, mode label in the bottom border,
//! selection and secondary block-cursor highlights, `gw` labels, mini-prompt.
//! Returns the primary terminal cursor cell.

use helix_core::graphemes::next_grapheme_boundary;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Widget};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::layout::{cursor_location, grapheme_width, label_overlays, rows};
use crate::{Editor, Mode};

pub struct EditorView<'a> {
    pub editor: &'a Editor,
    /// Border colour for the current send mode (host-chosen).
    pub border: Color,
}

impl EditorView<'_> {
    /// Height the box wants for `width` (content rows + 2 borders), capped.
    pub fn desired_height(&self, width: u16, max_rows: u16) -> u16 {
        let content_width = width.saturating_sub(3) as usize;
        let row_count = rows(self.editor, content_width)
            .len()
            .min(u16::MAX as usize) as u16;
        row_count.min(max_rows.max(1)).max(1).saturating_add(2)
    }

    /// Render and return the terminal cursor position (for `Frame::set_cursor_position`).
    pub fn render_with_cursor(self, area: Rect, buf: &mut Buffer) -> Option<Position> {
        let ed = self.editor;
        let (label, label_style) = match ed.mode() {
            Mode::Insert => (ed.mode_label(), Style::new().add_modifier(Modifier::DIM)),
            Mode::Normal => (
                ed.mode_label(),
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ),
            Mode::Select => (
                ed.mode_label(),
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ),
        };
        let bottom = match ed.prompt() {
            Some((_, prompt)) => Line::from(format!(" s/ {prompt}█ ")).left_aligned(),
            None => Line::styled(format!(" {label} "), label_style).right_aligned(),
        };
        let block = Block::new()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(self.border))
            .title_bottom(bottom);
        let inner = block.inner(area);
        block.render(area, buf);

        // A cursor needs an actual content cell. This also avoids constructing
        // coordinates for empty or border-only rectangles.
        if inner.width == 0 || inner.height == 0 {
            return None;
        }

        // Keep the final inner column for the terminal cursor. In particular,
        // do not let a wide grapheme consume it when only one content cell fits.
        let content_width = inner.width.saturating_sub(1) as usize;
        let visual_rows = rows(ed, content_width);
        let primary_cursor = cursor_location(ed, &visual_rows, ed.cursor_offset());
        let overlays = label_overlays(ed, &visual_rows);
        let scroll = primary_cursor.map_or(0, |(row, _)| {
            row.saturating_add(1).saturating_sub(inner.height as usize)
        });
        let mut cursor_position = None;
        let visible = visual_rows
            .iter()
            .enumerate()
            .skip(scroll)
            .take(inner.height as usize);

        for (visible_row, (row_index, row)) in visible.enumerate() {
            let y = inner.y.saturating_add(visible_row as u16);
            let mut char_offset = 0usize;
            let mut logical_col = row.visual_start;
            let mut local_x = 0usize;

            for grapheme in row.text.graphemes(true) {
                let offset = row.doc_start + char_offset;
                let width = grapheme_width(grapheme, logical_col);
                let label_char = overlays.get(&offset);
                let symbol = if let Some(label_char) = label_char {
                    let mut symbol = label_char.to_string();
                    symbol.extend(std::iter::repeat_n(' ', width.saturating_sub(1)));
                    symbol
                } else if grapheme == "\t" {
                    " ".repeat(width)
                } else if grapheme.width() == 0 {
                    format!("◌{grapheme}")
                } else {
                    grapheme.to_owned()
                };

                let mut style = if ed.is_selected(offset) {
                    Style::new().add_modifier(Modifier::REVERSED)
                } else {
                    Style::new()
                };
                if label_char.is_some() {
                    style = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
                }

                let available = content_width.saturating_sub(local_x);
                if width <= available {
                    let x = inner.x.saturating_add(local_x as u16);
                    buf.set_stringn(x, y, symbol, available, style);
                }

                local_x = local_x.saturating_add(width);
                logical_col = logical_col.saturating_add(width);
                char_offset += grapheme.chars().count();
            }

            // The cursor belongs to the selected visual row. It is clamped to
            // the reserved cursor column even when the row contains an
            // unrenderable wide grapheme in a one-column viewport.
            if let Some((cursor_row, cursor_col)) = primary_cursor
                && row_index == cursor_row
            {
                let cursor_x = inner
                    .x
                    .saturating_add(cursor_col.min(inner.width.saturating_sub(1) as usize) as u16);
                cursor_position = Some(Position::new(cursor_x, y));
            }
        }

        // The terminal draws only the primary cursor. Paint the others in
        // every mode, after text/selection/labels, including virtual cells on
        // line endings and EOF which have no grapheme in Row::text.
        let cursor_style = Style::new()
            .fg(Color::Black)
            .bg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
            .remove_modifier(Modifier::REVERSED);
        for (index, range) in ed.selection().iter().enumerate() {
            if index == ed.primary_selection_index() {
                continue;
            }
            let Some((row_index, column)) = cursor_location(ed, &visual_rows, range.cursor) else {
                continue;
            };
            if row_index < scroll || row_index - scroll >= inner.height as usize {
                continue;
            }
            let grapheme_end = next_grapheme_boundary(ed.rope().slice(..), range.cursor);
            let grapheme = ed.rope().slice(range.cursor..grapheme_end).to_string();
            let width = grapheme_width(&grapheme, visual_rows[row_index].visual_start + column);
            let column = column.min(inner.width.saturating_sub(1) as usize);
            let width = width.min(content_width.saturating_sub(column).max(1));
            let y = inner.y.saturating_add((row_index - scroll) as u16);
            for dx in 0..width {
                let x = inner.x.saturating_add((column + dx) as u16);
                buf[(x, y)].set_style(cursor_style);
            }
        }

        cursor_position
    }
}

impl Widget for EditorView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let _ = self.render_with_cursor(area, buf);
    }
}
