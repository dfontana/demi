//! Presentation building blocks for owner-facing sheets and dialogs.
//!
//! System UI is styled with semantic spans. Values, receipts and owner text
//! are literal, not interpolated Markdown. Use `demi_render::markdown::render_document`
//! explicitly for a field whose contract is Markdown. Paint, fit, scroll and
//! action gates remain with the caller and use the actual rendered rows.

use demi_render::wrap;
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::literal::safe_inline;

pub(in crate::app) fn literal(text: &str, style: Style) -> Span<'static> {
    Span::styled(safe_inline(text), style)
}

pub(in crate::app) fn draw_row(frame: &mut Frame<'_>, area: Rect, line: Line<'static>) {
    frame.render_widget(
        Paragraph::new(wrap::truncate(line, area.width.into())),
        area,
    );
}
