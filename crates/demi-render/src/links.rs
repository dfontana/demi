//! Transcript web links. Resolve destinations before wrapping, then use the
//! same source-to-cell projection as selection. No escape sequences or URLs
//! substituted into displayed text, even when the destination is off screen.
use std::borrow::Cow;
use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd};
use ratatui::buffer::CellWidth;
use ratatui::text::{Line, Span};

use crate::selection::CopyCell;
use crate::theme;

/// A run on one physical row, in terminal columns. Only validated targets
/// can cross the renderer/terminal boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebLink {
    pub columns: Range<usize>,
    target: Arc<str>,
}

impl WebLink {
    pub fn target(&self) -> &str {
        &self.target
    }
}

// Keep each OSC payload bounded. Never truncate a target or allow the URL
// parser to silently strip controls, repair slashes or accept credentials.
fn web_url(raw: &str) -> Option<Arc<str>> {
    const MAX: usize = 2048;
    if raw.len() > MAX || !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let repaired = std::cell::Cell::new(false);
    let url = url::Url::options()
        .syntax_violation_callback(Some(&|_| repaired.set(true)))
        .parse(raw)
        .ok()?;
    (!repaired.get() && matches!(url.scheme(), "http" | "https") && url.has_host())
        .then(|| raw.into())
}

/// Ordered, non-overlapping byte ranges in a logical line or table.
#[derive(Default)]
pub(crate) struct Targets(Vec<(Range<usize>, Arc<str>)>);

// Inline code and soft breaks lose their link style in tui-markdown.
// Follow the same parser events in document order; never infer ownership
// from a nearby URL-looking label. Tables have a separate natural-width
// pass, so they consume a separate queue.
pub(crate) type Labels<'a> = VecDeque<Label<'a>>;

pub(crate) struct Label<'a> {
    destination: CowStr<'a>,
    text: String,
    multiline: bool,
    simple: bool,
}

pub(crate) fn markdown_labels(document: &str) -> (Labels<'_>, Labels<'_>) {
    let (mut prose, mut tables) = (Labels::new(), Labels::new());
    if !document.contains(['[', '<']) {
        return (prose, tables);
    }
    let opts = crate::markdown::parse_opts()
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_SUPERSCRIPT
        | Options::ENABLE_SUBSCRIPT;
    let mut table = false;
    let mut current = None;
    for event in Parser::new_ext(document, opts) {
        match event {
            Event::Start(Tag::Table(_)) => table = true,
            Event::End(TagEnd::Table) => table = false,
            Event::Start(Tag::Link { dest_url, .. }) => {
                current = Some(Label {
                    destination: dest_url,
                    text: String::new(),
                    multiline: false,
                    simple: true,
                });
            }
            Event::End(TagEnd::Link) => {
                if let Some(label) = current.take() {
                    let queue = if table { &mut tables } else { &mut prose };
                    queue.push_back(label);
                }
            }
            event => {
                let Some(label) = &mut current else { continue };
                match event {
                    Event::Text(t) | Event::Code(t) => label.text.push_str(&t),
                    Event::SoftBreak => label.text.push(' '),
                    Event::HardBreak => {
                        label.multiline = true;
                        label.text.clear();
                    }
                    Event::Start(
                        Tag::Emphasis
                        | Tag::Strong
                        | Tag::Strikethrough
                        | Tag::Superscript
                        | Tag::Subscript,
                    )
                    | Event::End(_) => {}
                    // Image fallbacks and other generated text are not a
                    // trustworthy label boundary. Keep just the destination.
                    _ => label.simple = false,
                }
            }
        }
    }
    (prose, tables)
}

