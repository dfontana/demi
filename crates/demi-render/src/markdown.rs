//! Assistant markdown: top-level fenced code blocks are split out (highlighted by two-face /
//! routed to merman); everything else goes through tui-markdown, then gets wrapped to width.
use crate::graphics::Gfx;
use crate::highlight::highlight;
use crate::selection::Row;
use crate::theme;
use crate::wrap::wrap_rows;
use pulldown_cmark::{CodeBlockKind, Event, Options as P, Parser, Tag, TagEnd};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::borrow::Cow;
use std::fmt::Write as _;
use tui_markdown::{Options, StyleSheet};

#[path = "markdown_selection.rs"]
mod selection;

fn inline_code_style(inherited: Style) -> Style {
    inherited.patch(theme::CODE)
}

#[derive(Clone)]
struct DemiStyle;
impl StyleSheet for DemiStyle {
    fn heading(&self, level: u8) -> Style {
        if level == 1 {
            theme::STRONG.underlined()
        } else {
            theme::STRONG
        }
    }
    fn heading_marker(&self, _: u8) -> &str {
        ""
    }
    fn code(&self) -> Style {
        inline_code_style(Style::default())
    }
    fn link(&self) -> Style {
        theme::LINK
    }
    fn blockquote(&self) -> Style {
        theme::MUTED
    }
    fn table_border(&self) -> Style {
        theme::TABLE_BORDER
    }
    fn table_header(&self) -> Style {
        theme::STRONG
    }
}

pub(crate) fn parse_opts() -> P {
    P::ENABLE_TABLES
        | P::ENABLE_STRIKETHROUGH
        | P::ENABLE_TASKLISTS
        | P::ENABLE_GFM
        | P::ENABLE_MATH
        | P::ENABLE_FOOTNOTES
        | P::ENABLE_DEFINITION_LIST
        | P::ENABLE_HEADING_ATTRIBUTES
}

enum Seg<'a> {
    Md(&'a str),
    Code {
        lang: String,
        body: String,
        /// The closing fence has arrived (a streaming block is still open).
        closed: bool,
    },
}

/// Whether a fenced block's source ends with its closing fence.
fn fence_closed(block: &str) -> bool {
    let mut lines = block.trim_end().lines();
    let Some(open) = lines.next().map(str::trim_start) else {
        return false;
    };
    let mark = open.chars().next().unwrap_or('`');
    let len = open.chars().take_while(|&c| c == mark).count();
    lines.next_back().is_some_and(|last| {
        let last = last.trim();
        last.len() >= len && last.chars().all(|c| c == mark)
    })
}

fn segments<'a>(src: &'a str, parser: Parser<'a>) -> Vec<Seg<'a>> {
    let mut segs = Vec::new();
    let (mut depth, mut last) = (0usize, 0usize);
    let mut code: Option<(String, String, usize, bool)> = None;
    for (ev, r) in parser.into_offset_iter() {
        match ev {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(lang))) if depth == 0 => {
                if r.start > last {
                    segs.push(Seg::Md(&src[last..r.start]));
                }
                code = Some((
                    lang.split_whitespace().next().unwrap_or("").to_string(),
                    String::new(),
                    r.end,
                    fence_closed(&src[r.clone()]),
                ));
                depth += 1;
            }
            Event::Text(t) if code.is_some() => code.as_mut().unwrap().1.push_str(&t),
            Event::End(TagEnd::CodeBlock) if depth == 1 && code.is_some() => {
                let (lang, body, end, closed) = code.take().unwrap();
                segs.push(Seg::Code { lang, body, closed });
                last = end;
                depth -= 1;
            }
            Event::Start(_) => depth += 1,
            Event::End(_) => depth -= 1,
            _ => {}
        }
    }
    if last < src.len() {
        segs.push(Seg::Md(&src[last..]));
    }
    segs
}

pub(crate) fn code_rows(body: &str, lang: &str, width: usize) -> Vec<Row> {
    // Code is hard-wrapped (no hanging indent) so copied text keeps its own indentation.
    highlight(body, lang)
        .into_iter()
        .flat_map(|spans| crate::wrap::wrap_rows_indent(Line::from(spans), width, Some(0)))
        .collect()
}

/// A diagram: an image when the terminal has kitty graphics and the block is
/// complete, else merman's ASCII, else a notice and the source.
fn mermaid(body: &str, width: usize, closed: bool, gfx: Option<&mut Gfx<'_>>) -> Vec<Row> {
    if let Some(gfx) = gfx
        && closed
        && let Ok(png) = crate::mermaid::raster(body)
    {
        return crate::graphics::place(png, width, gfx);
    }
    let r = crate::mermaid::render(body, width);
    match r {
        Ok(t) => t
            .lines()
            .map(|l| Row::from(Line::from(l.to_string())))
            .collect(),
        Err(e) => {
            let mut v = wrap_rows(
                Line::from(Span::styled(
                    format!("mermaid: {e}; showing source"),
                    theme::MUTED_ITALIC,
                )),
                width,
            );
            v.extend(code_rows(body, "mermaid", width));
            v
        }
    }
}

