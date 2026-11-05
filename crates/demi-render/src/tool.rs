//! Tool rows. Collapsed: exactly one row, `name <state> <params…> → <summary>`, truncated to
//! width (params shrink first). Expanded: the row plus a kind-specific body indented 2 columns.
use crate::model::{Tool, ToolKind, ToolOut, ToolStatus};
use crate::wrap::{truncate, wrap_line};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

const BODY_CAP: usize = 40; // full detail lives in the harness TUI (attach)

fn is_table_border(line: &Line<'_>) -> bool {
    let mut horizontal = false;
    line.spans
        .iter()
        .flat_map(|span| span.content.chars())
        .all(|c| match c {
            '─' | '┬' | '┼' | '┴' => {
                horizontal = true;
                true
            }
            '┌' | '┐' | '└' | '┘' | '├' | '┤' | '│' | ' ' => true,
            _ => false,
        })
        && horizontal
}

fn first_substantive_line(lines: &[Line<'static>]) -> Option<&Line<'static>> {
    lines
        .iter()
        .find(|line| line.width() > 0 && !is_table_border(line))
}

fn glyph(s: ToolStatus) -> Span<'static> {
    match s {
        ToolStatus::Pending => "○".dim(),
        ToolStatus::Running => "◐".cyan(),
        ToolStatus::Done => "✓".green(),
        ToolStatus::Failed => "✗".red(),
        ToolStatus::Cancelled => "⊘".dim(),
    }
}

pub fn summary(t: &Tool) -> String {
    if let Some(s) = &t.summary {
        return s.clone();
    }
    // Dispatch completion means the worker was accepted, not that its task finished.
    // Its adapter-normalized title already carries the useful launch metadata.
    if t.name == "dispatch" && !t.params.is_empty() && t.status != ToolStatus::Failed {
        return String::new();
    }
    let n = |s: &str| s.lines().count();
    t.output
        .first()
        .map(|o| match o {
            ToolOut::Diff { old, new, .. } => {
                let (a, r) = crate::diff::counts(old.as_deref().unwrap_or(""), new);
                if old.is_none() {
                    format!("new file, {a} lines")
                } else {
                    format!("+{a} -{r}")
                }
            }
            ToolOut::Terminal { text, exit_code } => {
                let last = text
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                // On failure prefer the first diagnostic-looking line over the last line.
                let err = text
                    .lines()
                    .find(|l| l.contains("error") || l.contains("Error") || l.starts_with("FAIL"));
                match exit_code {
                    Some(c) if *c != 0 => format!("exit {c} · {}", err.unwrap_or(&last).trim()),
                    _ => last,
                }
            }
            ToolOut::Text(s) if t.kind == ToolKind::Read => format!("{} lines", n(s)),
            ToolOut::Text(s) if t.kind == ToolKind::Search => format!("{} matches", n(s)),
            ToolOut::Text(s) => {
                if n(s) <= 1 {
                    s.trim().to_string()
                } else {
                    format!("{} · {} lines", s.lines().next().unwrap_or("").trim(), n(s))
                }
            }
            ToolOut::Markdown(s) => {
                let rendered = crate::markdown(s, 120);
                first_substantive_line(&rendered)
                    .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
                    .unwrap_or_default()
            }
        })
        .unwrap_or_else(|| {
            if t.status == ToolStatus::Running {
                "…".into()
            } else {
                String::new()
            }
        })
}

pub fn header(t: &Tool, width: usize, focused: bool) -> Line<'static> {
    let sum = summary(t);
    let fixed = t.name.width() + 3; // "name ✓ "
    let sum_w = if sum.is_empty() { 0 } else { sum.width() + 3 };
    // Params get what's left after name/state/summary, but at least 12 cols when present.
    let params_room = width
        .saturating_sub(fixed + sum_w)
        .max(12.min(t.params.width()));
    let params = truncate(Line::from(t.params.clone()), params_room);
    let mut spans = vec![
        Span::from(t.name.clone()).bold(),
        " ".into(),
        glyph(t.status),
        " ".into(),
    ];
    spans.extend(params.spans);
    if !sum.is_empty() {
        let s = if t.status == ToolStatus::Failed {
            Style::new().red()
        } else {
            Style::new().dim()
        };
        spans.push(" → ".dim());
        spans.push(Span::styled(sum, s));
    }
    let mut l = truncate(Line::from(spans), width);
    if focused {
        l = l.style(Style::new().reversed());
    }
    l
}

