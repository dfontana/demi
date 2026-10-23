// Vendored Codex TUI rendering modules (see NOTICE). Paths mirror codex-rs/tui/src so
// that `crate::` references resolve unchanged.
#![allow(dead_code, unused_imports)]
mod color;
pub mod diff_model;
pub mod diff_render;
mod line_truncation;
pub mod live_wrap;
pub mod markdown;
pub mod markdown_render;
pub mod markdown_stream;
mod markdown_text_merge;
pub mod render;
mod style;
mod table_detect;
mod terminal_hyperlinks;
mod terminal_palette;
mod width;
pub mod wrapping;
mod assistant_directives;
mod git_action_directives;
mod markdown_copy;
mod shims;
pub(crate) mod codex_mermaid;
pub mod demi;
