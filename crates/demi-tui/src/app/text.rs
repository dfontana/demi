use demi_protocol::control::SessionStats;

/// Extension text without terminal escapes or control characters; Demi
/// draws with its own styles.
pub(super) fn plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                // CSI `ESC [ … final` or OSC `ESC ] … BEL/ST`; else one char.
                match chars.next() {
                    Some('[') => {
                        for c in chars.by_ref() {
                            if ('@'..='~').contains(&c) {
                                break;
                            }
                        }
                    }
                    // `ESC ( B` and friends: intermediates, then one final.
                    Some(' '..='/') => {
                        while chars.next_if(|c| (' '..='/').contains(c)).is_some() {}
                        chars.next();
                    }
                    Some(']') => {
                        while let Some(c) = chars.next() {
                            if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some())
                            {
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ComposerText<'a> {
    Text,
    Shell,
    Slash(&'a str, &'a str),
}

pub(super) fn classify_input(text: &str) -> ComposerText<'_> {
    let text = text.trim_start();
    if text.starts_with('!') {
        ComposerText::Shell
    } else if let Some((name, arguments)) = slash_parts(text) {
        ComposerText::Slash(name, arguments)
    } else {
        ComposerText::Text
    }
}

fn slash_parts(text: &str) -> Option<(&str, &str)> {
    let body = text.strip_prefix('/')?;
    let end = body.find(char::is_whitespace).unwrap_or(body.len());
    Some((&body[..end], body[end..].trim_start()))
}

pub(super) fn unquote_path(path: &str) -> &str {
    if path.len() >= 2
        && matches!(path.as_bytes()[0], b'\'' | b'"')
        && path.as_bytes()[path.len() - 1] == path.as_bytes()[0]
    {
        &path[1..path.len() - 1]
    } else {
        path
    }
}

pub(super) fn session_summary(stats: &SessionStats) -> String {
    let messages = stats.total_messages.unwrap_or(0);
    let tokens = stats
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.total)
        .map_or_else(|| "?".into(), compact);
    let cost = stats
        .cost
        .map_or_else(|| "?".into(), |cost| format!("${cost:.4}"));
    let context = stats.context_usage.as_ref().map_or_else(
        || "?".into(),
        |context| {
            context
                .percent
                .map_or_else(|| "?".into(), |percent| format!("{percent:.0}%"))
        },
    );
    format!("{messages} messages · {tokens} tokens · {context} context · {cost}")
}

pub(super) fn compact(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}m", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}