// tui-markdown 0.3.12 exposes only string input, not parser events/reference context.
// Serialize resolved definitions without their source containers. Labels from RefDefs already
// have normalized whitespace but retain escapes/entities: escaping them again changes lookup.
// Values, in contrast, are unescaped; protect delimiters, backslashes, entities and line breaks
// with numeric entities so reparsing recovers exactly the parser's destination and title.
fn reference_definitions(parser: &Parser<'_>) -> String {
    fn value(s: &str) -> String {
        let mut out = String::new();
        for c in s.chars() {
            if matches!(c, '&' | '\\' | '<' | '>' | '"') || c.is_ascii_whitespace() {
                write!(out, "&#{};", c as u32).unwrap();
            } else {
                out.push(c);
            }
        }
        out
    }
    let mut out = String::new();
    for (label, def) in parser.reference_definitions().iter() {
        write!(out, "[{label}]: <{}>", value(&def.dest)).unwrap();
        if let Some(title) = &def.title {
            write!(out, " \"{}\"", value(title)).unwrap();
        }
        out.push('\n');
    }
    out
}

/// Markdown as wrapped lines, drawing Mermaid as images when `gfx` is given.
/// Text consisting of Demi envelopes renders as a heading over each Markdown body.
pub(crate) fn markdown_rows(src: &str, width: usize, mut gfx: Option<&mut Gfx<'_>>) -> Vec<Row> {
    let Some(envelopes) = crate::markup::envelopes(src) else {
        return document(src, width, gfx);
    };
    let mut out = Vec::new();
    for e in envelopes {
        if !out.is_empty() {
            out.push(Row::from(Line::default()));
        }
        out.extend(wrap_rows(e.heading(true), width));
        out.extend(document(&e.markdown(), width, gfx.as_deref_mut()));
    }
    out
}

/// Markdown without interpreting a document-shaped envelope as attribution.
pub(crate) fn document(src: &str, width: usize, mut gfx: Option<&mut Gfx<'_>>) -> Vec<Row> {
    let readable = crate::markup::readable(src);
    let src = readable.as_str();
    let opts = Options::new(DemiStyle).table_width(width.min(u16::MAX as usize) as u16);
    // Read document-wide link definitions before consuming the same parser for segments.
    // Footnote numbering across fences is still a spike limitation.
    let parser = Parser::new_ext(src, parse_opts());
    let definitions = reference_definitions(&parser);
    let mut out: Vec<Row> = Vec::new();
    for seg in segments(src, parser) {
        let mut lines: Vec<Row> = match seg {
            Seg::Md(s) if s.trim().is_empty() => continue,
            Seg::Md(s) => {
                // Markdown resolves duplicate labels to their first definition in the document.
                let document = format!("{definitions}\n\n{s}");
                selection::rows(&document, width, &opts)
            }
            Seg::Code { lang, body, closed } if lang == "mermaid" => {
                mermaid(&body, width, closed, gfx.as_deref_mut())
            }
            Seg::Code { lang, body, .. } => code_rows(&body, &lang, width),
        };
        let leading = lines.iter().take_while(|l| l.line.width() == 0).count();
        lines.drain(..leading);
        while lines.last().is_some_and(|l| l.line.width() == 0) {
            lines.pop();
        }
        if !out.is_empty() && !lines.is_empty() {
            out.push(Row::from(Line::default()));
        }
        out.extend(lines);
    }
    out
}

fn bidi_control(ch: char) -> bool {
    matches!(ch as u32, 0x061c | 0x200e..=0x200f | 0x202a..=0x202e | 0x2066..=0x2069)
}

fn unsafe_inline(ch: char) -> bool {
    ch.is_control() || bidi_control(ch)
}

/// Preserve line structure/tabs while replacing untrusted controls before Markdown parsing.
fn safe_markdown_source(src: &str) -> Cow<'_, str> {
    let needs_escape = src.char_indices().any(|(index, ch)| match ch {
        '\n' | '\t' => false,
        '\r' => !src[index + ch.len_utf8()..].starts_with('\n'),
        ch => unsafe_inline(ch),
    });
    if !needs_escape {
        return Cow::Borrowed(src);
    }
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\n' | '\t' => out.push(ch),
            '\r' if chars.peek() == Some(&'\n') => out.push(ch),
            ch if unsafe_inline(ch) => write!(out, "\\u{{{:04x}}}", ch as u32).unwrap(),
            ch => out.push(ch),
        }
    }
    Cow::Owned(out)
}

