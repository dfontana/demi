//! Styled, grapheme-aware greedy wrap. Returned lines are physical screen rows, never
//! implicitly wrapped again by ratatui. Oversized graphemes become `�` at width one.
use crate::selection::{CopyRow, Row};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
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

// Flatten before grapheme segmentation: a styled span boundary need not be a grapheme boundary.
fn source_units(line: &Line<'_>) -> Vec<(String, Style)> {
    let mut text = String::new();
    let mut styles = Vec::new();
    for sp in &line.spans {
        let start = text.len();
        for c in sp.content.chars() {
            match c {
                '\t' => text.push('\t'),
                '\n' => text.push('\n'),
                c if c.is_control() => {}
                c => text.push(c),
            }
        }
        styles.push((start, text.len(), sp.style));
    }
    let mut i = 0;
    text.grapheme_indices(true)
        .map(|(offset, g)| {
            while i + 1 < styles.len() && offset >= styles[i].1 {
                i += 1;
            }
            (g.to_owned(), styles[i].2)
        })
        .collect()
}

fn units(line: &Line<'_>) -> Vec<(String, Style)> {
    source_units(line)
        .into_iter()
        .flat_map(|(g, style)| {
            if g == "\t" {
                vec![(" ".to_owned(), style); 4]
            } else {
                vec![(g, style)]
            }
        })
        .collect()
}

pub(crate) fn wrap_rows(line: Line<'static>, width: usize) -> Vec<Row> {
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

pub(crate) fn wrap_rows_indent(
    line: Line<'static>,
    width: usize,
    indent: Option<usize>,
) -> Vec<Row> {
    wrap_rows_soft(line, width, indent, &[])
}

/// Markdown's parser soft breaks display as spaces but retain source newlines.
pub(crate) fn wrap_rows_soft(
    line: Line<'static>,
    width: usize,
    indent: Option<usize>,
    soft_breaks: &[usize],
) -> Vec<Row> {
    if width == 0 {
        return Vec::new();
    }
    let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
    let indent = indent
        .unwrap_or_else(|| hang(&text))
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
        });
    };
    // A tab displays as four spaces but remains one source character.
    let mut offset = 0;
    let glyphs: Vec<_> = source_units(&line)
        .into_iter()
        .flat_map(|(g, style)| {
            let source = if soft_breaks.binary_search(&offset).is_ok() && g.starts_with(' ') {
                format!("\n{}", &g[1..])
            } else {
                g.clone()
            };
            offset += g.len();
            if g == "\t" {
                vec![
                    (" ".to_owned(), style, "\t".to_owned()),
                    (" ".to_owned(), style, String::new()),
                    (" ".to_owned(), style, String::new()),
                    (" ".to_owned(), style, String::new()),
                ]
            } else {
                vec![(g, style, source)]
            }
        })
        .collect();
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
        let tw: usize = glyphs[i..end].iter().map(|(g, _, _)| g.width()).sum();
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
        for (g, style, source) in &glyphs[i..end] {
            let g = if g.width() > width { "�" } else { g.as_str() };
            if w + g.width() > width {
                flush(&mut out, &mut cur, &mut copy, false);
                w = 0;
                continuation = true;
            }
            // Delay indent until content arrives; an Indic conjunct can exceed two cells.
            // Prefer a smaller hanging indent to splitting/replacing a grapheme that fits.
            if continuation {
                w = indent.min(width - g.width());
                if w > 0 {
                    cur.push(Span::raw(" ".repeat(w)));
                }
                continuation = false;
            }
            cur.push(Span::styled(g.to_owned(), *style));
            copy.push(source, w, g.width());
            w += g.width();
        }
        i = end;
    }
    if !cur.is_empty() || out.is_empty() {
        flush(&mut out, &mut cur, &mut copy, true);
    }
    // The final physical row ends the logical input even if trailing spaces were elided.
    if let Some(last) = out.last_mut() {
        last.copy.newline = true;
    }
    out
}

/// Cut to `width` cells without splitting a grapheme; append an ellipsis if anything was dropped.
pub fn truncate(line: Line<'static>, width: usize) -> Line<'static> {
    if width == 0 {
        return Line::default();
    }
    let glyphs = units(&line);
    let total: usize = glyphs.iter().map(|(g, _)| g.width()).sum();
    let clipped = total > width || glyphs.iter().any(|(g, _)| g == "\n");
    let limit = width.saturating_sub(usize::from(clipped));
    let mut used = 0;
    let mut spans = Vec::new();
    for (g, style) in glyphs {
        if g == "\n" || used + g.width() > limit {
            break;
        }
        used += g.width();
        spans.push(Span::styled(g, style));
    }
    if clipped {
        spans.push(Span::raw(crate::theme::ELLIPSIS));
    }
    Line::from(spans).style(line.style)
}
