//! Shared editor sizing and ratatui drawing.
//!
//! The TUI supplies only the caller-specific border. Mode, selection, jump
//! label and secondary-cursor roles come directly from `demi-render::theme`.

use helix_core::graphemes::next_grapheme_boundary;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
#[cfg(test)]
use ratatui::widgets::BorderType;
use ratatui::widgets::{Block, Borders, Widget};
use unicode_segmentation::UnicodeSegmentation;

use crate::editor::layout::{
    CURSOR_COLUMNS, count_rows, cursor_location, display_grapheme, grapheme_width, label_overlays,
    rows,
};
use crate::editor::{Editor, Mode};
use demi_render::theme;

/// Legacy bordered editor geometry, kept for the editor's own tests.
#[cfg(test)]
pub(crate) fn content_width(width: u16) -> usize {
    usize::from(width.saturating_sub(2)).saturating_sub(CURSOR_COLUMNS)
}

/// Full chat width, holding only the primary cursor cell in reserve.
pub(crate) fn composer_content_width(width: u16) -> usize {
    usize::from(width).saturating_sub(CURSOR_COLUMNS)
}

/// Height the chat composer wants, including its one activity rule.
pub(crate) fn composer_desired_height(editor: &Editor, width: u16, max_rows: u16) -> u16 {
    let rows = count_rows(
        editor,
        composer_content_width(width),
        usize::from(max_rows.max(1)),
    );
    (rows.max(1) as u16).saturating_add(1)
}

/// Draw a bordered editor and return the primary terminal cursor cell.
///
/// The final inner column is reserved for the terminal cursor. It is also
/// excluded from soft-wrap layout and vertical-navigation viewport sizing.
#[cfg(test)]
pub(crate) fn draw(
    editor: &Editor,
    area: Rect,
    buf: &mut Buffer,
    border: Style,
) -> Option<Position> {
    if area.height <= 1 {
        let inner = Rect::new(
            area.x.saturating_add(1),
            area.y,
            area.width.saturating_sub(2),
            area.height,
        );
        return draw_content(editor, inner, buf);
    }
    let block = if area.height == 2 {
        Block::new().borders(Borders::TOP | Borders::LEFT | Borders::RIGHT)
    } else {
        Block::bordered().title_bottom(mode_line(editor))
    }
    .border_type(BorderType::Rounded)
    .border_style(border);
    let inner = block.inner(area);
    block.render(area, buf);
    draw_content(editor, inner, buf)
}

/// A prompt with a top rule and open bottom. Chat mode/search lives in
/// the terminal footer; the answer editor has its own independent chrome.
pub(crate) fn draw_composer(
    editor: &Editor,
    area: Rect,
    buf: &mut Buffer,
    border: Style,
) -> Option<Position> {
    let inner = if area.height <= 1 {
        area
    } else {
        let block = Block::new().borders(Borders::TOP).border_style(border);
        let inner = block.inner(area);
        block.render(area, buf);
        inner
    };
    draw_content(editor, inner, buf)
}

pub(crate) fn composer_mode(editor: &Editor) -> Line<'static> {
    mode_line(editor).left_aligned()
}

/// Draw an answer inside the inbox's existing outline.
pub(crate) fn draw_inline(editor: &mut Editor, area: Rect, buf: &mut Buffer) -> Option<Position> {
    let show_mode = area.height >= 2;
    let height = area.height.saturating_sub(u16::from(show_mode));
    if show_mode && area.width > 0 {
        let mode_area = Rect::new(area.x, area.y + height, area.width, 1);
        mode_line(editor).render(mode_area, buf);
    }
    let inner = Rect::new(area.x, area.y, area.width, height);
    editor.set_viewport_width((inner.width as usize).saturating_sub(CURSOR_COLUMNS));
    draw_content(editor, inner, buf)
}

fn mode_line(editor: &Editor) -> Line<'static> {
    let label = editor.mode_label();
    let label_style = match editor.mode() {
        Mode::Insert => theme::MUTED,
        Mode::Normal => theme::OWNER,
        Mode::Select => theme::EDITOR_SELECT_MODE,
    };
    match editor.prompt() {
        Some(prompt) => {
            Line::from(format!(" s/ {}█ ", crate::literal::safe_inline(prompt))).left_aligned()
        }
        None => Line::styled(format!(" {label} "), label_style).right_aligned(),
    }
}

fn draw_content(editor: &Editor, inner: Rect, buf: &mut Buffer) -> Option<Position> {
    if inner.width == 0 || inner.height == 0 {
        return None;
    }

    let content_width = (inner.width as usize).saturating_sub(CURSOR_COLUMNS);
    let visual_rows = rows(editor, content_width);
    let primary_cursor = cursor_location(editor, &visual_rows, editor.cursor_offset());
    let overlays = label_overlays(editor, &visual_rows);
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
            let label_char = overlays.get(&offset).copied();
            let (symbol, width) = display_grapheme(grapheme, logical_col, label_char);

            let mut style = if editor.is_selected(offset) {
                theme::HIGHLIGHT
            } else {
                Style::new()
            };
            if label_char.is_some() {
                style = theme::EDITOR_JUMP_LABEL;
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

        if let Some((cursor_row, cursor_col)) = primary_cursor
            && row_index == cursor_row
        {
            let cursor_x = inner
                .x
                .saturating_add(cursor_col.min(inner.width.saturating_sub(1) as usize) as u16);
            cursor_position = Some(Position::new(cursor_x, y));
        }
    }

    // The terminal draws only the primary cursor. Paint secondary block
    // cursors after text, including virtual cells on line endings and EOF.
    for cursor in editor.secondary_cursors() {
        let Some((row_index, column)) = cursor_location(editor, &visual_rows, cursor) else {
            continue;
        };
        if row_index < scroll || row_index - scroll >= inner.height as usize {
            continue;
        }
        let grapheme_end = next_grapheme_boundary(editor.rope().slice(..), cursor);
        let grapheme = editor.rope().slice(cursor..grapheme_end).to_string();
        let width = grapheme_width(&grapheme, visual_rows[row_index].visual_start + column);
        let column = column.min(inner.width.saturating_sub(1) as usize);
        let width = width.min(content_width.saturating_sub(column).max(1));
        let y = inner.y.saturating_add((row_index - scroll) as u16);
        for dx in 0..width {
            let x = inner.x.saturating_add((column + dx) as u16);
            buf[(x, y)].set_style(theme::EDITOR_CURSOR);
        }
    }

    cursor_position
}
