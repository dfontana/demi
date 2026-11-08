//! Soft-wrap layout (port of Pi's `wordWrapLine`) and the `gw` label overlay.

use std::collections::HashMap;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::{Editor, TAB_WIDTH};
/// A terminal cursor cell remains available after the wrapped text.
pub(crate) const CURSOR_COLUMNS: usize = 1;

/// One visual row: logical line, char range within that line, text.
#[derive(Clone, Debug)]
pub struct Row {
    pub line: usize,
    /// Char offset of the row start within the whole document.
    pub doc_start: usize,
    /// Display column of `text`'s first grapheme within its logical line.
    pub visual_start: usize,
    pub text: String,
}

/// Width of a grapheme at a logical display column. Tabs advance to the next
/// `TAB_WIDTH` stop; other graphemes occupy at least one cell so zero-width
/// standalone marks cannot stall layout.
pub(crate) fn grapheme_width(grapheme: &str, column: usize) -> usize {
    if grapheme == "\t" {
        TAB_WIDTH - column % TAB_WIDTH
    } else {
        grapheme.width().max(1)
    }
}

/// Render one grapheme into its display cells. A label replaces the grapheme
/// while preserving its width; tabs expand to spaces and standalone
/// zero-width graphemes receive a dotted-circle base. Widget styling and
/// viewport clipping stay with the widget.
pub(crate) fn display_grapheme(
    grapheme: &str,
    logical_column: usize,
    label: Option<char>,
) -> (String, usize) {
    let width = grapheme_width(grapheme, logical_column);
    let display = if let Some(label) = label {
        let mut display = String::with_capacity(width);
        display.push(label);
        display.extend(std::iter::repeat_n(' ', width.saturating_sub(1)));
        display
    } else if grapheme == "\t" {
        " ".repeat(width)
    } else if grapheme.width() == 0 {
        format!("◌{grapheme}")
    } else {
        grapheme.to_owned()
    };
    (display, width)
}

fn display_width(text: &str) -> usize {
    let mut column = 0usize;
    for grapheme in text.graphemes(true) {
        column = column.saturating_add(grapheme_width(grapheme, column));
    }
    column
}

/// Split a logical line into rows of at most `max` display columns, breaking
/// after whitespace when possible and hard-breaking overlong words. Returned
/// ranges are byte offsets and always lie on grapheme boundaries. A single
/// wide grapheme is kept intact even when it cannot fit in a one-column row.
pub fn wrap_line(line: &str, max: usize) -> Vec<(usize, usize)> {
    let max = max.max(1);
    if line.is_empty() || display_width(line) <= max {
        return vec![(0, line.len())];
    }

    let graphemes: Vec<(usize, &str)> = line.grapheme_indices(true).collect();
    let mut out = Vec::new();
    let (mut start, mut row_width, mut display_col) = (0usize, 0usize, 0usize);
    let mut opportunity: Option<(usize, usize)> = None; // next word byte, row width through whitespace

    for (i, &(byte, grapheme)) in graphemes.iter().enumerate() {
        let width = grapheme_width(grapheme, display_col);
        if row_width.saturating_add(width) > max {
            match opportunity {
                Some((next_word, whitespace_width))
                    if row_width
                        .saturating_sub(whitespace_width)
                        .saturating_add(width)
                        <= max =>
                {
                    out.push((start, next_word));
                    start = next_word;
                    row_width -= whitespace_width;
                }
                _ if start < byte => {
                    out.push((start, byte));
                    start = byte;
                    row_width = 0;
                }
                _ => {}
            }
            opportunity = None;
        }

        row_width = row_width.saturating_add(width);
        display_col = display_col.saturating_add(width);
        let is_whitespace = grapheme.chars().all(char::is_whitespace);
        if let Some(&(next_byte, next_grapheme)) = graphemes.get(i + 1)
            && is_whitespace
            && !next_grapheme.chars().all(char::is_whitespace)
        {
            opportunity = Some((next_byte, row_width));
        }
    }

    if start < line.len() {
        out.push((start, line.len()));
    }
    out
}

/// Visual rows for the whole buffer at `layout_width` columns.
///
/// The internal input document ends with a private CRLF. Rope exposes the
/// empty logical line after it as a final row; it is not user content, so omit
/// only that synthetic last line while keeping real empty lines in the input.
pub fn rows(ed: &Editor, layout_width: usize) -> Vec<Row> {
    let rope = ed.rope();
    let line_count = rope.len_lines();
    let mut out = Vec::new();

    for line_no in 0..line_count {
        let rope_line = rope.line(line_no);
        if line_no + 1 == line_count && rope_line.len_chars() == 0 {
            continue;
        }

        let source = rope_line.to_string();
        let content_end = source.strip_suffix('\n').map_or(source.len(), str::len);
        let content_end = if content_end > 0 && source[..content_end].ends_with('\r') {
            content_end - 1
        } else {
            content_end
        };
        let content = &source[..content_end];
        let line_start = rope.line_to_char(line_no);

        for (start, end) in wrap_line(content, layout_width) {
            let prefix = &content[..start];
            out.push(Row {
                line: line_no,
                doc_start: line_start + prefix.chars().count(),
                visual_start: display_width(prefix),
                text: content[start..end].to_owned(),
            });
        }
    }

    out
}

