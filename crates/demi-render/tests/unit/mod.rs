//! Internal renderer coverage belongs here, not in the production API.
//!
//! None of `tests/unit/` is a cargo test target of its own: `src/lib.rs`
//! includes this file with `#[cfg(test)] #[path]`, and the four files that test
//! one module's internals — `selection.rs`, `view.rs`, `markup.rs` and
//! `reference_definitions.rs` — are `#[path]`-included by that module instead,
//! so their `use super::*` sees its private items. The modules declared below
//! cover the crate as a whole.
use ratatui::text::Line;

mod acp;
mod graphics;
mod prose;
mod regression;

#[path = "../support/plain.rs"]
mod plain_support;
pub(crate) use plain_support::{plain, plain_lines};

fn markdown(src: &str, width: usize) -> Vec<Line<'static>> {
    crate::markdown::markdown_rows(src, width, None)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

fn diff_lines(path: &str, old: Option<&str>, new: &str, width: usize) -> Vec<Line<'static>> {
    crate::diff::diff_rows(path, old, new, width)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

fn thinking_lines(text: &str, width: usize, expanded: bool) -> Vec<Line<'static>> {
    crate::tool::thinking_rows(text, width, expanded)
        .into_iter()
        .map(|row| row.line)
        .collect()
}
