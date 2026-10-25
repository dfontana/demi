//! syntect (selectable onig/fancy backend) + two-face's bat syntax/theme dumps.
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use std::sync::LazyLock;
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme};
use syntect::parsing::{SyntaxReference, SyntaxSet};

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
static THEME: LazyLock<Theme> = LazyLock::new(|| {
    two_face::theme::extra()
        .get(two_face::theme::EmbeddedThemeName::Base16OceanDark)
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

pub fn lang_for_path(path: &str) -> &str {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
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
                    let mut s = Style::default().fg(Color::Rgb(
                        st.foreground.r,
                        st.foreground.g,
                        st.foreground.b,
                    ));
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
