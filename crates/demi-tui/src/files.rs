//! Parse editor references separately from filesystem work on the path worker.
use std::path::PathBuf;

mod search;
pub(crate) use search::SearchCache;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AtToken {
    /// Character offsets, not byte offsets. The whole token is replaced,
    /// but only the part up to the cursor participates in the search.
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) query: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Anchor {
    /// Keep paths relative to the selected conversation's working directory.
    Relative,
    /// Anchor launch-relative paths at `~/…` or an absolute launch path.
    Launch,
    /// All insertions are absolute, including an explicit `~/` query.
    Absolute,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SearchSpec {
    pub(crate) query: String,
    pub(crate) cwd: PathBuf,
    pub(crate) home: Option<PathBuf>,
    pub(crate) anchor: Anchor,
    pub(crate) directories_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// Full insertable path, without `@` or quotes. Directories end in `/`.
    pub(crate) path: String,
}

impl Entry {
    pub(crate) fn is_dir(&self) -> bool {
        self.path.ends_with('/')
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Page {
    pub(crate) rows: Vec<Entry>,
    pub(crate) has_self: bool,
    pub(crate) needs_choice: bool,
    pub(crate) limited: bool,
}

pub(crate) fn at_token(text: &str, cursor: usize) -> Option<AtToken> {
    find_at_token(text, cursor, false)
}

/// The repository field is one path, not prose with multiple references.
pub(crate) fn leading_at_token(text: &str, cursor: usize) -> Option<AtToken> {
    find_at_token(text, cursor, true)
}

fn find_at_token(text: &str, cursor: usize, leading_only: bool) -> Option<AtToken> {
    let chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    let mut start = 0;
    // Scan forward: whitespace and `@` inside a quoted reference cannot
    // start another token, even when the cursor follows that embedded `@`.
    while start < cursor {
        if (!leading_only || start == 0) && chars[start] == '@' {
            let quoted = chars.get(start + 1) == Some(&'"');
            let query_start = start + if quoted { 2 } else { 1 };
            let tail = chars[query_start..].iter();
            let query_end = query_start
                + if quoted {
                    tail.take_while(|&&ch| !matches!(ch, '"' | '\n' | '\r'))
                        .count()
                } else {
                    tail.take_while(|ch| !ch.is_whitespace()).count()
                };
            let closed = quoted && chars.get(query_end) == Some(&'"');
            let end = query_end + usize::from(closed);
            if cursor <= query_end {
                return Some(AtToken {
                    start,
                    // Without a closing quote, later text on the line may
                    // be prose, not part of the reference being inserted.
                    end: if quoted && !closed { cursor } else { end },
                    query: chars[query_start.min(cursor)..cursor].iter().collect(),
                });
            }
            start = end;
        }
        if leading_only {
            break;
        }
        while start < cursor && !chars[start].is_whitespace() {
            start += 1;
        }
        while start < cursor && chars[start].is_whitespace() {
            start += 1;
        }
    }
    None
}

/// Offset in characters within the replacement. An open quoted directory
/// leaves the caret inside the quotes; a finished reference adds a separator.
pub(crate) fn insertion(entry: &Entry, descend: bool, quoted: bool) -> (String, usize) {
    let descend = descend && entry.is_dir();
    let quote = quoted || entry.path.contains(char::is_whitespace);
    let mut text = if quote {
        format!("@\"{}\"", entry.path)
    } else {
        format!("@{}", entry.path)
    };
    if !descend {
        text.push(' ');
    }
    let cursor = text.chars().count() - usize::from(descend && quote);
    (text, cursor)
}

#[cfg(test)]
mod tests;
