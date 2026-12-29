//! Styled, grapheme-aware greedy wrap. Returned lines are physical screen rows, never
//! implicitly wrapped again by ratatui. Oversized graphemes become `�` at width one.
use crate::selection::{CopyRow, Row};
use ratatui::buffer::CellWidth;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

fn hang(text: &str) -> usize {
    let rest = text.trim_start();
    let ws = text[..text.len() - rest.len()].width();
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    ws + if rest.starts_with("- ") || rest.starts_with("• ") || rest.starts_with("> ") {
        2
    } else if digits > 0 && rest[digits..].starts_with(". ") {
        digits + 2
    } else {
        0
    }
}

pub(crate) fn printable(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n'))
}

// Flatten before grapheme segmentation: a styled span boundary need not be a grapheme boundary.
fn flatten(line: &Line<'_>) -> (String, Vec<(usize, Style)>) {
    let mut text = String::new();
    let styles = line
        .spans
        .iter()
        .map(|span| {
            text.extend(printable(&span.content));
            (text.len(), span.style)
        })
        .collect();
    (text, styles)
}

// Display grapheme, style, and the corresponding source bytes (usually borrowed).
type Glyph<'a> = (&'a str, Style, Cow<'a, str>);

fn glyphs<'a>(text: &'a str, styles: &[(usize, Style)], soft_breaks: &[usize]) -> Vec<Glyph<'a>> {
    let mut out = Vec::new();
    let mut i = 0;
    for (offset, g) in text.grapheme_indices(true) {
        while offset >= styles[i].0 {
            i += 1;
        }
        let style = styles[i].1;
        if g == "\t" {
            // A tab displays as four spaces but remains one source character.
            out.push((" ", style, Cow::Borrowed("\t")));
            out.extend(std::iter::repeat_n((" ", style, Cow::Borrowed("")), 3));
        } else {
            let source = match g.strip_prefix(' ') {
                Some(rest) if soft_breaks.binary_search(&offset).is_ok() => {
                    Cow::Owned(format!("\n{rest}"))
                }
                _ => Cow::Borrowed(g),
            };
            out.push((g, style, source));
        }
    }
    out
}

/// Wrap literal transcript text, preserving copy and web-link ranges.
pub fn wrap_rows(line: Line<'_>, width: usize) -> Vec<Row> {
    wrap_rows_indent(line, width, None)
}

/// Wrap literal text with the source-cell mapping needed for mouse selection.
pub fn wrap_selectable(
    line: Line<'static>,
    width: usize,
) -> impl Iterator<Item = (Line<'static>, CopyRow)> {
    wrap_rows(line, width)
        .into_iter()
        .map(|row| (row.line, row.copy))
}

/// Use Paragraph's exact cell metric for a literal, selectable reader.
pub fn wrap_selectable_cells(
    line: Line<'static>,
    width: usize,
) -> impl Iterator<Item = (Line<'static>, CopyRow)> {
    wrap_measured(line, width, None, &[], None, |g| {
        usize::from(g.cell_width())
    })
    .into_iter()
    .map(|row| (row.line, row.copy))
}

pub fn wrap_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    wrap_line_indent(line, width, None)
}

pub fn wrap_line_indent(
    line: Line<'static>,
    width: usize,
    indent: Option<usize>,
) -> Vec<Line<'static>> {
    wrap_rows_indent(line, width, indent)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

pub(crate) fn wrap_rows_indent(line: Line<'_>, width: usize, indent: Option<usize>) -> Vec<Row> {
    wrap_measured(line, width, indent, &[], None, UnicodeWidthStr::width)
}

/// Markdown's parser soft breaks display as spaces but retain source newlines.
pub(crate) fn wrap_rows_soft(
    line: Line<'_>,
    width: usize,
    soft_breaks: &[usize],
    labels: &mut crate::links::Labels<'_>,
) -> Vec<Row> {
    wrap_measured(
        line,
        width,
        None,
        soft_breaks,
        Some(labels),
        UnicodeWidthStr::width,
    )
}

