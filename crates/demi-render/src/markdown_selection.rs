//! Copy provenance from the pinned renderer's *unmodified* Markdown output.
//! tui-markdown 0.3.12 exposes no parser-event entry point. Its span boundaries
//! still distinguish raw SoftBreak spaces and table cell content from layout.
use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use ratatui::style::Style;
use ratatui::text::Line;
use tui_markdown::{Options, StyleSheet};
use unicode_segmentation::UnicodeSegmentation;

use super::DemiStyle;
use crate::links::{Labels, Targets};
use crate::selection::{CopyCell, CopyRow, CopyTable, Row, TableCell};
use crate::wrap::{printable, wrap_rows, wrap_rows_soft};

fn printable_len(text: &str) -> usize {
    printable(text).map(char::len_utf8).sum()
}

/// In the pinned renderer, text events become owned spans, whereas a parser
/// SoftBreak emits an unstyled borrowed " ". Exclude the shared blockquote
/// prefix space. Nothing is injected into or reparsed with the owner's source.
fn soft_breaks(line: &Line<'_>) -> Vec<usize> {
    let quotes = line
        .spans
        .iter()
        .take_while(|s| matches!(s.content, Cow::Borrowed(">")))
        .count();
    let mut offset = 0;
    let mut breaks = Vec::new();
    for (i, span) in line.spans.iter().enumerate() {
        if matches!(span.content, Cow::Borrowed(" "))
            && span.style == Style::default()
            && !(quotes > 0 && i == quotes)
        {
            breaks.push(offset);
        }
        offset += printable_len(&span.content);
    }
    breaks
}

fn border(line: &Line<'_>, first: char) -> bool {
    line.spans
        .iter()
        .any(|s| s.style == DemiStyle.table_border() && s.content.starts_with(first))
}

struct CellPart {
    spans: Range<usize>,
    /// Byte offset in the sanitized, flattened renderer line (before our wrap).
    start: usize,
    text: String,
}

/// Table content is delimited by dedicated border spans. Each cell has one
/// generated padding span at either end; don't trim source whitespace itself.
fn cell_parts(line: &Line<'_>) -> Vec<CellPart> {
    let borders: Vec<_> = line
        .spans
        .iter()
        .enumerate()
        .filter_map(|(i, s)| (s.style == DemiStyle.table_border() && s.content == "│").then_some(i))
        .collect();
    let offsets: Vec<_> = std::iter::once(0)
        .chain(line.spans.iter().scan(0, |n, s| {
            *n += printable_len(&s.content);
            Some(*n)
        }))
        .collect();
    borders
        .windows(2)
        .filter_map(|b| {
            let (start, end) = (b[0] + 2, b[1].saturating_sub(1));
            (start <= end).then(|| CellPart {
                spans: start..end,
                start: offsets[start],
                text: line.spans[start..end]
                    .iter()
                    .flat_map(|s| printable(&s.content))
                    .collect(),
            })
        })
        .collect()
}

