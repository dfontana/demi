//! Tool rows. Collapsed: exactly one row, `name <state> <params…>  <summary>`, truncated to
//! width (params shrink first). Expanded: the row plus a kind-specific body indented 2 columns.
use crate::graphics::Gfx;
use crate::model::{Tool, ToolKind, ToolOut, ToolStatus};
use crate::selection::Row;
use crate::theme;
use crate::wrap::{truncate, wrap_rows as wrap_line};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

pub(crate) const BLOCK_INDENT: usize = 2;
const BODY_CAP: usize = 40; // full detail lives in the harness TUI (attach)

fn content_indent(width: usize) -> usize {
    width.saturating_sub(1).min(BLOCK_INDENT)
}

fn glyph(s: ToolStatus) -> Span<'static> {
    match s {
        ToolStatus::Pending => Span::styled(theme::TOOL_PENDING_GLYPH, theme::MUTED),
        ToolStatus::Running => Span::styled(
            theme::TOOL_RUNNING_GLYPH,
            theme::RUNNING.patch(theme::MUTED),
        ),
        ToolStatus::Done => Span::styled("✓", theme::OK.patch(theme::MUTED)),
        ToolStatus::Failed => Span::styled("✗", theme::FAILURE),
    }
}

pub fn summary(t: &Tool) -> String {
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

pub fn header(t: &Tool, width: usize) -> Line<'static> {
    let sum = summary(t);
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

struct BodyRow {
    row: Row,
    /// The first row from `wrap_line` has no synthesized continuation indentation.
    fitted: bool,
}

impl BodyRow {
    fn fitted(row: Row) -> Self {
        Self { row, fitted: true }
    }

    fn needs_truncation(row: Row) -> Self {
        Self { row, fitted: false }
    }
}

/// Wrap a source line while marking only its first physical row as safe to skip truncation.
/// Later rows have synthetic continuation indentation that can resegment with following marks.
fn wrapped_body_rows(line: Line<'static>, width: usize) -> impl Iterator<Item = BodyRow> {
    let mut rows = wrap_line(line, width).into_iter();
    let first = rows.next().map(BodyRow::fitted);
    first.into_iter().chain(rows.map(BodyRow::needs_truncation))
}

fn cap(mut v: Vec<BodyRow>, from_end: bool) -> Vec<BodyRow> {
    if v.len() <= BODY_CAP {
        return v;
    }
    let hidden = v.len() - BODY_CAP;
    let note = BodyRow::needs_truncation(Row::from(Line::from(Span::styled(
        format!(
            "{} {hidden} more rows (attach for full output)",
            theme::ELLIPSIS
        ),
        theme::MUTED,
    ))));
    if from_end {
        v.drain(..hidden);
        v.insert(0, note);
    } else {
        v.truncate(BODY_CAP);
        if let Some(last) = v.last_mut() {
            last.row.copy.newline = true;
        }
        v.push(note);
    }
    v
}

/// An expanded tool body, drawing images (and Mermaid in prose) when `gfx` is given.
pub(crate) fn body_gfx(t: &Tool, width: usize, mut gfx: Option<&mut Gfx<'_>>) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    let indent = width.saturating_sub(1).min(2);
    let w = width - indent;
    // Only the first row from `wrap_line` is marked fitted: continuation rows can resegment
    // synthetic indentation with following marks. Do not infer fit from `Line::width()`: it sums
    // spans while `truncate` segments flattened graphemes. Capping remains first; notices, exit
    // codes, and all other output sources retain the historical flatten-and-truncate path.
    let cap_and_truncate = |v: Vec<BodyRow>, end| {
        cap(v, end)
            .into_iter()
            .map(|body| {
                let mut row = body.row;
                if !body.fitted {
                    let clipped = row.line.width() > w;
                    row.line = truncate(row.line, w);
                    if clipped {
                        row.copy = Row::from(row.line.clone()).copy;
                    }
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
            ToolOut::Terminal { text, exit_code } => {
                let mut v: Vec<_> = text
                    .lines()
                    .flat_map(|l| {
                        wrapped_body_rows(Line::from(l.to_string()).style(theme::MUTED), w)
                    })
                    .collect();
                if let Some(c) = exit_code.filter(|c| *c != 0) {
                    v.push(BodyRow::needs_truncation(Row::from(Line::from(
                        Span::styled(format!("exit {c}"), theme::FAILURE),
                    ))));
                }
                cap_and_truncate(v, true)
            }
            ToolOut::Text(s) if t.kind == ToolKind::Read => cap_and_truncate(
                crate::markdown::code_rows(s, crate::highlight::lang_for_path(&t.params), w)
                    .into_iter()
                    .map(BodyRow::needs_truncation)
                    .collect(),
                false,
            ),
            ToolOut::Text(s) => cap_and_truncate(
                s.lines()
                    .flat_map(|l| {
                        wrapped_body_rows(Line::from(l.to_string()).style(theme::MUTED), w)
                    })
                    .collect(),
                false,
            ),
            ToolOut::Markdown(m) => cap_and_truncate(
                crate::markdown::markdown_gfx(m, w, gfx.as_deref_mut())
                    .into_iter()
                    .map(|l| {
                        let mut l = l;
                        if !crate::graphics::is_image_row(&l.line) {
                            let style = l.line.style.patch(theme::MUTED);
                            l.line = l.line.style(style);
                        }
                        BodyRow::needs_truncation(l)
                    })
                    .collect(),
                false,
            ),
            ToolOut::Image(img) => crate::graphics::lines(img, w, gfx.as_deref_mut())
                .into_iter()
                .map(Row::image)
                .collect(),
        };
        out.extend(lines.into_iter().map(|mut l| {
            l.indent(indent);
            l
        }));
    }
    out
}

/// A thinking block: collapsed, one compact first-words row; expanded, the full body.
pub fn thinking_lines(text: &str, width: usize, expanded: bool) -> Vec<Line<'static>> {
    if width == 0 {
        return Vec::new();
    }
    thinking_rows(text, width, expanded)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

pub(crate) fn thinking_rows(text: &str, width: usize, expanded: bool) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    let style = theme::THINKING;
    if expanded {
        // The whole body replaces the one-row gist, so its opening isn't
        // shown twice; its first row is the row to focus and click.
        let indent = content_indent(width);
        let body: Vec<Row> = crate::markdown::markdown_gfx(text, width - indent, None)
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
    if width == 0 {
        return Vec::new();
    }
    let v: Vec<Row> = if expanded && width > 2 {
        crate::markdown::markdown_gfx(text, width, gfx)
    } else {
        vec![Row::from(truncate(crate::markdown::gist(text), width))]
    };
    v
}

pub(crate) fn tool_lines_gfx(
    t: &Tool,
    width: usize,
    expanded: bool,
    gfx: Option<&mut Gfx<'_>>,
) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    let mut v = vec![Row::from(header(t, width))];
    if expanded {
        v.extend(body_gfx(t, width, gfx));
    }
    v
}
