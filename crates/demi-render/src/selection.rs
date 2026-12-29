//! Logical text and grapheme/cell provenance carried alongside physical rows.
//! Padding and image placeholders have no source cells; wrapping never invents text.
use std::borrow::Borrow;
use std::ops::Range;
use std::sync::Arc;

use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CopyRow {
    pub text: String,
    pub cells: Vec<CopyCell>,
    /// A logical line ends here, rather than a soft visual wrap.
    pub newline: bool,
    /// Source bytes shared with the preceding row (a tab can span multiple rows).
    pub(crate) overlap: usize,
    /// Table cells share logical text even when columns interleave on screen.
    pub(crate) table: Option<Arc<CopyTable>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CopyTable {
    pub text: String,
    pub cells: Vec<TableCell>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TableCell {
    pub bytes: Range<usize>,
    pub row: usize,
    pub column: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyCell {
    pub columns: Range<usize>,
    pub bytes: Range<usize>,
}

impl CopyRow {
    pub(crate) fn push(&mut self, source: &str, column: usize, width: usize) {
        // Empty source marks another display cell of the preceding tab.
        if source.is_empty() {
            if let Some(previous) = self.cells.last() {
                self.cells.push(CopyCell {
                    columns: column..column + width,
                    bytes: previous.bytes.clone(),
                });
                return;
            }
            self.overlap = 1;
            self.push("\t", column, width);
            return;
        }
        let start = self.text.len();
        self.text.push_str(source);
        if width > 0 {
            self.cells.push(CopyCell {
                columns: column..column + width,
                bytes: start..self.text.len(),
            });
        }
    }

    pub(crate) fn indent(&mut self, amount: usize) {
        for cell in &mut self.cells {
            cell.columns.start += amount;
            cell.columns.end += amount;
        }
    }

    /// Remove a rendered gutter from source text, without moving its screen cells.
    pub(crate) fn omit_prefix(&mut self, bytes: usize) {
        let bytes = bytes.min(self.text.len());
        self.text.drain(..bytes);
        self.cells.retain_mut(|cell| {
            if cell.bytes.start < bytes {
                return false;
            }
            cell.bytes.start -= bytes;
            cell.bytes.end -= bytes;
            true
        });
    }

    pub fn contains(&self, column: usize) -> bool {
        self.cells.iter().any(|cell| cell.columns.contains(&column))
    }

    /// Inclusive cell endpoint, snapped to a whole grapheme; padding clamps to text edges.
    fn endpoint(&self, column: usize) -> Range<usize> {
        self.cells
            .iter()
            .find(|cell| column < cell.columns.end)
            .map_or_else(
                || {
                    let end = if self.table.is_some() {
                        self.cells.last().map_or(0, |cell| cell.bytes.end)
                    } else {
                        self.text.len()
                    };
                    end..end
                },
                |cell| cell.bytes.clone(),
            )
    }
}

/// Inclusive mouse endpoints (row, terminal cell), in either direction.
/// Rows retain skipped wrap whitespace, but no generated hanging/block indentation.
pub fn selected_text(rows: &[CopyRow], a: (usize, usize), b: (usize, usize)) -> String {
    selected_text_from(rows, a, b)
}

pub(crate) fn selected_text_from(
    rows: &[impl Borrow<CopyRow>],
    a: (usize, usize),
    b: (usize, usize),
) -> String {
    let (a, b) = ordered(a, b);
    let mut out = String::new();
    let mut y = a.0;
    let end_row = rows.len().min(b.0.saturating_add(1));
    while y < end_row {
        let row = rows[y].borrow();
        if let Some(table) = &row.table {
            let start = y;
            let (next, first, last) = table_run(rows, start, end_row, a, b);
            y = next;
            out.push_str(&table_selection(table, &rows[start..y], first, last));
            if y < end_row {
                out.push('\n');
            }
            continue;
        }
        let start = if y == a.0 {
            row.endpoint(a.1).start
        } else {
            row.overlap
        };
        let end = if y == b.0 {
            row.endpoint(b.1).end
        } else {
            row.text.len()
        };
        out.push_str(&row.text[start..end]);
        if y < b.0 && row.newline {
            out.push('\n');
        }
        y += 1;
    }
    out
}

fn ordered(a: (usize, usize), b: (usize, usize)) -> ((usize, usize), (usize, usize)) {
    if a <= b { (a, b) } else { (b, a) }
}

/// The end of the table's row run starting at `start`, and the endpoint
/// columns that fall on its first and last rows.
fn table_run(
    rows: &[impl Borrow<CopyRow>],
    start: usize,
    end: usize,
    a: (usize, usize),
    b: (usize, usize),
) -> (usize, Option<usize>, Option<usize>) {
    let table = rows[start].borrow().table.as_ref();
    let mut y = start;
    while y < end
        && rows[y]
            .borrow()
            .table
            .as_ref()
            .zip(table)
            .is_some_and(|(r, t)| Arc::ptr_eq(r, t))
    {
        y += 1;
    }
    (
        y,
        (start == a.0).then_some(a.1),
        (y - 1 == b.0).then_some(b.1),
    )
}

fn source_extent(ranges: impl Iterator<Item = Range<usize>>) -> Option<Range<usize>> {
    ranges.reduce(|a, b| a.start.min(b.start)..a.end.max(b.end))
}

fn table_bounds(
    rows: &[impl Borrow<CopyRow>],
    a: Option<usize>,
    b: Option<usize>,
) -> Option<Range<usize>> {
    let Range { mut start, mut end } = source_extent(
        rows.iter()
            .flat_map(|row| row.borrow().cells.iter().map(|cell| cell.bytes.clone())),
    )?;
    let first_row = rows[0].borrow();
    let last_row = rows.last().unwrap().borrow();
    let first = a
        .filter(|_| !first_row.cells.is_empty())
        .map(|x| first_row.endpoint(x));
    let last = b
        .filter(|_| !last_row.cells.is_empty())
        .map(|x| last_row.endpoint(x));
    match (first, last) {
        (Some(a), Some(b)) => {
            start = a.start.min(b.start);
            end = a.end.max(b.end);
        }
        (Some(a), None) => start = a.start,
        (None, Some(b)) => end = b.end,
        (None, None) => {}
    }
    Some(start..end)
}

/// Source cells to highlight, matching the logical text selected for copying.
/// A wrapped table cell is one logical stream, not interleaved with other columns.
pub fn selected_cells(
    rows: &[CopyRow],
    a: (usize, usize),
    b: (usize, usize),
) -> Vec<(usize, Range<usize>)> {
    let (a, b) = ordered(a, b);
    let mut selected = Vec::new();
    let mut y = a.0;
    let end = rows.len().min(b.0.saturating_add(1));
    while y < end {
        if rows[y].table.is_some() {
            let start = y;
            let (next, first, last) = table_run(rows, start, end, a, b);
            y = next;
            if let Some(bounds) = table_bounds(&rows[start..y], first, last) {
                for (index, row) in rows[start..y].iter().enumerate() {
                    selected.extend(
                        row.cells
                            .iter()
                            .filter(|cell| {
                                cell.bytes.start < bounds.end && cell.bytes.end > bounds.start
                            })
                            .map(|cell| (start + index, cell.columns.clone())),
                    );
                }
            }
        } else {
            selected.extend(
                rows[y]
                    .cells
                    .iter()
                    .filter(|cell| (y, cell.columns.end - 1) >= a && (y, cell.columns.start) <= b)
                    .map(|cell| (y, cell.columns.clone())),
            );
            y += 1;
        }
    }
    selected
}

fn table_selection(
    table: &CopyTable,
    rows: &[impl Borrow<CopyRow>],
    a: Option<usize>,
    b: Option<usize>,
) -> String {
    let Some(bounds) = table_bounds(rows, a, b) else {
        return String::new();
    };
    let cells: Vec<_> = rows.iter().flat_map(|row| &row.borrow().cells).collect();
    let mut out = String::new();
    let mut previous: Option<&TableCell> = None;
    for logical in &table.cells {
        let Some(range) = source_extent(cells.iter().filter_map(|cell| {
            let from = cell.bytes.start.max(bounds.start).max(logical.bytes.start);
            let to = cell.bytes.end.min(bounds.end).min(logical.bytes.end);
            (from < to).then_some(from..to)
        })) else {
            continue;
        };
        if let Some(before) = previous {
            if logical.row == before.row {
                out.push_str(&"\t".repeat(logical.column.saturating_sub(before.column)));
            } else {
                out.push_str(&"\n".repeat(logical.row.saturating_sub(before.row)));
            }
        }
        out.push_str(&table.text[range]);
        previous = Some(logical);
    }
    out
}

/// One physical row. Keep paint metadata separate from copy provenance:
/// a target-only change must not invalidate an in-progress drag.
#[derive(Clone, Default)]
pub struct Row {
    pub line: Line<'static>,
    pub copy: CopyRow,
    pub links: Vec<crate::links::WebLink>,
}

impl From<Line<'static>> for Row {
    fn from(line: Line<'static>) -> Self {
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        let mut copy = CopyRow {
            newline: true,
            ..CopyRow::default()
        };
        let mut x = 0;
        for g in text.graphemes(true) {
            let width = g.width();
            copy.push(g, x, width);
            x += width;
        }
        Self {
            line,
            copy,
            links: Vec::new(),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/selection.rs"]
mod tests;

impl Borrow<CopyRow> for Row {
    fn borrow(&self) -> &CopyRow {
        &self.copy
    }
}

impl Row {
    pub(crate) fn image(line: Line<'static>) -> Self {
        Self {
            line,
            copy: CopyRow::default(),
            links: Vec::new(),
        }
    }

    pub(crate) fn indent(&mut self, amount: usize) {
        self.line.spans.insert(0, " ".repeat(amount).into());
        self.copy.indent(amount);
        for link in &mut self.links {
            link.columns.start += amount;
            link.columns.end += amount;
        }
    }
}