fn cap(mut v: Vec<Line<'static>>, from_end: bool) -> Vec<Line<'static>> {
    if v.len() <= BODY_CAP {
        return v;
    }
    let hidden = v.len() - BODY_CAP;
    let note = Line::from(format!("… {hidden} more rows (attach for full output)").dim());
    if from_end {
        v.drain(..hidden);
        v.insert(0, note);
    } else {
        v.truncate(BODY_CAP);
        v.push(note);
    }
    v
}

pub fn body(t: &Tool, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let indent = width.saturating_sub(1).min(2);
    let w = width - indent;
    let cap = |v, end| {
        cap(v, end)
            .into_iter()
            .map(|l| truncate(l, w))
            .collect::<Vec<_>>()
    };
    let mut out = Vec::new();
    for o in &t.output {
        let lines = match o {
            ToolOut::Diff { path, old, new } => {
                crate::diff::diff_lines(&path.to_string_lossy(), old.as_deref(), new, w)
            }
            ToolOut::Terminal { text, exit_code } => {
                let mut v: Vec<_> = text
                    .lines()
                    .flat_map(|l| wrap_line(Line::from(l.to_string()).dim(), w))
                    .collect();
                if let Some(c) = exit_code.filter(|c| *c != 0) {
                    v.push(Line::from(format!("exit {c}").red()));
                }
                cap(v, true)
            }
            ToolOut::Text(s) if t.kind == ToolKind::Read => cap(
                crate::markdown::code_block(s, crate::highlight::lang_for_path(&t.params), w),
                false,
            ),
            ToolOut::Text(s) => cap(
                s.lines()
                    .flat_map(|l| wrap_line(Line::from(l.to_string()).dim(), w))
                    .collect(),
                false,
            ),
            ToolOut::Markdown(m) => cap(crate::markdown(m, w), false),
        };
        out.extend(lines.into_iter().map(|mut l| {
            l.spans.insert(0, Span::raw(" ".repeat(indent)));
            l
        }));
    }
    out
}

/// A thinking block as a tool-style row: `thinking <first words…>`, with the full text as its
/// expanded body.
pub fn thinking_lines(
    text: &str,
    redacted: bool,
    width: usize,
    expanded: bool,
    focused: bool,
) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let text = if redacted { "(redacted)" } else { text };
    let indent = width.saturating_sub(1).min(2);
    let rendered = crate::markdown(text, width - indent);
    let mut spans = vec![Span::from("thinking").bold().italic(), " ".into()];
    if let Some(gist) = first_substantive_line(&rendered) {
        spans.extend(gist.spans.iter().cloned().map(|mut s| {
            s.style = gist.style.patch(s.style).dim().italic();
            s
        }));
    }
    let mut head = truncate(Line::from(spans), width);
    if focused {
        head = head.style(Style::new().reversed());
    }
    let mut v = vec![head];
    if expanded {
        v.extend(rendered.into_iter().map(|mut l| {
            l.style = l.style.dim().italic();
            l.spans.insert(0, Span::raw(" ".repeat(indent)));
            l
        }));
    }
    v
}

pub fn tool_lines(t: &Tool, width: usize, expanded: bool, focused: bool) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let mut v = vec![header(t, width, focused)];
    if expanded {
        v.extend(body(t, width));
    }
    v
}
