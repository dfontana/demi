//! Presentation building blocks for owner-facing sheets and dialogs.
//!
//! System UI is styled with semantic spans. Values, receipts and owner text
//! are literal, not interpolated Markdown. Use `demi_render::markdown::render_document`
//! explicitly for a field whose contract is Markdown. Paint, fit, scroll and
//! action gates remain with the caller and use the actual rendered rows.

use demi_render::{theme, wrap};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

use crate::literal::safe_inline;

/// Consequences should be readable in the terminal's own text color. ANSI
/// yellow is useful as an accent but can have low contrast on light palettes.
pub(in crate::app) const CONSEQUENCE: Style = Style::new().add_modifier(Modifier::BOLD);

pub(in crate::app) fn literal(text: &str, style: Style) -> Span<'static> {
    Span::styled(safe_inline(text), style)
}

pub(in crate::app) fn title(text: &str, style: Style) -> Line<'static> {
    Line::from(literal(text, style.bold()))
}

pub(in crate::app) fn field(label: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        literal(label, theme::ACCENT.bold()),
        Span::raw(": "),
        literal(value, Style::default()),
    ])
}

/// Show line breaks from a literal payload, without letting it supply markup or chrome.
pub(in crate::app) fn body(text: &str, style: Style) -> impl Iterator<Item = Line<'static>> {
    text.split('\n')
        .map(move |line| Line::from(literal(line, style)))
}

pub(in crate::app) fn action(key: &str, verb: &str, style: Style) -> Line<'static> {
    Line::from(vec![
        literal(key, style.bold()),
        Span::raw(" "),
        literal(verb, style),
    ])
}

pub(in crate::app) fn actions(items: &[(&str, &str, Style)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (key, verb, style) in items {
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", theme::MUTED));
        }
        spans.extend(action(key, verb, *style).spans);
    }
    Line::from(spans)
}

pub(in crate::app) fn rows(
    lines: impl IntoIterator<Item = Line<'static>>,
    width: u16,
) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .flat_map(|line| wrap::wrap_line(line, width.into()))
        .collect()
}

/// Claim the surface's cells, keeping the full width for a title and optional rule.
/// Return the precise remaining body so callers can reserve actions without clipping.
pub(in crate::app) fn sheet(
    frame: &mut Frame<'_>,
    area: Rect,
    heading: Line<'static>,
    rule: bool,
) -> Rect {
    let deck = rule.then(|| Line::styled("─".repeat(usize::from(area.width)), theme::MUTED));
    sheet_with_deck(frame, area, heading, deck)
}

/// Use the second row for a short explanation of the surface instead of an
/// empty divider. The remaining body has the same geometry as a ruled sheet.
pub(in crate::app) fn sheet_with_deck(
    frame: &mut Frame<'_>,
    mut area: Rect,
    heading: Line<'static>,
    deck: Option<Line<'static>>,
) -> Rect {
    frame.render_widget(Clear, area);
    if !area.is_empty() {
        draw_row(frame, Rect { height: 1, ..area }, heading);
        area.y += 1;
        area.height -= 1;
    }
    if let Some(deck) = deck
        && !area.is_empty()
    {
        draw_row(frame, Rect { height: 1, ..area }, deck);
        area.y += 1;
        area.height -= 1;
    }
    area
}

pub(in crate::app) fn draw_row(frame: &mut Frame<'_>, area: Rect, line: Line<'static>) {
    frame.render_widget(
        Paragraph::new(wrap::truncate(line, area.width.into())),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_literal_controls_are_visible_and_syntax_is_never_parsed() {
        let input = "**x** [fake](path) \u{202e}\u{1b}[H\n世界";
        let label = field("Path", input);
        assert_eq!(label.spans[0].style, theme::ACCENT.bold());
        assert_eq!(
            label.spans[2].content,
            "**x** [fake](path) \\u{202e}\\u{001b}[H\\u{000a}世界"
        );
        let body = rows(body(input, Style::default()), 11);
        assert!(body.iter().all(|row| row.width() <= 11));
        assert_eq!(body.last().unwrap().to_string(), "世界");
    }
}
