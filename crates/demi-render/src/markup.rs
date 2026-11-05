//! Recover Markdown inside raw HTML blocks without interpreting HTML. Only parser-proven
//! HTML ranges are changed: code spans/fences and autolinks must remain literal/links.
use pulldown_cmark::{Event, Parser, Tag};
use std::fmt::Write as _;

fn literal(mut src: &str, entities: bool) -> String {
    let mut out = String::new();
    while let Some(c) = src.chars().next() {
        // Bridge attribute values are entity-escaped. Preserve a complete entity for
        // the Markdown parser to decode once; all other punctuation stays literal.
        if !entities
            && let Some((entity, rest)) = src.strip_prefix('&').and_then(|s| s.split_once(';'))
            && !entity.is_empty()
            && entity
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '#')
        {
            write!(out, "&{entity};").unwrap();
            src = rest;
            continue;
        }
        if c.is_ascii_punctuation() {
            write!(out, "&#{};", c as u32).unwrap();
        } else {
            out.push(c);
        }
        src = &src[c.len_utf8()..];
    }
    out
}

fn token_end(src: &str) -> usize {
    for (start, end) in [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>")] {
        if src.starts_with(start) {
            return src.find(end).map_or(src.len(), |i| i + end.len());
        }
    }
    let mut quote = None;
    for (i, c) in src.char_indices() {
        match (quote, c) {
            (Some(q), c) if q == c => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (None, '>') => return i + 1,
            _ => {}
        }
    }
    src.len()
}

// This is Demi's textual result envelope, not an HTML implementation. Accept the
// bridge's quoted attributes (including the legacy id/status/turn shape); keep every
// attribute, including unknown ones. A malformed envelope falls back to literal text.
fn result_header(token: &str) -> Option<String> {
    let mut src = token.strip_prefix("<agent-result")?.strip_suffix('>')?;
    if !src.starts_with(char::is_whitespace) {
        return None;
    }
    let mut attrs = Vec::new();
    while !src.trim().is_empty() {
        src = src.trim_start();
        let end = src.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))?;
        let key = &src[..end];
        if key.is_empty() || attrs.iter().any(|(k, _)| *k == key) {
            return None;
        }
        src = src[end..].trim_start().strip_prefix('=')?.trim_start();
        let quote = src.chars().next()?;
        if !matches!(quote, '\'' | '"') {
            return None;
        }
        src = &src[1..];
        let end = src.find(quote)?;
        attrs.push((key, &src[..end]));
        src = &src[end + 1..];
        if !src.is_empty() && !src.starts_with(char::is_whitespace) {
            return None;
        }
    }
    if !["id", "turn", "status"]
        .iter()
        .all(|key| attrs.iter().any(|(k, _)| k == key))
    {
        return None;
    }
    let mut out = String::from("\n\n**agent result**");
    for (key, value) in attrs {
        write!(out, " · {}: {}", literal(key, false), literal(value, false)).unwrap();
    }
    out.push_str("\n\n");
    Some(out)
}

pub(crate) fn readable(src: &str) -> String {
    let mut src = src.to_owned();
    let mut results = 0usize;
    // Escaping a raw block's opening token lets pulldown discover the Markdown/code
    // it previously treated as opaque HTML. Reparse before touching its body, never
    // blindly replace angle brackets throughout an HTML event. Bound work for deeply
    // nested/malformed input; any remaining HTML is tui-markdown's literal fallback.
    for _ in 0..16 {
        let mut first_html = false;
        let mut skip_until = 0;
        let mut edits = Vec::new();
        for (event, range) in
            Parser::new_ext(&src, super::markdown::parse_opts()).into_offset_iter()
        {
            // A token may span several parser events/lines. Once its full source extent
            // is scheduled for replacement, do not also edit any event inside it.
            if range.start < skip_until {
                continue;
            }
            let end = match event {
                Event::Start(Tag::HtmlBlock) => {
                    first_html = true;
                    continue;
                }
                Event::Html(_) if first_html => {
                    first_html = false;
                    range.start + token_end(&src[range.start..])
                }
                Event::InlineHtml(_) => range.start + token_end(&src[range.start..]),
                _ => continue,
            };
            let token = &src[range.start..end];
            let replacement = if let Some(header) =
                result_header(token).filter(|_| src[end..].contains("</agent-result>"))
            {
                results += 1;
                header
            } else if token == "</agent-result>" && results > 0 {
                results -= 1;
                "\n\n".into()
            } else {
                literal(token, true)
            };
            skip_until = end;
            edits.push((range.start..end, replacement));
        }
        if edits.is_empty() {
            break;
        }
        for (range, replacement) in edits.into_iter().rev() {
            src.replace_range(range, &replacement);
        }
    }
    src
}