/// Entity decoding happens inside the Markdown parser; escape any bidi/control character
/// that survived rendering and rewrap the changed physical row to the same display width.
fn safe_rendered_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    if !line
        .spans
        .iter()
        .any(|span| span.content.chars().any(unsafe_inline))
    {
        return vec![line];
    }
    let style = line.style;
    let spans: Vec<Span<'static>> = line
        .spans
        .iter()
        .map(|span| {
            let mut content = String::new();
            for ch in span.content.chars() {
                if unsafe_inline(ch) {
                    write!(content, "\\u{{{:04x}}}", ch as u32).unwrap();
                } else {
                    content.push(ch);
                }
            }
            Span::styled(content, span.style)
        })
        .collect();
    crate::wrap::wrap_line(Line::from(spans).style(style), width)
}

/// Render a Markdown document with the same styles and physical line wrapping as chat.
/// This display-only form deliberately does not project envelopes or place terminal
/// graphics, and returns no rows for empty or syntax-only documents.
pub fn render_document(src: &str, width: usize) -> Vec<Line<'static>> {
    let src = safe_markdown_source(src);
    document(&src, width, None)
        .into_iter()
        .flat_map(|row| safe_rendered_line(row.line, width))
        .collect()
}

/// A one-line summary of `src` for collapsed rows: the inline text of its first block
/// with text (a table's header row, a code block's first line), with emphasis styles.
/// Envelopes summarise as the first one's id-less heading and body. Unlike [`markdown_rows`]
/// it still parses the whole text but never lays it out or highlights it.
pub(crate) fn gist(src: &str) -> Line<'static> {
    let Some(envelopes) = crate::markup::envelopes(src) else {
        return document_gist(src);
    };
    envelope_gist(&envelopes, true)
}

/// A gist with or without the envelope's sender. The projected General layout
/// has a separate author label and never uses an envelope name for that label.
pub(crate) fn envelope_gist(
    envelopes: &[crate::markup::Envelope<'_>],
    include_sender: bool,
) -> Line<'static> {
    let first = &envelopes[0];
    let mut line = first.heading(false);
    if !include_sender {
        line.spans.drain(..2); // sender and separator
    }
    let body = match first.gist() {
        Some(g) if first.failed() => Line::from(Span::styled(g, theme::FAILURE)),
        Some(g) => Line::from(g),
        None => document_gist(first.body),
    };
    if !body.spans.is_empty() {
        line.spans.push(Span::styled(" — ", theme::MUTED));
        line.spans.extend(body.spans);
    }
    if envelopes.len() > 1 {
        line.spans.push(Span::styled(
            format!(" (+{} more)", envelopes.len() - 1),
            theme::MUTED,
        ));
    }
    line
}

pub(crate) fn document_gist(src: &str) -> Line<'static> {
    let src = crate::markup::readable(src);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut styles = vec![Style::new()];
    let mut in_code = false;
    for event in Parser::new_ext(&src, parse_opts()) {
        let style = *styles.last().unwrap();
        let text = match event {
            Event::Start(tag) => {
                in_code = matches!(tag, Tag::CodeBlock(_));
                styles.push(match tag {
                    Tag::Strong | Tag::Heading { .. } | Tag::TableHead => style.bold(),
                    Tag::Emphasis => style.italic(),
                    Tag::Strikethrough => style.crossed_out(),
                    _ => style,
                });
                continue;
            }
            Event::End(end) => {
                styles.pop();
                match end {
                    TagEnd::TableCell => " ".into(),
                    TagEnd::Emphasis
                    | TagEnd::Strong
                    | TagEnd::Strikethrough
                    | TagEnd::Superscript
                    | TagEnd::Subscript
                    | TagEnd::Link
                    | TagEnd::Image => continue,
                    _ if spans.is_empty() => continue,
                    _ => break, // the first block with text is the summary
                }
            }
            Event::Text(t) if in_code => match t.lines().find(|l| !l.trim().is_empty()) {
                Some(line) => {
                    spans.push(Span::styled(line.to_owned(), style));
                    break;
                }
                None => continue,
            },
            Event::Code(t) => {
                spans.push(Span::styled(t.into_string(), inline_code_style(style)));
                continue;
            }
            Event::TaskListMarker(done) => (if done { "[x] " } else { "[ ] " }).into(),
            Event::FootnoteReference(label) => format!("[^{label}]"),
            Event::SoftBreak | Event::HardBreak | Event::Rule => " ".into(),
            Event::Text(t)
            | Event::Html(t)
            | Event::InlineHtml(t)
            | Event::InlineMath(t)
            | Event::DisplayMath(t) => t.replace('\n', " "),
        };
        if spans.is_empty() {
            let text = text.trim_start();
            if !text.is_empty() {
                spans.push(Span::styled(text.to_owned(), style));
            }
        } else {
            spans.push(Span::styled(text, style));
        }
    }
    if let Some(last) = spans.last_mut() {
        last.content = last.content.trim_end().to_owned().into();
    }
    Line::from(spans)
}

