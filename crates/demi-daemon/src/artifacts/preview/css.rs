//! A passive component-value subset. Keep the original spelling only after
//! tokenizing the entire sheet, including the bodies of functions and rules.
use cssparser::{ParseError, Parser, Token};

pub(super) fn passive(css: &str) -> bool {
    analyze(css).is_some()
}

/// Pointer-transparent author content breaks the frame's top-hit witness.
/// Inspect decoded CSS identifiers (including escapes and nested rules), not
/// the spelling of the property or just the styles computed on the hit.
pub(super) fn pointer_override(css: &str) -> bool {
    analyze(css) == Some(true)
}

fn analyze(css: &str) -> Option<bool> {
    // Embedded <style> is HTML raw text, so no literal HTML delimiter is safe
    // to reserialize there. Use the same subset for inline and external CSS.
    if css.contains(['<', '\0']) {
        return None;
    }
    let mut pointer_override = false;
    components(&mut Parser::new(css), 0, &mut pointer_override).ok()?;
    Some(pointer_override)
}

fn components(
    input: &mut Parser<'_>,
    depth: u8,
    pointer_override: &mut bool,
) -> Result<(), ParseError<()>> {
    if depth == 16 {
        return Err(ParseError::unexpected_token());
    }
    while !input.is_exhausted() {
        match input.next()?.clone() {
            Token::Function(name) if plain_function(&name) => {
                input.parse_nested_block(|body| components(body, depth + 1, pointer_override))?;
            }
            Token::CurlyBracketBlock | Token::SquareBracketBlock | Token::ParenthesisBlock => {
                input.parse_nested_block(|body| components(body, depth + 1, pointer_override))?;
            }
            Token::AtKeyword(name)
                if ["media", "supports", "container"]
                    .iter()
                    .any(|item| name.eq_ignore_ascii_case(item)) => {}
            Token::Ident(name) => *pointer_override |= name.eq_ignore_ascii_case("pointer-events"),
            Token::Hash(_)
            | Token::IDHash(_)
            | Token::QuotedString(_)
            | Token::Number { .. }
            | Token::Percentage { .. }
            | Token::Dimension { .. }
            | Token::Colon
            | Token::Semicolon
            | Token::Comma
            | Token::IncludeMatch
            | Token::DashMatch
            | Token::PrefixMatch
            | Token::SuffixMatch
            | Token::SubstringMatch
            | Token::Delim('.' | '>' | '+' | '-' | '*' | '/' | '!' | '=' | '~' | '&' | '|') => {}
            // Reject all URL tokens, unknown functions and at-rules, including
            // image-set (whose quoted strings are URLs), @font-face and @import.
            _ => return Err(ParseError::unexpected_token()),
        }
    }
    Ok(())
}

fn plain_function(name: &str) -> bool {
    [
        "rgb",
        "rgba",
        "hsl",
        "hsla",
        "oklch",
        "color-mix",
        "linear-gradient",
        "radial-gradient",
        "conic-gradient",
        "repeating-linear-gradient",
        "calc",
        "min",
        "max",
        "clamp",
        "var",
        "repeat",
        "minmax",
        "fit-content",
        "translate",
        "translatex",
        "translatey",
        "rotate",
        "scale",
        "blur",
        "drop-shadow",
        // Reads a document-local CSS counter for generated text, not a URL.
        "counter",
        "not",
        "is",
        "where",
        "has",
        "nth-child",
        "nth-of-type",
    ]
    .iter()
    .any(|item| name.eq_ignore_ascii_case(item))
}

#[cfg(test)]
mod tests {
    use super::passive;

    #[test]
    fn plain_styling_and_media_queries() {
        assert!(passive("color: #123; width: min(80vw, 25rem)"));
        assert!(passive(
            "@media (max-width: 700px) { article { color: var(--ink); } }"
        ));
    }

    #[test]
    fn generated_counter_text_preserves_the_rest_of_the_stylesheet() {
        assert!(passive(
            "ol { counter-reset: step; } li { counter-increment: step; } \
             li::before { content: counter(step); } \
             @media (max-width: 700px) { .scene { display: grid; } }"
        ));
    }

    #[test]
    fn css_resources_are_not_supported() {
        assert!(!passive("@import 'theme.css';"));
        assert!(!passive("background-image: url(images/banner.png)"));
        assert!(!passive("background-image: image-set('badge.png' 1x)"));
    }
}
