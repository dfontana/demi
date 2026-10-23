//! Unified diff from `similar`, syntax-highlighted per side, on red/green row tints.
use crate::highlight::{highlight, lang_for_path};
use crate::wrap::wrap_line_indent;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use similar::{ChangeTag, TextDiff};

const DEL_BG: Color = Color::Rgb(60, 24, 28);
const INS_BG: Color = Color::Rgb(22, 52, 32);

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
                Line::from(format!("{:>num_w$} ⋮", "").dim()),
                width,
                Some(0),
            ));
        }
        for op in group {
            for c in d.iter_changes(op) {
                let (sign, bg, n, spans) = match c.tag() {
                    ChangeTag::Delete => ("-", Some(DEL_BG), c.old_index().unwrap(), &hl_old),
                    ChangeTag::Insert => ("+", Some(INS_BG), c.new_index().unwrap(), &hl_new),
                    ChangeTag::Equal => (" ", None, c.new_index().unwrap(), &hl_new),
                };
                let mut row = vec![
                    Span::from(format!("{:>num_w$} ", n + 1)).dim(),
                    Span::from(format!("{sign} ")).style(match sign {
                        "-" => Style::new().red(),
                        "+" => Style::new().green(),
                        _ => Style::new(),
                    }),
                ];
                row.extend(spans.get(n).cloned().unwrap_or_default());
                let mut line = Line::from(row);
                if let Some(bg) = bg {
                    line = line.style(Style::new().bg(bg));
                }
                for mut l in wrap_line_indent(line, width, Some(num_w + 3)) {
                    // Paint the tint across the full row.
                    let pad = width.saturating_sub(l.width());
                    if bg.is_some() && pad > 0 {
                        l.spans.push(Span::raw(" ".repeat(pad)));
                    }
                    out.push(l);
                }
                if c.missing_newline() {
                    out.extend(wrap_line_indent(
                        Line::from("\\ No newline at end of file").dim(),
                        width,
                        Some(0),
                    ));
                }
            }
        }
    }
    out
}