/// Find the visible row and its display column for a document character
/// offset. At a soft-wrap boundary the cursor belongs to the following row;
/// offsets in a line ending stay at the visible end of that logical line.
pub(crate) fn cursor_location(ed: &Editor, rows: &[Row], offset: usize) -> Option<(usize, usize)> {
    if rows.is_empty() {
        return None;
    }

    let rope = ed.rope();
    let offset = offset.min(ed.input_end());
    let line = rope.char_to_line(offset);
    let line_start = rope.line_to_char(line);
    let line_column = offset.saturating_sub(line_start);

    let (row_index, row) = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.line == line)
        .rfind(|(_, row)| row.doc_start.saturating_sub(line_start) <= line_column)?;

    let row_start = row.doc_start.saturating_sub(line_start);
    let target = line_column
        .saturating_sub(row_start)
        .min(row.text.chars().count());
    let mut chars = 0usize;
    let mut display_col = 0usize;
    let mut logical_col = row.visual_start;

    for grapheme in row.text.graphemes(true) {
        let grapheme_chars = grapheme.chars().count();
        if target < chars.saturating_add(grapheme_chars) {
            break;
        }
        let width = grapheme_width(grapheme, logical_col);
        display_col = display_col.saturating_add(width);
        logical_col = logical_col.saturating_add(width);
        chars = chars.saturating_add(grapheme_chars);
    }

    Some((row_index, display_col))
}

/// Map a display column within one visual row to a document character offset.
/// A wide grapheme or tab is indivisible, so a column inside it maps to its
/// start. At the end of a soft-wrapped row, clamp to its last grapheme: the
/// boundary itself belongs to the following row, and using it would skip the
/// row on the next vertical move. A logical line end remains a valid target
/// (including an explicit newline or the input EOF before the sentinel).
pub(crate) fn position_at_column(rows: &[Row], row_index: usize, column: usize) -> Option<usize> {
    let row = rows.get(row_index)?;
    let soft_wrap_follows = rows
        .get(row_index + 1)
        .is_some_and(|next| next.line == row.line);
    let mut chars = 0usize;
    let mut display_col = 0usize;
    let mut logical_col = row.visual_start;
    let mut last_grapheme_start = None;

    for grapheme in row.text.graphemes(true) {
        let width = grapheme_width(grapheme, logical_col);
        if column < display_col.saturating_add(width) {
            return Some(row.doc_start + chars);
        }
        last_grapheme_start = Some(row.doc_start + chars);
        chars += grapheme.chars().count();
        display_col = display_col.saturating_add(width);
        logical_col = logical_col.saturating_add(width);
    }

    if soft_wrap_follows && column >= display_col {
        return Some(last_grapheme_start.unwrap_or(row.doc_start));
    }
    Some(row.doc_start + chars)
}

/// Active labels mapped to the first two grapheme starts of each target word.
/// A typed prefix hides labels that do not begin with that prefix.
pub(crate) fn label_overlays(ed: &Editor, rows: &[Row]) -> HashMap<usize, char> {
    let Some((labels, prefix)) = ed.labels() else {
        return HashMap::new();
    };

    let mut grapheme_offsets = Vec::new();
    for row in rows {
        let mut char_offset = 0usize;
        for grapheme in row.text.graphemes(true) {
            grapheme_offsets.push((row.line, row.doc_start + char_offset));
            char_offset += grapheme.chars().count();
        }
    }

    let mut overlays = HashMap::new();
    for (label, target) in labels {
        if prefix.is_some_and(|first| !label.starts_with(first)) {
            continue;
        }
        let Some(first_index) = grapheme_offsets
            .iter()
            .position(|(_, offset)| *offset == target)
        else {
            continue;
        };
        let (line, first_offset) = grapheme_offsets[first_index];
        let mut chars = label.chars();
        if let Some(first) = chars.next() {
            overlays.insert(first_offset, first);
        }
        if let (Some(second), Some((next_line, next_offset))) =
            (chars.next(), grapheme_offsets.get(first_index + 1))
            && *next_line == line
        {
            overlays.insert(*next_offset, second);
        }
    }
    overlays
}

/// Render one visual row into display text, including tabs and active labels.
pub(crate) fn display_row(row: &Row, overlays: &HashMap<usize, char>) -> String {
    let mut rendered = String::new();
    let mut char_offset = 0usize;
    let mut logical_col = row.visual_start;

    for grapheme in row.text.graphemes(true) {
        let offset = row.doc_start + char_offset;
        let (display, width) =
            display_grapheme(grapheme, logical_col, overlays.get(&offset).copied());
        rendered.push_str(&display);
        logical_col = logical_col.saturating_add(width);
        char_offset += grapheme.chars().count();
    }
    rendered
}

/// Plain rendered body as Pi's black-box tests see it (`render(width)` minus
/// borders, trailing spaces trimmed). Layout reserves one column for the cursor.
pub fn render_body(ed: &Editor, width: usize) -> Vec<String> {
    let visual_rows = rows(ed, width.saturating_sub(CURSOR_COLUMNS));
    let overlays = label_overlays(ed, &visual_rows);
    visual_rows
        .iter()
        .map(|row| display_row(row, &overlays).trim_end().to_owned())
        .collect()
}
