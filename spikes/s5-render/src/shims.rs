//! Demi-owned stand-ins for Codex-internal crates and modules the vendored renderer touches.
//! Everything here is a stub: no terminal probing, config, git, or clipboard behaviour.

pub(crate) mod clipboard_copy {
    use std::sync::Arc;
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum CopyFormat {
        PlainText,
        Markdown,
        MarkdownSelection(Arc<str>),
    }
}

pub(crate) mod terminal_probe {
    use std::time::Duration;
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct DefaultColors {
        pub(crate) fg: (u8, u8, u8),
        pub(crate) bg: (u8, u8, u8),
    }
    pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_millis(0);
    pub(crate) fn default_colors(_timeout: Duration) -> Result<Option<DefaultColors>, ()> {
        Ok(None)
    }
}

pub(crate) mod inline_visualization {
    use std::borrow::Cow;
    use std::collections::HashMap;
    pub(crate) const LINK_PLACEHOLDER_PREFIX: &str = "codex-inline-visualization:";
    pub(crate) struct InlineVisualizationContext;
    pub(crate) struct TrustedFileLink {
        pub(crate) destination: url::Url,
    }
    pub(crate) struct InlineVisualizationRewrite<'a> {
        pub(crate) markdown: Cow<'a, str>,
        pub(crate) trusted_file_links: HashMap<String, TrustedFileLink>,
    }
    pub(crate) fn rewrite_inline_visualizations<'a>(
        markdown: &'a str,
        _ctx: Option<&InlineVisualizationContext>,
    ) -> InlineVisualizationRewrite<'a> {
        InlineVisualizationRewrite { markdown: Cow::Borrowed(markdown), trusted_file_links: HashMap::new() }
    }
}

pub(crate) mod exec_command {
    use std::path::{Path, PathBuf};
    pub(crate) fn relativize_to_home<P: AsRef<Path>>(path: P) -> Option<PathBuf> {
        let path = path.as_ref();
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        path.is_absolute().then(|| path.strip_prefix(home).ok().map(Path::to_path_buf))?
    }
}

pub(crate) mod codex_terminal_detection {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum TerminalName {
        AppleTerminal, Ghostty, Iterm2, WarpTerminal, VsCode, WezTerm, Kitty, Alacritty,
        Konsole, GnomeTerminal, Vte, WindowsTerminal, Dumb, Unknown,
    }
    #[derive(Clone, Debug)]
    pub struct TerminalInfo {
        pub name: TerminalName,
        pub multiplexer: Option<()>,
        pub term_program: Option<String>,
    }
    /// Demi: hard-coded; the host decides hyperlink/palette policy, not the renderer.
    pub fn terminal_info() -> TerminalInfo {
        TerminalInfo { name: TerminalName::Kitty, multiplexer: None, term_program: None }
    }
}

pub(crate) mod codex_config {
    pub mod types {
        #[derive(Debug, Copy, Clone, PartialEq, Eq)]
        pub struct TuiRendering {
            pub mermaid: bool,
            pub math: bool,
            pub tables: bool,
            pub lists: bool,
        }
        impl Default for TuiRendering {
            fn default() -> Self {
                Self { mermaid: true, math: true, tables: true, lists: true }
            }
        }
    }
}

pub(crate) mod codex_utils_string {
    pub fn normalize_markdown_hash_location_suffix(suffix: &str) -> Option<String> {
        let fragment = suffix.strip_prefix('#')?;
        let (start, end) = match fragment.split_once('-') {
            Some((s, e)) => (s, Some(e)),
            None => (fragment, None),
        };
        let mut out = String::from(":");
        push_point(&mut out, start)?;
        if let Some(end) = end {
            out.push('-');
            push_point(&mut out, end)?;
        }
        Some(out)
    }
    fn push_point(out: &mut String, point: &str) -> Option<()> {
        let point = point.strip_prefix('L')?;
        match point.split_once('C') {
            Some((l, c)) => { out.push_str(l); out.push(':'); out.push_str(c); }
            None => out.push_str(point),
        }
        Some(())
    }
}

pub(crate) mod codex_utils_path_uri {
    /// Demi: POSIX-only `file:` URI parsing (Codex's crate also handles Windows paths).
    pub struct PathUri(String);
    impl PathUri {
        pub fn parse(uri: &str) -> Result<Self, ()> {
            let rest = uri.strip_prefix("file://").ok_or(())?;
            Ok(Self(urlencoding::decode(rest).map_err(|_| ())?.into_owned()))
        }
        pub fn inferred_native_path_string(&self) -> String {
            self.0.clone()
        }
    }
}

pub(crate) mod codex_utils_absolute_path {
    pub type AbsolutePathBuf = std::path::PathBuf;
}

pub(crate) mod codex_git_utils {
    use std::path::{Path, PathBuf};
    pub fn get_git_repo_root(_p: &Path) -> Option<PathBuf> {
        None
    }
}

/// Demi: Mermaid seam. Codex's markdown renderer calls `render_spans`; we route it to either
/// `merman` (feature `merman`) or the vendored dependency-free `codex-mermaid` prototype.
pub(crate) mod codex_mermaid {
    pub use crate::codex_mermaid::{RenderError, Role, Span};
    #[cfg(not(feature = "merman"))]
    pub fn render_spans(src: &str, width: usize) -> Result<Vec<Vec<Span>>, RenderError> {
        crate::codex_mermaid::render_spans(src, width)
    }
    #[cfg(feature = "merman")]
    pub fn render_spans(src: &str, width: usize) -> Result<Vec<Vec<Span>>, RenderError> {
        crate::demi::mermaid::render_spans(src, width)
    }
}

/// Demi: stand-in for crossterm's cursor style (renderer must not depend on a backend).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetCursorStyle { DefaultUserShape, BlinkingBar, SteadyBar, BlinkingBlock, SteadyBlock }
