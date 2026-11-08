//! Demi's textual envelopes (`<agent-result>`, `<agent-message>`) and raw HTML in
//! Markdown. Envelopes become headings over Markdown bodies; other HTML is shown as
//! inert text with the Markdown inside it recovered. Only parser-proven HTML ranges are
//! changed: code spans/fences and autolinks stay literal/links.
use crate::theme;
use pulldown_cmark::{Event, Parser, Tag};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::fmt::Write as _;
use std::ops::Range;

/// `src` as Markdown that renders exactly as written: ASCII punctuation becomes numeric
/// entities.
fn literal(src: &str) -> String {
    let mut out = String::new();
    for c in src.chars() {
        if c.is_ascii_punctuation() {
            write!(out, "&#{};", c as u32).unwrap();
        } else {
            out.push(c);
        }
    }
    out
}

/// Where a raw HTML token ends: its closing `>` outside quotes (or a comment, CDATA or
/// processing instruction's terminator), never past a blank line, so an unclosed quote
/// cannot swallow the rest of the text.
fn token_end(src: &str) -> usize {
    let mut limit = 0;
    for line in src.split_inclusive('\n') {
        if limit > 0 && line.trim().is_empty() {
            break;
        }
        limit += line.len();
    }
    let src = &src[..limit];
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    /// `<agent-result id name turn status>`: a worker's settled turn (DESIGN §5).
    Result,
    /// `<agent-message from id>`: text another agent sent.
    Message,
    /// `<agent-request id agent>`: a descendant's question, as JSON and an answer hint.
    Request,
}

impl Kind {
    fn tag(self) -> &'static str {
        match self {
            Kind::Result => "agent-result",
            Kind::Message => "agent-message",
            Kind::Request => "agent-request",
        }
    }
    fn required(self) -> &'static [&'static str] {
        match self {
            Kind::Result => &["id", "turn", "status"],
            Kind::Message => &["from", "id"],
            Kind::Request => &["id", "agent"],
        }
    }
}

/// One of Demi's textual envelopes: the attributes (unescaped) and the Markdown body.
pub(crate) struct Envelope<'a> {
    pub kind: Kind,
    pub attrs: Vec<(&'a str, String)>,
    pub body: &'a str,
}

impl Envelope<'_> {
    fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Whether a result reports a turn that didn't finish (`error`, `rate_limited`, …).
    pub fn failed(&self) -> bool {
        self.kind == Kind::Result && self.attr("status") != Some("done")
    }

    /// `name · status · turn N`, `from · message` or `agent · question`; extra attributes
    /// follow, then the id (only `with_id`: a collapsed row has no room for a ULID). A
    /// failed result's status is red, as a failed tool's summary is.
    pub fn heading(&self, with_id: bool) -> Line<'static> {
        let id = self.attr("id").unwrap_or_default();
        let mut spans = Vec::new();
        let who = match self.kind {
            Kind::Result => {
                let status = self.attr("status").unwrap_or_default().to_owned();
                spans.push(Span::styled(theme::MIDDLE_DOT_SEPARATOR, theme::MUTED));
                spans.push(Span::styled(
                    status,
                    if self.failed() {
                        theme::FAILURE
                    } else {
                        theme::MUTED
                    },
                ));
                spans.push(Span::styled(theme::MIDDLE_DOT_SEPARATOR, theme::MUTED));
                spans.push(Span::styled(
                    format!("turn {}", self.attr("turn").unwrap_or_default()),
                    theme::MUTED,
                ));
                self.attr("name").unwrap_or(id)
            }
            Kind::Message => {
                spans.push(Span::styled(theme::MIDDLE_DOT_SEPARATOR, theme::MUTED));
                spans.push(Span::styled("message", theme::MUTED));
                self.attr("from").unwrap_or_default()
            }
            Kind::Request => {
                spans.push(Span::styled(theme::MIDDLE_DOT_SEPARATOR, theme::MUTED));
                spans.push(Span::styled("question", theme::MUTED));
                self.attr("agent").unwrap_or_default()
            }
        };
        let mut rest = String::new();
        for (key, value) in &self.attrs {
            if !matches!(*key, "id" | "name" | "from" | "agent" | "status" | "turn") {
                write!(rest, "{}{key}: {value}", theme::MIDDLE_DOT_SEPARATOR).unwrap();
            }
        }
        if with_id && who != id {
            write!(rest, "{}{id}", theme::MIDDLE_DOT_SEPARATOR).unwrap();
        }
        spans.insert(
            0,
            Span::styled(who.to_owned(), Style::new().add_modifier(Modifier::BOLD)),
        );
        if !rest.is_empty() {
            spans.push(Span::styled(rest, theme::MUTED));
        }
        Line::from(spans)
    }

    /// The body as Markdown: a request's JSON as a code block over its answer hint.
    pub fn markdown(&self) -> std::borrow::Cow<'_, str> {
        match self.kind {
            Kind::Request => {
                let (json, hint) = self.body.rsplit_once('\n').unwrap_or((self.body, ""));
                format!("```json\n{json}\n```\n\n{}", literal(hint)).into()
            }
            _ => self.body.into(),
        }
    }

    /// What a collapsed row shows of the body: a request's question, a failed result's
    /// `error:` line; `None` for the body's first block.
    pub fn gist(&self) -> Option<String> {
        match self.kind {
            Kind::Request => {
                let (json, _) = self.body.rsplit_once('\n').unwrap_or((self.body, ""));
                let value: serde_json::Value = serde_json::from_str(json).ok()?;
                ["message", "title", "question"]
                    .iter()
                    .find_map(|key| find_str(&value, key))
                    .map(|s| s.lines().next().unwrap_or_default().to_owned())
            }
            Kind::Result if self.failed() => self
                .body
                .lines()
                .rev()
                .find(|l| l.starts_with("error: "))
                .map(str::to_owned),
            _ => None,
        }
    }
}

