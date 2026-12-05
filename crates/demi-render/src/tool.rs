//! Tool rows. Collapsed: exactly one row, `name <state> <params…>  <summary>`, truncated to
//! width (params shrink first). Expanded: the row plus a kind-specific body indented 2 columns.
use crate::graphics::Gfx;
use crate::model::{Tool, ToolKind, ToolOut, ToolStatus};
use crate::selection::Row;
use crate::theme;
use crate::wrap::{truncate, wrap_rows};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

const BODY_CAP: usize = 40; // full detail lives in the harness TUI (attach)

fn content_indent(width: usize) -> usize {
    width.saturating_sub(1).min(crate::view::BLOCK_INDENT)
}

fn glyph(s: ToolStatus) -> Span<'static> {
    match s {
        ToolStatus::Pending => Span::styled(theme::TOOL_PENDING_GLYPH, theme::MUTED),
        ToolStatus::Running => Span::styled(
            theme::TOOL_RUNNING_GLYPH,
            theme::RUNNING.patch(theme::MUTED),
        ),
        ToolStatus::Done => Span::styled(theme::TOOL_DONE_GLYPH, theme::OK.patch(theme::MUTED)),
        ToolStatus::Failed => Span::styled(theme::TOOL_FAILED_GLYPH, theme::FAILURE),
    }
}

pub(crate) fn summary(t: &Tool) -> String {
    if let Some(s) = &t.summary {
        return s.clone();
    }
    // A read image's text is only "Read image file"; its size says more.
    if let Some(img) = t.output.iter().find_map(|o| match o {
        ToolOut::Image(img) => Some(img),
        _ => None,
    }) {
        return crate::graphics::describe(img);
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
            ToolOut::Terminal(text) => text
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("")
                .trim()
                .to_string(),
            ToolOut::Text(s) if t.kind == ToolKind::Read => format!("{} lines", n(s)),
            ToolOut::Text(s) if t.kind == ToolKind::Search => format!("{} matches", n(s)),
            ToolOut::Text(s) => {
                if n(s) <= 1 {
                    s.trim().to_string()
                } else {
                    format!("{} · {} lines", s.lines().next().unwrap_or("").trim(), n(s))
                }
            }
            ToolOut::Markdown(s) => crate::markdown::gist(s)
                .spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect(),
            ToolOut::Image(img) => crate::graphics::describe(img),
        })
        .unwrap_or_else(|| {
            if t.status == ToolStatus::Running {
                theme::ELLIPSIS.into()
            } else {
                String::new()
            }
        })
}

pub(crate) fn header(t: &Tool, width: usize) -> Line<'static> {
    header_with_summary(t, width, summary(t))
}

pub(crate) fn header_with_summary(t: &Tool, width: usize, sum: String) -> Line<'static> {
    let fixed = t.name.width() + 3; // "name ✓ "
    let sum_w = if sum.is_empty() { 0 } else { sum.width() + 2 };
    // Params get what's left after name/state/summary, but at least 12 cols when present.
    let params_room = width
        .saturating_sub(fixed + sum_w)
        .max(12.min(t.params.width()));
    let params = truncate(
        Line::from(Span::styled(t.params.clone(), theme::MUTED)),
        params_room,
    );
    // Keep tool details secondary to agent prose, but make the tool title easy to scan.
    // Status glyphs and failure summaries retain their semantic colors.
    let mut spans = vec![
        Span::styled(t.name.clone(), theme::TOOL_NAME),
        " ".into(),
        glyph(t.status),
        " ".into(),
    ];
    spans.extend(params.spans);
    if !sum.is_empty() {
        let s = if t.status == ToolStatus::Failed {
            theme::FAILURE
        } else {
            theme::MUTED
        };
        // Two spaces part the params from the summary (the glyph's space suffices alone).
        if !t.params.is_empty() {
            spans.push("  ".into());
        }
        spans.push(Span::styled(sum, s));
    }
    truncate(Line::from(spans), width)
}

fn cap(mut v: Vec<Row>, from_end: bool) -> Vec<Row> {
    if v.len() <= BODY_CAP {
        return v;
    }
    let hidden = v.len() - BODY_CAP;
    let note = Row::from(Line::from(Span::styled(
        format!(
            "{} {hidden} more rows (attach for full output)",
            theme::ELLIPSIS
        ),
        theme::MUTED,
    )));
    if from_end {
        v.drain(..hidden);
        v.insert(0, note);
    } else {
        v.truncate(BODY_CAP);
        if let Some(last) = v.last_mut() {
            last.copy.newline = true;
        }
        v.push(note);
    }
    v
}

