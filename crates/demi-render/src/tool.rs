//! Tool rows. Collapsed: exactly one row, `name <state> <params…>  <summary>`, truncated to
//! width (params shrink first). Expanded: the row plus a kind-specific body indented 2 columns.
use crate::graphics::Gfx;
use crate::model::{Tool, ToolKind, ToolOut, ToolStatus};
use crate::selection::Row;
use crate::wrap::{truncate, wrap_rows as wrap_line};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

const BODY_CAP: usize = 40; // full detail lives in the harness TUI (attach)
// Use the 256-color neutral gray ramp (#a8a8a8), not ANSI slot 7 (Color::Gray):
// themes can map that named slot to a chromatic foreground (e.g. Rosé Pine Dawn).
const THINKING_GRAY: Color = Color::Indexed(248);

fn glyph(s: ToolStatus) -> Span<'static> {
    match s {
        ToolStatus::Pending => "○".dim(),
        ToolStatus::Running => "◐".cyan().dim(),
        ToolStatus::Done => "✓".green().dim(),
        ToolStatus::Failed => "✗".red(),
        ToolStatus::Cancelled => "⊘".dim(),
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
                "…".into()
            } else {
                String::new()
            }
        })
}

pub fn header(t: &Tool, width: usize, focused: bool) -> Line<'static> {
    let sum = summary(t);
    let fixed = t.name.width() + 3; // "name ✓ "
    let sum_w = if sum.is_empty() { 0 } else { sum.width() + 2 };
    // Params get what's left after name/state/summary, but at least 12 cols when present.
    let params_room = width
        .saturating_sub(fixed + sum_w)
        .max(12.min(t.params.width()));
    let params = truncate(Line::from(t.params.clone().dim()), params_room);
    // Keep tool details secondary to agent prose, but make the tool title easy to scan.
    // Status glyphs and failure summaries retain their semantic colors.
    let mut spans = vec![
        Span::from(t.name.clone()).magenta().bold(),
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
        // Two spaces part the params from the summary (the glyph's space suffices alone).
        if !t.params.is_empty() {
            spans.push("  ".into());
        }
        spans.push(Span::styled(sum, s));
    }
    let mut l = truncate(Line::from(spans), width);
    if focused {
        l = l.style(Style::new().reversed());
    }
    l
}

fn cap(mut v: Vec<Row>, from_end: bool) -> Vec<Row> {
    if v.len() <= BODY_CAP {
        return v;
    }
    let hidden = v.len() - BODY_CAP;
    let note = Row::from(Line::from(
        format!("… {hidden} more rows (attach for full output)").dim(),
    ));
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

pub fn body(t: &Tool, width: usize) -> Vec<Line<'static>> {
    body_gfx(t, width, None)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

/// [`body`], drawing images (and Mermaid in prose) when `gfx` is given.
pub(crate) fn body_gfx(t: &Tool, width: usize, mut gfx: Option<&mut Gfx<'_>>) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    let indent = width.saturating_sub(1).min(2);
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
            ToolOut::Terminal { text, exit_code } => {
                let mut v: Vec<_> = text
                    .lines()
                    .flat_map(|l| wrap_line(Line::from(l.to_string()).dim(), w))
                    .collect();
                if let Some(c) = exit_code.filter(|c| *c != 0) {
                    v.push(Row::from(Line::from(format!("exit {c}").red())));
                }
                cap(v, true)
            }
            ToolOut::Text(s) if t.kind == ToolKind::Read => cap(
                crate::markdown::code_rows(s, crate::highlight::lang_for_path(&t.params), w),
                false,
            ),
            ToolOut::Text(s) => cap(
                s.lines()
                    .flat_map(|l| wrap_line(Line::from(l.to_string()).dim(), w))
                    .collect(),
                false,
            ),
            ToolOut::Markdown(m) => cap(
                crate::markdown::markdown_gfx(m, w, gfx.as_deref_mut())
                    .into_iter()
                    .map(|l| {
                        if crate::graphics::is_image_row(&l.line) {
                            return l;
                        }
                        let style = l.line.style.dim();
                        let mut l = l;
                        l.line = l.line.style(style);
                        l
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
    thinking_rows(text, redacted, width, expanded, focused)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

pub(crate) fn thinking_rows(
    text: &str,
    redacted: bool,
    width: usize,
    expanded: bool,
    focused: bool,
) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    let text = if redacted { "(redacted)" } else { text };
    let style = Style::new().dim().italic().fg(THINKING_GRAY);
    let spans = crate::markdown::gist(text)
        .spans
        .into_iter()
        .map(|mut s| {
            s.style = s.style.patch(style);
            s
        })
        .collect::<Vec<_>>();
    if expanded {
        // The whole body replaces the one-row gist, so its opening isn't
        // shown twice; its first row is the row to focus and click.
        let indent = width.saturating_sub(1).min(2);
        let mut body: Vec<Row> = crate::markdown::markdown_gfx(text, width - indent, None)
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
        if let Some(first) = body.first_mut() {
            if focused {
                first.line.style = first.line.style.reversed();
            }
            return body;
        }
    }
    // Style the line too, so a truncation ellipsis inherits the thinking treatment.
    let mut head = truncate(Line::from(spans), width).style(style);
    if focused {
        head.style = head.style.reversed();
    }
    vec![Row::from(head)]
}

/// Mail (pushed results, agent messages, requests): collapsed, one
/// `sender · … — gist` row; expanded, every envelope's heading over its body.
/// Too narrow to show the body, it stays collapsed.
pub(crate) fn mail_lines(
    text: &str,
    width: usize,
    expanded: bool,
    focused: bool,
    gfx: Option<&mut Gfx<'_>>,
) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    let mut v: Vec<Row> = if expanded && width > 2 {
        crate::markdown::markdown_gfx(text, width, gfx)
    } else {
        vec![Row::from(truncate(crate::markdown::gist(text), width))]
    };
    if focused && let Some(first) = v.first_mut() {
        first.line.style = first.line.style.reversed();
    }
    v
}

pub fn tool_lines(t: &Tool, width: usize, expanded: bool, focused: bool) -> Vec<Line<'static>> {
    tool_lines_gfx(t, width, expanded, focused, None)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

pub(crate) fn tool_lines_gfx(
    t: &Tool,
    width: usize,
    expanded: bool,
    focused: bool,
    gfx: Option<&mut Gfx<'_>>,
) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    let mut v = vec![Row::from(header(t, width, focused))];
    if expanded {
        v.extend(body_gfx(t, width, gfx));
    }
    v
}
