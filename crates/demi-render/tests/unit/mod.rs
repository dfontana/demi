//! Internal renderer coverage belongs here, not in the production API.
use ratatui::text::Line;

mod acp;
mod prose;
mod regression;
mod stream;

fn markdown(src: &str, width: usize) -> Vec<Line<'static>> {
    crate::markdown::markdown_gfx(src, width, None)
        .into_iter()
        .map(|row| row.line)
        .collect()
}