/// An expanded tool body, drawing images (and Mermaid in prose) when `gfx` is given.
pub(crate) fn body_rows(t: &Tool, width: usize, mut gfx: Option<&mut Gfx<'_>>) -> Vec<Row> {
    let indent = content_indent(width);
    let w = width - indent;
    let cap = |v, end| {
        cap(v, end)
            .into_iter()
            .map(|mut row| {
                let clipped = row.line.width() > w;
                row.line = truncate(row.line, w);
                if clipped {
                    // Cap notices, unlike wrapped source rows, may still be too wide.
                    // Their invisible suffix must not leak into a drag copy.
                    row.copy = Row::from(row.line.clone()).copy;
                }
                row
            })
            .collect::<Vec<_>>()
    };
    let mut out = Vec::new();
    for o in &t.output {
        let lines = match o {
            ToolOut::Diff { path, old, new } => {
                crate::diff::diff_rows(&path.to_string_lossy(), old.as_deref(), new, w)
            }
            ToolOut::Terminal(text) => cap(
                text.lines()
                    .flat_map(|l| wrap_rows(Line::from(l.to_string()).style(theme::MUTED), w))
                    .collect(),
                true,
            ),
            ToolOut::Text(s) if t.kind == ToolKind::Read => cap(
                crate::markdown::code_rows(s, crate::highlight::lang_for_path(&t.params), w),
                false,
            ),
            ToolOut::Text(s) => cap(
                s.lines()
                    .flat_map(|l| wrap_rows(Line::from(l.to_string()).style(theme::MUTED), w))
                    .collect(),
                false,
            ),
            ToolOut::Markdown(m) => cap(
                crate::markdown::markdown_rows(m, w, gfx.as_deref_mut())
                    .into_iter()
                    .map(|l| {
                        let mut l = l;
                        if !crate::graphics::is_image_row(&l.line) {
                            let style = l.line.style.patch(theme::MUTED);
                            l.line = l.line.style(style);
                        }
                        l
                    })
                    .collect(),
                false,
            ),
            ToolOut::Image(img) => crate::graphics::lines(img, w, gfx.as_deref_mut()),
        };
        out.extend(lines.into_iter().map(|mut l| {
            l.indent(indent);
            l
        }));
    }
    out
}

/// A thinking block: collapsed, one compact first-words row; expanded, the full body.
pub(crate) fn thinking_rows(text: &str, width: usize, expanded: bool) -> Vec<Row> {
    let style = theme::THINKING;
    if expanded {
        // The whole body replaces the one-row gist, so its opening isn't
        // shown twice; its first row is the row to focus and click.
        let indent = content_indent(width);
        let body: Vec<Row> = crate::markdown::markdown_rows(text, width - indent, None)
            .into_iter()
            .map(|mut l| {
                l.line.style = l.line.style.patch(style);
                for span in &mut l.line.spans {
                    span.style = span.style.patch(style);
                }
                l.indent(indent);
                l
            })
            .collect();
        if !body.is_empty() {
            return body;
        }
    }
    let spans = crate::markdown::gist(text)
        .spans
        .into_iter()
        .map(|mut s| {
            s.style = s.style.patch(style);
            s
        })
        .collect::<Vec<_>>();
    // Style the line too, so a truncation ellipsis inherits the thinking treatment.
    let head = truncate(Line::from(spans), width).style(style);
    vec![Row::from(head)]
}

/// Mail (pushed results, agent messages, requests): collapsed, one
/// `sender · … — gist` row; expanded, every envelope's heading over its body.
/// Too narrow to show the body, it stays collapsed.
pub(crate) fn mail_lines(
    text: &str,
    width: usize,
    expanded: bool,
    gfx: Option<&mut Gfx<'_>>,
) -> Vec<Row> {
    if expanded && width > 2 {
        crate::markdown::markdown_rows(text, width, gfx)
    } else {
        vec![Row::from(truncate(crate::markdown::gist(text), width))]
    }
}

pub(crate) fn tool_rows(
    t: &Tool,
    width: usize,
    expanded: bool,
    gfx: Option<&mut Gfx<'_>>,
) -> Vec<Row> {
    let mut v = vec![Row::from(header(t, width))];
    if expanded {
        v.extend(body_rows(t, width, gfx));
    }
    v
}
