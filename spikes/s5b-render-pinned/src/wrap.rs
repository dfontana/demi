//! Styled, grapheme-aware greedy wrap. Returned lines are physical screen rows, never
//! implicitly wrapped again by ratatui. Oversized graphemes become `�` at width one.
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
fn units(line: &Line<'_>) -> Vec<(String, Style)> {
    let mut text = String::new();
    let mut styles = Vec::new();
    for sp in &line.spans {
        let start = text.len();
        for c in sp.content.chars() {
            match c {
                '\t' => text.push_str("    "),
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

pub fn wrap_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    wrap_line_indent(line, width, None)
}

pub fn wrap_line_indent(
    line: Line<'static>,
    width: usize,
    indent: Option<usize>,
) -> Vec<Line<'static>> {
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
    let flush = |out: &mut Vec<Line<'static>>, cur: &mut Vec<Span<'static>>| {
        out.push(Line::from(std::mem::take(cur)).style(line.style));
    };
    let glyphs = units(&line);
    let mut i = 0;
    while i < glyphs.len() {
        if glyphs[i].0 == "\n" {
            flush(&mut out, &mut cur);
            w = 0;
            continuation = false;
            i += 1;
            continue;
        }
        let space = glyphs[i].0 == " ";
        let end = (i + 1..glyphs.len())
            .find(|&j| (glyphs[j].0 == " ") != space || glyphs[j].0 == "\n")
            .unwrap_or(glyphs.len());
        let tw: usize = glyphs[i..end].iter().map(|(g, _)| g.width()).sum();
        if w + tw > width && w > indent && (space || tw <= width - indent) {
            flush(&mut out, &mut cur);
            w = 0;
            continuation = true;
            if space {
                i = end;
                continue;
            }
        }
        for (g, style) in &glyphs[i..end] {
            let g = if g.width() > width { "�" } else { g.as_str() };
            if w + g.width() > width {
                flush(&mut out, &mut cur);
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
            w += g.width();
        }
        i = end;
    }
    if !cur.is_empty() || out.is_empty() {
        flush(&mut out, &mut cur);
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
        spans.push(Span::raw("…"));
    }
    Line::from(spans).style(line.style)
}
