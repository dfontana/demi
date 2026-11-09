//! `demi-render`: normalized transcript entries to ratatui lines (DESIGN
//! §12), from pinned crates only (S5b; no vendored code). Markdown:
//! tui-markdown; highlighting: syntect's pure-Rust `fancy` engine +
//! two-face (owner); diffs: similar; Mermaid: merman (ASCII, or PNG
//! for kitty graphics); images: kitty Unicode placeholders. Everything else
//! is Demi glue. No terminal backend and no async runtime.
//!
//! Invariant: every returned `Line` already fits `width`, so one `Line` is
//! one screen row. That makes hit-testing a lookup (no ratatui wrap at draw
//! time).

pub mod acp;
pub mod diff;
pub mod graphics;
pub mod highlight;
pub mod markdown;
mod markup;
pub mod mermaid;
pub mod model;
pub mod selection;
pub mod stream;
pub mod tool;
pub mod view;
pub mod wrap;

pub use graphics::Kitty;
pub use markdown::markdown;
pub use stream::StreamingMarkdown;
pub use view::{Hit, TranscriptView};