/// The first string under `key`, searched depth-first.
fn find_str<'v>(value: &'v serde_json::Value, key: &str) -> Option<&'v str> {
    match value {
        serde_json::Value::Object(map) => map
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| map.values().find_map(|v| find_str(v, key))),
        serde_json::Value::Array(items) => items.iter().find_map(|v| find_str(v, key)),
        _ => None,
    }
}

/// The bridge's attribute escaping (`&amp; &quot; &lt; &gt;`), plus numeric entities.
fn unescape(mut src: &str) -> String {
    let mut out = String::new();
    while let Some(i) = src.find('&') {
        out.push_str(&src[..i]);
        src = &src[i..];
        let decoded = src.split_once(';').and_then(|(entity, rest)| {
            let c = match &entity[1..] {
                "amp" => '&',
                "quot" => '"',
                "lt" => '<',
                "gt" => '>',
                "apos" => '\'',
                n => char::from_u32(match n.strip_prefix("#x").or(n.strip_prefix("#X")) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => n.strip_prefix('#')?.parse().ok()?,
                })?,
            };
            Some((c, rest))
        });
        match decoded {
            Some((c, rest)) => {
                out.push(c);
                src = rest;
            }
            None => {
                out.push('&');
                src = &src[1..];
            }
        }
    }
    out.push_str(src);
    out
}

/// An envelope's opening tag: Demi's own format, not an HTML implementation. Quoted
/// attributes only, no duplicates, the kind's required attributes present.
fn opener(token: &str) -> Option<(Kind, Vec<(&str, String)>)> {
    let src = token.strip_prefix('<')?.strip_suffix('>')?;
    let kind = [Kind::Result, Kind::Message, Kind::Request]
        .into_iter()
        .find(|k| {
            src.strip_prefix(k.tag())
                .is_some_and(|s| s.starts_with(char::is_whitespace))
        })?;
    let mut src = &src[kind.tag().len()..];
    let mut attrs: Vec<(&str, String)> = Vec::new();
    while !src.trim().is_empty() {
        src = src.trim_start();
        let end = src.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))?;
        let key = &src[..end];
        if key.is_empty() || attrs.iter().any(|(k, _)| *k == key) {
            return None;
        }
        src = src[end..].trim_start().strip_prefix('=')?.trim_start();
        let quote = src.chars().next().filter(|q| matches!(q, '\'' | '"'))?;
        src = &src[1..];
        let end = src.find(quote)?;
        attrs.push((key, unescape(&src[..end])));
        src = &src[end + 1..];
        if !src.is_empty() && !src.starts_with(char::is_whitespace) {
            return None;
        }
    }
    kind.required()
        .iter()
        .all(|key| attrs.iter().any(|(k, _)| k == key))
        .then_some((kind, attrs))
}

/// Whether `close`, on the line after `body`, is a tag to the Markdown parser rather
/// than text inside the body's code or comment.
fn closes(body: &str, close: &str) -> bool {
    let src = format!("{body}\n{close}");
    let at = body.len() + 1;
    Parser::new_ext(&src, super::markdown::parse_opts())
        .into_offset_iter()
        .any(|(event, range)| {
            range.start == at
                && matches!(event, Event::Start(Tag::HtmlBlock) | Event::InlineHtml(_))
        })
}

/// `src` as Demi envelopes, when it consists only of them: each opening tag on its own
/// line(s), the body, then the closing tag alone on a line, as demid and the bridge
/// write them (results joined by a newline). Anything else is `None` and renders as
/// ordinary Markdown, with any tags literal. Each body is parsed once per candidate
/// closing line, so this is linear in practice.
pub(crate) fn envelopes(src: &str) -> Option<Vec<Envelope<'_>>> {
    let mut out = Vec::new();
    let mut rest = src.trim_start();
    while !rest.is_empty() {
        let open = token_end(rest);
        let (kind, attrs) = opener(&rest[..open])?;
        let close = format!("</{}>", kind.tag());
        let after = &rest[open..];
        if !after.starts_with('\n') {
            return None;
        }
        let needle = format!("\n{close}");
        let (body, tail) = after.match_indices(&needle).find_map(|(at, _)| {
            let body = &after[1..at.max(1)];
            let tail = &after[at + needle.len()..];
            ((tail.is_empty() || tail.starts_with('\n')) && closes(body, &close))
                .then_some((body, tail))
        })?;
        out.push(Envelope { kind, attrs, body });
        rest = tail.trim_start();
    }
    (!out.is_empty()).then_some(out)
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

/// `src` with raw HTML made visible, inert text, while Markdown inside HTML blocks still
/// renders. Escaping a block's opening token lets the parser discover the Markdown/code
/// it treated as opaque HTML, so reparse before touching its body. Bound the passes for
/// deeply nested input; any HTML left is tui-markdown's literal fallback.
pub(crate) fn readable(src: &str) -> String {
    let mut src = src.to_owned();
    for _ in 0..16 {
        let found = tokens(&src);
        if found.is_empty() {
            break;
        }
        let mut out = String::with_capacity(src.len());
        let mut last = 0;
        for range in found {
            out.push_str(&src[last..range.start]);
            out.push_str(&literal(&src[range.clone()]));
            last = range.end;
        }
        out.push_str(&src[last..]);
        src = out;
    }
    src
}