#[cfg(test)]
#[path = "../tests/unit/reference_definitions.rs"]
mod tests;

#[cfg(test)]
mod updates_excerpt_tests {
    use super::render_document;
    use crate::theme;
    use ratatui::style::Modifier;
    use ratatui::text::Line;

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn styled(lines: &[Line<'_>], needle: &str, modifier: Modifier) -> bool {
        lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter(|span| span.style.add_modifier.contains(modifier))
            .map(|span| span.content.as_ref())
            .collect::<String>()
            .contains(needle)
    }

    #[test]
    fn excerpt_document_uses_chat_styles_code_tables_and_physical_wrapping() {
        let source = "# Reply\n\n**Ready**, *careful*, `inline` and [docs](https://example.test).\n\n| Key | Value |\n| --- | --- |\n| A | first |\n\n```rust\n    fn answer() {}\n\n    answer();\n```";
        let rows = render_document(source, 54);
        let rendered = text(&rows);

        assert!(rendered.contains("Reply"), "{rendered:?}");
        assert!(!rendered.contains("# Reply"), "{rendered:?}");
        assert!(
            rendered.contains("Key") && rendered.contains("first"),
            "{rendered:?}"
        );
        assert!(
            rendered.contains("┌") && rendered.contains("└"),
            "{rendered:?}"
        );
        assert!(rendered.contains("    fn answer() {}"), "{rendered:?}");
        assert!(
            rendered.contains("\n\n"),
            "code blank line was lost: {rendered:?}"
        );
        assert!(styled(&rows, "Ready", Modifier::BOLD), "{rows:?}");
        assert!(styled(&rows, "careful", Modifier::ITALIC), "{rows:?}");
        assert!(
            styled(&rows, "https://example.test", Modifier::UNDERLINED),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .flat_map(|line| &line.spans)
                .filter(|span| span.style.fg == theme::CODE.fg)
                .map(|span| span.content.as_ref())
                .collect::<String>()
                .contains("inline")
        );

        for width in [1, 12, 40, 54] {
            let rows = render_document(source, width);
            assert!(
                rows.iter().all(|line| line.width() <= width),
                "{width}: {rows:?}"
            );
        }
    }

    #[test]
    fn excerpt_document_safely_handles_untrusted_controls_and_hidden_syntax() {
        let source = "visible \u{1b}[31m ANSI \u{85} &#x1b;[32m &#x202e; &amp; text";
        let rows = render_document(source, 54);
        let rendered = text(&rows);
        assert!(
            rendered.contains("visible") && rendered.contains("text"),
            "{rendered:?}"
        );
        assert!(
            rendered.contains("\\u{001b}") && rendered.contains("\\u{0085}"),
            "{rendered:?}"
        );
        assert!(
            rendered.contains("\\u{202e}"),
            "entity bidi control was not escaped: {rendered:?}"
        );
        assert!(
            !rows
                .iter()
                .flat_map(|line| &line.spans)
                .flat_map(|span| span.content.chars())
                .any(|ch| ch.is_control() || super::bidi_control(ch)),
            "{rows:?}"
        );
        assert!(render_document("[unused]: https://example.test", 54).is_empty());
        assert!(render_document("   \n\n", 54).is_empty());
        let tabs = text(&render_document("```text\n\tindent\n```", 54));
        assert!(
            tabs.contains("    indent"),
            "safe tab indentation changed: {tabs:?}"
        );
        // Markdown decodes entities after source cleanup, including controls
        // other than bidi formatting. No decoded CSI/OSC can reach a terminal row.
        for width in [4, 40, 54] {
            let entities =
                render_document("before &#x1b;[32m &#x9d;52;c;invalid&#x07; after", width);
            let inline: String = entities
                .iter()
                .flat_map(|line| &line.spans)
                .flat_map(|span| span.content.chars())
                .collect();
            assert!(
                inline.contains("before") && inline.contains("after"),
                "{inline:?}"
            );
            assert!(!inline.chars().any(char::is_control), "{inline:?}");
        }
        let crlf = text(&render_document("first\r\nsecond", 54));
        assert!(
            crlf.contains("first second") && !crlf.contains("\\u{000d}"),
            "{crlf:?}"
        );
    }
}