impl Targets {
    pub(crate) fn extend(
        &mut self,
        spans: &[Span<'_>],
        text: &str,
        base: usize,
        mut labels: Option<&mut Labels<'_>>,
    ) {
        // A control stripped by wrap::printable must not splice a URL together.
        let clean = text.len() == spans.iter().map(|s| s.content.len()).sum::<usize>();
        if labels.as_ref().is_none_or(|queue| queue.is_empty()) {
            if clean {
                self.bare(text, base);
            }
            return;
        }
        // tui-markdown 0.3.12's pop_link appends three separate spans:
        // raw " (", styled destination, raw ")". Verify both destination
        // and exact rendered suffix before assigning a label.
        let mut plain = 0;
        let mut offset = 0;
        for (i, span) in spans.iter().enumerate() {
            if let [dest, close, ..] = &spans[i + 1..]
                && matches!(span.content, Cow::Borrowed(" ("))
                && span.style.fg.is_none()
                && span.style == close.style
                && dest.style.fg == theme::LINK.fg
                && dest.style.add_modifier.contains(theme::LINK.add_modifier)
                && matches!(close.content, Cow::Borrowed(")"))
            {
                let parsed = labels.as_mut().and_then(|queue| queue.pop_front());
                if clean {
                    let start = offset + span.content.len();
                    let end = start + dest.content.len();
                    let prefix = parsed
                        .as_ref()
                        .filter(|label| label.simple && label.destination.as_ref() == dest.content)
                        .and_then(|label| text[plain..offset].strip_suffix(&label.text));
                    if let Some(prefix) = prefix {
                        self.bare(prefix, base + plain);
                    }
                    if let Some(target) = web_url(&dest.content) {
                        if let Some(prefix) = prefix
                            && plain + prefix.len() < offset
                        {
                            self.0
                                .push((base + plain + prefix.len()..base + offset, target.clone()));
                        }
                        self.0.push((base + start..base + end, target));
                    }
                    plain = end + close.content.len();
                }
            }
            offset += span.content.len();
        }
        // Before an explicit hard break a label can look like a bare
        // URL to a line-local scanner. Do not give it a different target.
        let pending = labels.and_then(|queue| queue.front());
        let ambiguous = pending.is_some_and(|label| label.multiline)
            && spans.iter().any(|s| s.style.fg == theme::LINK.fg);
        if clean && !ambiguous {
            self.bare(&text[plain..], base + plain);
        }
    }

    fn bare(&mut self, text: &str, base: usize) {
        let mut consumed = 0;
        for (colon, _) in text.match_indices("://") {
            let Some(start) = [5, 4].into_iter().find_map(|len| {
                let start = colon.checked_sub(len)?;
                let scheme = text.get(start..colon)?;
                (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
                    .then_some(start)
            }) else {
                continue;
            };
            if start < consumed
                || text[..start]
                    .ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '+' | '-' | '.'))
            {
                continue;
            }
            let candidate = &text[start..];
            let mut parens = 0;
            let mut brackets = 0;
            let end = candidate
                .find(|ch: char| {
                    match ch {
                        '(' => parens += 1,
                        '[' => brackets += 1,
                        ')' if parens > 0 => parens -= 1,
                        ']' if brackets > 0 => brackets -= 1,
                        ')' | ']' | '<' | '>' | '"' | '`' | '}' | '“' | '”' | '’' => {
                            return true;
                        }
                        _ => {}
                    }
                    ch.is_whitespace()
                })
                .unwrap_or(candidate.len());
            consumed = start + end;
            let raw = candidate[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'']);
            if let Some(target) = web_url(raw) {
                self.0
                    .push((base + start..base + start + raw.len(), target));
            }
        }
    }

    pub(crate) fn project(
        &self,
        cells: &[CopyCell],
        base: usize,
        line: &Line<'_>,
        max_width: usize,
        measure: impl Fn(&str) -> usize,
    ) -> Vec<WebLink> {
        let mut out: Vec<WebLink> = Vec::new();
        if self.0.is_empty() {
            return out;
        }
        // Use the source cell map for ownership, but Paragraph's cell
        // widths for ink. E.g. a halfwidth voiced mark can occupy a cell
        // despite having zero logical width. Never change copy coordinates.
        let mut cells = cells.iter().peekable();
        let (mut logical, mut painted) = (0, 0);
        for glyph in line.styled_graphemes(ratatui::style::Style::default()) {
            let width = measure(glyph.symbol);
            let x = painted;
            logical += width;
            painted += usize::from(glyph.symbol.cell_width());
            if painted > max_width {
                // Paragraph clipped this grapheme; don't link the blank
                // cells it left behind, even at width one.
                break;
            }
            if width == 0 || cells.peek().is_none_or(|cell| cell.columns.end != logical) {
                continue;
            }
            let cell = cells.next().unwrap();
            let start = base + cell.bytes.start;
            let i = self.0.partition_point(|(bytes, _)| bytes.end <= start);
            let Some((bytes, target)) = self.0.get(i) else {
                continue;
            };
            if start < bytes.start || base + cell.bytes.end > bytes.end {
                continue;
            }
            if let Some(last) = out.last_mut()
                && last.columns.end == x
                && Arc::ptr_eq(&last.target, target)
            {
                last.columns.end = painted;
            } else {
                out.push(WebLink {
                    columns: x..painted,
                    target: target.clone(),
                });
            }
        }
        out
    }
}

#[cfg(test)]
#[path = "../tests/unit/links.rs"]
mod tests;