fn logical_tables(lines: &[Line<'_>], labels: &mut Labels<'_>) -> Vec<(Arc<CopyTable>, Targets)> {
    let mut tables = Vec::new();
    let mut links = Targets::default();
    let mut current: Option<CopyTable> = None;
    let mut row = 0;
    for line in lines {
        if border(line, '┌') {
            current = Some(CopyTable {
                text: String::new(),
                cells: Vec::new(),
            });
            row = 0;
        }
        if let Some(table) = &mut current {
            let parts = cell_parts(line);
            if !parts.is_empty() {
                if row > 0 {
                    table.text.push('\n');
                }
                for (column, part) in parts.into_iter().enumerate() {
                    if column > 0 {
                        table.text.push('\t');
                    }
                    let start = table.text.len();
                    links.extend(&line.spans[part.spans], &part.text, start, Some(labels));
                    table.text.push_str(&part.text);
                    table.cells.push(TableCell {
                        bytes: start..table.text.len(),
                        row,
                        column,
                    });
                }
                row += 1;
            }
        }
        if border(line, '└')
            && let Some(table) = current.take()
        {
            tables.push((Arc::new(table), std::mem::take(&mut links)));
        }
    }
    tables
}

struct SourceRange {
    display: Range<usize>,
    source: Range<usize>,
}

/// Match a visible fragment in source order, allowing only the renderer's
/// known elisions: boundary whitespace and control graphemes (notably tabs).
/// Per-character ranges retain byte gaps instead of assuming a contiguous
/// substring; a visible grapheme can itself span an elided source tab.
fn align_fragment(part: &CellPart, source: &str, base: usize) -> Option<(Vec<SourceRange>, usize)> {
    let match_prefix = |mut cursor: usize| {
        let mut ranges = Vec::new();
        for (display, expected) in part.text.char_indices() {
            loop {
                let actual = source[cursor..].chars().next()?;
                let end = cursor + actual.len_utf8();
                if actual == expected {
                    ranges.push(SourceRange {
                        display: part.start + display..part.start + display + expected.len_utf8(),
                        source: base + cursor..base + end,
                    });
                    cursor = end;
                    break;
                }
                if actual.is_control() {
                    cursor = end;
                } else {
                    return None;
                }
            }
        }
        Some((ranges, base + cursor))
    };
    let mut prefix = 0;
    loop {
        // Commit only a complete fragment match. A plain space may precede a
        // retained space+combining-mark grapheme with the same first scalar.
        if let Some(aligned) = match_prefix(prefix) {
            return Some(aligned);
        }
        let skipped = source[prefix..].graphemes(true).next()?;
        if !skipped.chars().all(char::is_whitespace) && !skipped.contains(char::is_control) {
            return None;
        }
        prefix += skipped.len();
    }
}

struct TableMap {
    table: Arc<CopyTable>,
    links: Targets,
    row: usize,
    cursors: Vec<usize>,
}

impl TableMap {
    /// Align each renderer-produced fragment with its own logical cell, never
    /// with adjacent columns. This also recovers whitespace elided at cell wraps.
    fn ranges(&mut self, line: &Line<'_>) -> Vec<SourceRange> {
        let parts = cell_parts(line);
        if parts.is_empty() {
            return Vec::new();
        }
        self.cursors.resize(parts.len(), 0);
        let mut ranges = Vec::new();
        for (column, part) in parts.iter().enumerate() {
            let Some(cell) = self
                .table
                .cells
                .iter()
                .find(|cell| cell.row == self.row && cell.column == column)
            else {
                continue;
            };
            if part.text.is_empty() {
                continue;
            }
            let start = cell.bytes.start + self.cursors[column];
            if let Some((fragment, end)) =
                align_fragment(part, &self.table.text[start..cell.bytes.end], start)
            {
                ranges.extend(fragment);
                self.cursors[column] = end - cell.bytes.start;
            }
        }
        if self
            .table
            .cells
            .iter()
            .filter(|cell| cell.row == self.row)
            .all(|cell| {
                self.table.text[cell.bytes.start + self.cursors[cell.column]..cell.bytes.end]
                    .trim()
                    .is_empty()
            })
        {
            self.row += 1;
            self.cursors.fill(0);
        }
        ranges
    }

    fn wrap(&self, line: Line<'_>, width: usize, ranges: &[SourceRange]) -> Vec<Row> {
        let mut offset = 0usize;
        wrap_rows(line, width)
            .into_iter()
            .map(|mut row| {
                let start = offset.saturating_sub(row.copy.overlap);
                let cells: Vec<_> = row
                    .copy
                    .cells
                    .iter()
                    .filter_map(|cell| {
                        let raw = start + cell.bytes.start..start + cell.bytes.end;
                        let first = ranges.partition_point(|range| range.display.end <= raw.start);
                        let end = ranges.partition_point(|range| range.display.start < raw.end);
                        if first >= end {
                            return None;
                        }
                        Some(CopyCell {
                            columns: cell.columns.clone(),
                            // Combining glyphs can cover several character ranges and
                            // elided tabs. Include the original intervening source bytes.
                            bytes: ranges[first].source.start..ranges[end - 1].source.end,
                        })
                    })
                    .collect();
                offset = start + row.copy.text.len();
                row.links = self.links.project(
                    &cells,
                    0,
                    &row.line,
                    width,
                    unicode_width::UnicodeWidthStr::width,
                );
                row.copy = CopyRow {
                    cells,
                    table: Some(self.table.clone()),
                    ..CopyRow::default()
                };
                row
            })
            .collect()
    }
}

pub(super) fn rows(document: &str, width: usize, options: &Options<DemiStyle>) -> Vec<Row> {
    let rendered = tui_markdown::from_str_with_options(document, options);
    let (mut labels, mut table_labels) = crate::links::markdown_labels(document);
    // Wrapped table cells elide boundary whitespace. Only a natural-width
    // render retains it along with the renderer's inline text semantics.
    let tables = if rendered.lines.iter().any(|line| border(line, '┌')) {
        logical_tables(
            &tui_markdown::from_str_with_options(document, &Options::new(DemiStyle)).lines,
            &mut table_labels,
        )
    } else {
        Vec::new()
    };
    let mut tables = tables.into_iter();
    let mut table: Option<TableMap> = None;
    let mut out = Vec::new();
    for line in rendered.lines {
        if border(&line, '┌') {
            table = tables.next().map(|(table, links)| TableMap {
                table,
                links,
                row: 0,
                cursors: Vec::new(),
            });
        }
        if let Some(map) = &mut table {
            let bottom = border(&line, '└');
            let ranges = map.ranges(&line);
            out.extend(map.wrap(line, width, &ranges));
            if bottom {
                table = None;
            }
        } else {
            let breaks = soft_breaks(&line);
            out.extend(wrap_rows_soft(line, width, &breaks, &mut labels));
        }
    }
    out
}
