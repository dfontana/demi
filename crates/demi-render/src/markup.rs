//! Recover Markdown inside raw HTML blocks without interpreting HTML. Only parser-proven
//! HTML ranges are changed: code spans/fences and autolinks must remain literal/links.
use pulldown_cmark::{Event, Parser, Tag};
use std::fmt::Write as _;
use std::ops::Range;

/// `src` as Markdown that renders exactly as written: ASCII punctuation becomes numeric
/// entities. With `keep_entities` (the bridge's entity-escaped attribute values), complete
/// entities pass through for the Markdown parser to decode once.
fn literal(mut src: &str, keep_entities: bool) -> String {
    let mut out = String::new();
    while let Some(c) = src.chars().next() {
        if keep_entities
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
        write!(out, " · {}: {}", literal(key, true), literal(value, true)).unwrap();
    }
    out.push_str("\n\n");
    Some(out)
}

/// Source ranges of the raw HTML tokens the parser exposes: each HTML block's opening
/// token and each inline tag, scanned to the token's real end even across lines. Lines
/// inside an HTML block are left for a later pass, once its opener is no longer HTML.
fn tokens(src: &str) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    let mut block_start = false;
    for (event, range) in Parser::new_ext(src, super::markdown::parse_opts()).into_offset_iter() {
        let opener = match event {
            Event::Start(Tag::HtmlBlock) => {
                block_start = true;
                continue;
            }
            Event::Html(_) => std::mem::take(&mut block_start),
            Event::InlineHtml(_) => true,
            _ => false,
        };
        // A token spanning several events is edited once, as a whole.
        if opener && out.last().is_none_or(|t| range.start >= t.end) {
            out.push(range.start..range.start + token_end(&src[range.start..]));
        }
    }
    out
}

pub(crate) fn readable(src: &str) -> String {
    const CLOSE: &str = "</agent-result>";
    let mut src = src.to_owned();
    let mut results = 0usize;
    // Escaping a raw block's opening token lets the parser discover the Markdown/code it
    // treated as opaque HTML, so reparse before touching its body. Bound the passes for
    // deeply nested input; any HTML left is tui-markdown's literal fallback.
    for _ in 0..16 {
        let found = tokens(&src);
        if found.is_empty() {
            break;
        }
        let mut out = String::with_capacity(src.len());
        let mut last = 0;
        for range in found {
            let token = &src[range.clone()];
            // An envelope needs a closing tag the parser sees as a tag in the rest of the
            // text, not one inside a code example or comment.
            let header = result_header(token).filter(|_| {
                let rest = &src[range.end..];
                tokens(rest).into_iter().any(|t| &rest[t] == CLOSE)
            });
            out.push_str(&src[last..range.start]);
            if let Some(header) = header {
                results += 1;
                out.push_str(&header);
            } else if token == CLOSE && results > 0 {
                results -= 1;
                out.push_str("\n\n");
            } else {
                out.push_str(&literal(token, false));
            }
            last = range.end;
        }
        out.push_str(&src[last..]);
        src = out;
    }
    src
}