fn wrap_measured(
    line: Line<'_>,
    width: usize,
    indent: Option<usize>,
    soft_breaks: &[usize],
    labels: Option<&mut crate::links::Labels<'_>>,
    measure: impl Fn(&str) -> usize,
) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    let indent = indent
        .unwrap_or_else(|| {
            let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
            hang(&text)
        })
        .min(width / 2)
        .min(width.saturating_sub(2));
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut w = 0;
    let mut continuation = false;
    let mut copy = CopyRow::default();
    let flush = |out: &mut Vec<Row>, cur: &mut Vec<Span<'static>>, copy: &mut CopyRow, newline| {
        copy.newline = newline;
        out.push(Row {
            line: Line::from(std::mem::take(cur)).style(line.style),
            copy: std::mem::take(copy),
            links: Vec::new(),
        });
    };
    let (text, styles) = flatten(&line);
    let mut targets = crate::links::Targets::default();
    targets.extend(&line.spans, &text, 0, labels);
    let glyphs = glyphs(&text, &styles, soft_breaks);
    let mut i = 0;
    while i < glyphs.len() {
        if glyphs[i].0 == "\n" {
            flush(&mut out, &mut cur, &mut copy, true);
            w = 0;
            continuation = false;
            i += 1;
            continue;
        }
        let space = glyphs[i].0 == " ";
        let end = (i + 1..glyphs.len())
            .find(|&j| (glyphs[j].0 == " ") != space || glyphs[j].0 == "\n")
            .unwrap_or(glyphs.len());
        let tw: usize = glyphs[i..end].iter().map(|(g, _, _)| measure(g)).sum();
        if w + tw > width && w > indent && (space || tw <= width - indent) {
            if space {
                // The whitespace is visually elided at a wrap, not deleted from the source.
                for (_, _, source) in &glyphs[i..end] {
                    copy.text.push_str(source);
                }
            }
            flush(&mut out, &mut cur, &mut copy, false);
            w = 0;
            continuation = true;
            if space {
                i = end;
                continue;
            }
        }
        for &(g, style, ref source) in &glyphs[i..end] {
            let cells = measure(g);
            let (g, cells) = if cells > width {
                ("�", 1)
            } else {
                (g, cells)
            };
            if w + cells > width {
                flush(&mut out, &mut cur, &mut copy, false);
                w = 0;
                continuation = true;
            }
            // Delay indent until content arrives; an Indic conjunct can exceed two cells.
            // Prefer a smaller hanging indent to splitting/replacing a grapheme that fits.
            if continuation {
                w = indent.min(width - cells);
                if w > 0 {
                    cur.push(Span::raw(" ".repeat(w)));
                }
                continuation = false;
            }
            cur.push(Span::styled(g.to_owned(), style));
            copy.push(source, w, cells);
            w += cells;
        }
        i = end;
    }
    if !cur.is_empty() || out.is_empty() {
        flush(&mut out, &mut cur, &mut copy, true);
    }
    // Byte offsets follow the logical source, including whitespace hidden
    // at a soft wrap, repeated tab bytes, and explicit line boundaries.
    let mut offset = 0usize;
    for row in &mut out {
        let start = offset.saturating_sub(row.copy.overlap);
        row.links = targets.project(&row.copy.cells, start, &row.line, width, &measure);
        offset = start + row.copy.text.len() + usize::from(row.copy.newline);
    }
    // The final physical row ends the logical input even if trailing spaces were elided.
    if let Some(last) = out.last_mut() {
        last.copy.newline = true;
    }
    out
}

/// Cut to `width` cells without splitting a grapheme; append an ellipsis if anything was dropped.
pub fn truncate(line: Line<'static>, width: usize) -> Line<'static> {
    truncate_measured(line, width, UnicodeWidthStr::width).0
}

/// Match Paragraph's cell widths for both the cut and the final hit area.
pub fn truncate_cells(line: Line<'static>, width: usize) -> (Line<'static>, usize, bool) {
    truncate_measured(line, width, |g| usize::from(g.cell_width()))
}

fn truncate_measured(
    line: Line<'static>,
    width: usize,
    measure: impl Fn(&str) -> usize,
) -> (Line<'static>, usize, bool) {
    if width == 0 {
        return (
            Line::default(),
            0,
            line.spans.iter().any(|s| !s.content.is_empty()),
        );
    }
    let (text, styles) = flatten(&line);
    let glyphs = glyphs(&text, &styles, &[]);
    let first = glyphs
        .split(|(g, ..)| *g == "\n")
        .next()
        .unwrap_or_default();
    let clipped = first.len() != glyphs.len()
        || first.iter().map(|(g, ..)| measure(g)).sum::<usize>() > width;
    let limit = width.saturating_sub(usize::from(clipped));
    let mut used = 0;
    let mut spans = Vec::new();
    for &(g, style, _) in first {
        let cells = measure(g);
        if used + cells > limit {
            break;
        }
        used += cells;
        spans.push(Span::styled(g.to_owned(), style));
    }
    if clipped {
        spans.push(Span::raw(crate::theme::ELLIPSIS));
    }
    (
        Line::from(spans).style(line.style),
        used + usize::from(clipped),
        clipped,
    )
}
