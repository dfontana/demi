//! syntect (selectable onig/fancy backend) + two-face's bat syntax/theme dumps.
//!
//! The theme is bat's `ansi`: it names terminal palette slots instead of RGB values, so code
//! takes the owner's terminal colours and stays legible on light and dark themes alike. A fixed
//! RGB theme is tuned for one background (the old Base16OceanDark was pale-on-light).
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use std::sync::LazyLock;
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme};
use syntect::parsing::{SyntaxReference, SyntaxSet};

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
static THEME: LazyLock<Theme> = LazyLock::new(|| {
    two_face::theme::extra()
        .get(two_face::theme::EmbeddedThemeName::Ansi)
        .clone()
});

fn syntax(lang: &str) -> Option<&'static SyntaxReference> {
    let s = &*SYNTAXES;
    let lang = lang.trim();
    if lang.is_empty() {
        return None;
    }
    s.find_syntax_by_token(lang)
        .or_else(|| s.find_syntax_by_extension(lang))
}

pub(crate) fn lang_for_path(path: &str) -> &str {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
}

/// bat's encoding for terminal themes: alpha 0 means `r` is a palette index, alpha 1 means the
/// terminal's default colour.
fn ansi(c: syntect::highlighting::Color) -> Option<Color> {
    match c.a {
        0 => Some(match c.r {
            0 => Color::Black,
            1 => Color::Red,
            2 => Color::Green,
            3 => Color::Yellow,
            4 => Color::Blue,
            5 => Color::Magenta,
            6 => Color::Cyan,
            7 => Color::Gray,
            n => Color::Indexed(n),
        }),
        1 => None,
        _ => Some(Color::Rgb(c.r, c.g, c.b)),
    }
}

/// One Vec<Span> per source line; foreground only so callers can lay a diff tint underneath.
pub fn highlight(src: &str, lang: &str) -> Vec<Vec<Span<'static>>> {
    let Some(syn) = syntax(lang) else {
        return src
            .lines()
            .map(|l| vec![Span::raw(l.to_string())])
            .collect();
    };
    let mut h = HighlightLines::new(syn, &THEME);
    let mut out = Vec::new();
    for line in syntect::util::LinesWithEndings::from(src) {
        let spans = match h.highlight_line(line, &SYNTAXES) {
            Ok(parts) => parts
                .into_iter()
                .map(|(st, t)| {
                    let mut s = Style::default();
                    if let Some(fg) = ansi(st.foreground) {
                        s = s.fg(fg);
                    }
                    if st.font_style.contains(FontStyle::BOLD) {
                        s = s.add_modifier(Modifier::BOLD);
                    }
                    if st.font_style.contains(FontStyle::ITALIC) {
                        s = s.add_modifier(Modifier::ITALIC);
                    }
                    Span::styled(t.trim_end_matches(['\n', '\r']).to_string(), s)
                })
                .filter(|s| !s.content.is_empty())
                .collect(),
            Err(_) => vec![Span::raw(line.trim_end_matches(['\n', '\r']).to_string())],
        };
        out.push(spans);
    }
    out
}
