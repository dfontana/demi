//! S5b: `demi-render` built only from pinned crates.io dependencies (no vendored code).
//! Markdown: tui-markdown; highlighting: syntect (onig/fancy) + two-face; diffs: similar;
//! Mermaid: merman. Everything below is Demi-owned glue.
//!
//! Invariant: every returned `Line` already fits `width`, so one `Line` == one screen row.
//! That makes hit-testing a lookup (no ratatui wrap at draw time).

pub mod diff;
pub mod highlight;
pub mod markdown;
#[cfg(feature = "merman")]
pub mod mermaid;
pub mod model;
pub mod stream;
pub mod tool;
pub mod view;
pub mod wrap;

pub use markdown::markdown;
pub use stream::StreamingMarkdown;
pub use view::{Hit, TranscriptView};
