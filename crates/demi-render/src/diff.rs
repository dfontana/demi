//! Unified diff from `similar`, syntax-highlighted per side. Changed rows are marked by a red or
//! green gutter (line number and sign), not a background tint, so they read on any terminal
//! theme; removed code is also dimmed.
use crate::highlight::{highlight, lang_for_path};
use crate::selection::Row;
use crate::theme;
use crate::wrap::wrap_rows_indent as wrap_line_indent;
use ratatui::text::{Line, Span};
use similar::{ChangeTag, TextDiff};

pub fn counts(old: &str, new: &str) -> (usize, usize) {
    let d = TextDiff::from_lines(old, new);
    d.iter_all_changes()
        .fold((0, 0), |(a, r), c| match c.tag() {
            ChangeTag::Insert => (a + 1, r),
            ChangeTag::Delete => (a, r + 1),
            ChangeTag::Equal => (a, r),
        })
}

pub fn diff_lines(path: &str, old: Option<&str>, new: &str, width: usize) -> Vec<Line<'static>> {
    diff_rows(path, old, new, width)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

pub(crate) fn diff_rows(path: &str, old: Option<&str>, new: &str, width: usize) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    let old = old.unwrap_or("");
    let lang = lang_for_path(path);
    let (hl_old, hl_new) = (highlight(old, lang), highlight(new, lang));
    let d = TextDiff::from_lines(old, new);
    let num_w = old
        .lines()
        .count()
        .max(new.lines().count())
        .max(1)
        .to_string()
        .len();
    let mut out = Vec::new();
    for (gi, group) in d.grouped_ops(3).iter().enumerate() {
        if gi > 0 {
            out.extend(wrap_line_indent(
                Line::from(Span::styled(format!("{:>num_w$} ⋮", ""), theme::MUTED)),
                width,
                Some(0),
            ));
        }
        for op in group {
            for c in d.iter_changes(op) {
                let (sign, gutter, n, spans) = match c.tag() {
                    ChangeTag::Delete => ("-", theme::ERROR, c.old_index().unwrap(), &hl_old),
                    ChangeTag::Insert => ("+", theme::OK, c.new_index().unwrap(), &hl_new),
                    ChangeTag::Equal => (" ", theme::MUTED, c.new_index().unwrap(), &hl_new),
                };
                let mut row = vec![Span::styled(format!("{:>num_w$} {sign} ", n + 1), gutter)];
                let code = spans.get(n).cloned().unwrap_or_default();
                if sign == "-" {
                    row.extend(code.into_iter().map(|mut span| {
                        span.style = span.style.patch(theme::MUTED);
                        span
                    }));
                } else {
                    row.extend(code);
                }
                let gutter_bytes = row[0].content.len();
                let mut rows = wrap_line_indent(Line::from(row), width, Some(num_w + 3));
                let mut remaining = gutter_bytes;
                for row in &mut rows {
                    let omitted = remaining.min(row.copy.text.len());
                    row.copy.omit_prefix(omitted);
                    remaining -= omitted;
                }
                out.extend(rows);
                if c.missing_newline() {
                    out.extend(wrap_line_indent(
                        Line::from(Span::styled("\\ No newline at end of file", theme::MUTED)),
                        width,
                        Some(0),
                    ));
                }
            }
        }
    }
    out
}
