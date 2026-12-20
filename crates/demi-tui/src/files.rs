//! `@` path completion: find the `@token` at the cursor, list candidate paths
//! (a walk of the agent's cwd, or one directory), rank them with Helix's
//! fuzzy matcher and build the text to insert. The text goes to the harness
//! unchanged; Pi's tools strip the `@` and expand `~` themselves.
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};

/// Paths a cwd walk collects at most, so a huge tree stays responsive.
pub(crate) const WALK_LIMIT: usize = 50_000;
/// Matches the popup keeps (it scrolls through them with ↑/↓).
const MATCHES: usize = 100;

/// An `@` query at the cursor, in chars of the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AtToken {
    /// The `@` itself.
    pub(crate) start: usize,
    /// Where the replaced text ends: the rest of an unquoted token after the
    /// cursor is replaced too.
    pub(crate) end: usize,
    /// What follows the `@` up to the cursor, without an opening quote.
    pub(crate) query: String,
}

/// Where candidates come from; also the key the listings are cached under.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Source {
    /// Every path under the cwd (respecting ignore files).
    Walk(PathBuf),
    /// One directory, one level deep.
    Dir(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Query {
    pub(crate) source: Source,
    /// The directory part as typed (`~/`, `../src/`), kept on insertion.
    pub(crate) prefix: String,
    pub(crate) needle: String,
    /// Inserted before the prefix: the director's launch directory, so a
    /// relative path still names the right file from its own cwd.
    pub(crate) base: String,
}

impl Query {
    /// The ranked matches from this query's listing. A walk query with a
    /// directory part searches that directory's subtree of the walk.
    pub(crate) fn matches(&self, entries: &[Entry]) -> Vec<Entry> {
        if self.prefix.is_empty() || matches!(self.source, Source::Dir(_)) {
            return rank(entries, &self.needle);
        }
        let within: Vec<Entry> = entries
            .iter()
            .filter_map(|e| {
                let path = e.path.strip_prefix(&self.prefix)?;
                (!path.is_empty()).then(|| Entry { path: path.into() })
            })
            .collect();
        rank(&within, &self.needle)
    }

    /// Make what this query inserts independent of the agent's cwd: a
    /// relative prefix gets `dir` in front, written `~/…` under `home`.
    pub(crate) fn anchor(&mut self, dir: &Path, home: Option<&Path>) {
        if self.prefix.starts_with('/') || self.prefix.starts_with("~/") {
            return;
        }
        let shown = match home.and_then(|home| dir.strip_prefix(home).ok()) {
            Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
            Some(rest) => format!("~/{}", rest.display()),
            None => dir.display().to_string(),
        };
        self.base = format!("{}/", shown.trim_end_matches('/'));
    }
}

/// A candidate relative to its source; directories end in `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) path: String,
}

impl Entry {
    pub(crate) fn is_dir(&self) -> bool {
        self.path.ends_with('/')
    }
}

/// The `@` query the cursor is in: an `@` at the start of the input or after
/// whitespace (so `a@b` is not one), followed by non-whitespace, or by an
/// opening quote and anything but a closing quote.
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
    let starts = 0..if leading_only { cursor.min(1) } else { cursor };
    for start in starts.rev() {
        if chars[start] != '@' || (start > 0 && !chars[start - 1].is_whitespace()) {
            continue;
        }
        let typed = &chars[start + 1..cursor];
        if typed.first() == Some(&'"') {
            if typed[1..].contains(&'"') {
                continue;
            }
            // Editing inside a quoted path still replaces the whole token,
            // not just the prefix left of the cursor and an optional quote.
            let end = chars[cursor..]
                .iter()
                .take_while(|&&ch| ch != '\n')
                .position(|&ch| ch == '"')
                .map_or(cursor, |close| cursor + close + 1);
            let query = typed[1..].iter().collect();
            return Some(AtToken { start, end, query });
        }
        if typed.iter().any(|c| c.is_whitespace()) {
            continue;
        }
        let end = cursor
            + chars[cursor..]
                .iter()
                .take_while(|c| !c.is_whitespace())
                .count();
        let query = typed.iter().collect();
        return Some(AtToken { start, end, query });
    }
    None
}

/// A directory part starting with `~/`, `../`, `./` or `/` lists that
/// directory one level deep; one naming an existing directory under the cwd
/// searches that directory's part of the cwd walk (as Pi's
/// `resolveScopedFuzzyQuery`); anything else fuzzy-matches the whole walk.
/// `~` and `..` alone mean their directory.
pub(crate) fn parse_query(query: &str, cwd: &Path, home: Option<&Path>) -> Query {
    let query = match query {
        "~" => "~/",
        ".." => "../",
        query => query,
    };
    let (dir, needle) = match query.rfind('/') {
        Some(slash) => query.split_at(slash + 1),
        None => ("", query),
    };
    let special = ["/", "~/", "./", "../"].iter().any(|p| dir.starts_with(p));
    if !special {
        let scoped = !dir.is_empty() && cwd.join(dir).is_dir();
        return Query {
            source: Source::Walk(cwd.to_path_buf()),
            prefix: if scoped { dir.into() } else { String::new() },
            needle: if scoped { needle } else { query }.into(),
            base: String::new(),
        };
    }
    let path = match (dir.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => cwd.join(dir),
    };
    Query {
        source: Source::Dir(path),
        prefix: dir.into(),
        needle: needle.into(),
        base: String::new(),
    }
}

/// Lists a source; runs off the UI thread. Paths that are not UTF-8 are
/// skipped; `.git` and `.jj` never appear.
pub(crate) fn list(source: &Source) -> Result<Vec<Entry>, String> {
    let skip = |name: &std::ffi::OsStr| name == ".git" || name == ".jj";
    let mut entries = Vec::new();
    match source {
        Source::Walk(root) => {
            let walk = WalkBuilder::new(root)
                .hidden(false)
                // jj workspaces need not contain `.git`; honour .gitignore anyway.
                .require_git(false)
                .filter_entry(move |e| !skip(e.file_name()))
                .build();
            for entry in walk.flatten() {
                if entry.depth() == 0 {
                    continue;
                }
                let Some(path) = entry.path().strip_prefix(root).ok().and_then(Path::to_str) else {
                    continue;
                };
                // A link to a directory is one too; it is not followed, so
                // links cannot loop the walk.
                let dir = entry
                    .file_type()
                    .is_some_and(|t| t.is_dir() || (t.is_symlink() && entry.path().is_dir()));
                entries.push(entry_for(path, dir));
                if entries.len() >= WALK_LIMIT {
                    break;
                }
            }
            // Shallow paths first, so a bare `@` starts at the top level.
            entries.sort_by(|a, b| {
                let depth = |e: &Entry| e.path.trim_end_matches('/').matches('/').count();
                depth(a).cmp(&depth(b)).then_with(|| a.path.cmp(&b.path))
            });
        }
        Source::Dir(dir) => {
            let read = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            for entry in read.flatten() {
                let name = entry.file_name();
                let Some(path) = name.to_str().filter(|_| !skip(&name)) else {
                    continue;
                };
                // Follow symlinks, so a linked directory can be entered.
                let dir = std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir());
                entries.push(entry_for(path, dir));
            }
            entries.sort_by(|a, b| a.path.cmp(&b.path));
        }
    }
    Ok(entries)
}

fn entry_for(path: &str, dir: bool) -> Entry {
    Entry {
        path: if dir { format!("{path}/") } else { path.into() },
    }
}

/// The best matches for `needle`, best first; ties go to the shorter path.
/// An empty needle keeps the listing's order.
pub(crate) fn rank(entries: &[Entry], needle: &str) -> Vec<Entry> {
    if needle.is_empty() {
        return entries.iter().take(MATCHES).cloned().collect();
    }
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let atom = Atom::new(
        needle,
        CaseMatching::Smart,
        Normalization::Smart,
        AtomKind::Fuzzy,
        false,
    );
    let mut buf = Vec::new();
    let mut scored: Vec<(u16, &Entry)> = entries
        .iter()
        .filter_map(|e| {
            atom.score(Utf32Str::new(&e.path, &mut buf), &mut matcher)
                .map(|score| (score, e))
        })
        .collect();
    scored.sort_by(|(a, x), (b, y)| b.cmp(a).then_with(|| x.path.len().cmp(&y.path.len())));
    scored
        .into_iter()
        .take(MATCHES)
        .map(|(_, e)| e.clone())
        .collect()
}

/// Do not complete paths whose spelling cannot safely be represented in
/// the project draft's `@` token or visually reviewed before sending.
pub(crate) fn reference_can_complete(query: &Query, entry: &Entry) -> bool {
    [&query.base, &query.prefix, &entry.path]
        .iter()
        .all(|part| {
            !part
                .chars()
                .any(|ch| ch == '"' || crate::literal::inline_control(ch))
        })
}

/// What replaces the `@token`, and the cursor's char offset in it: a file
/// ends with a space; a directory ends with `/` and no space so completion
/// continues inside it. A path with whitespace is quoted, as in Pi; inside a
/// quoted directory the cursor stays before the closing quote.
pub(crate) fn insertion(prefix: &str, entry: &Entry) -> (String, usize) {
    let path = format!("{prefix}{}", entry.path);
    let dir = entry.is_dir();
    let text = match (path.contains(char::is_whitespace), dir) {
        (false, false) => format!("@{path} "),
        (false, true) => format!("@{path}"),
        (true, false) => format!("@\"{path}\" "),
        (true, true) => format!("@\"{path}\""),
    };
    let len = text.chars().count();
    let cursor = if dir && text.ends_with('"') {
        len - 1
    } else {
        len
    };
    (text, cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(text: &str) -> Option<AtToken> {
        at_token(text, text.chars().count())
    }

    #[test]
    fn at_token_needs_a_token_start() {
        assert_eq!(token("@").unwrap().query, "");
        assert_eq!(token("see @src/ma").unwrap().query, "src/ma");
        assert_eq!(token("see\n@x").unwrap().start, 4);
        assert_eq!(token("mail a@b"), None);
        assert_eq!(token("@done "), None);
        assert_eq!(token("@\"my dir/fi").unwrap().query, "my dir/fi");
        assert_eq!(token("@\"closed\""), None);
    }

    #[test]
    fn editing_inside_a_quoted_reference_replaces_its_suffix_and_quote() {
        let text = "Read @\"src/old draft.md\" and continue";
        let cursor = "Read @\"src/old".chars().count();
        let at = at_token(text, cursor).unwrap();
        assert_eq!(at.query, "src/old");
        assert_eq!(at.end, "Read @\"src/old draft.md\"".chars().count());
    }

    #[test]
    fn at_token_replaces_the_rest_of_the_token_after_the_cursor() {
        let t = at_token("@src/main.rs tail", 4).unwrap();
        assert_eq!((t.start, t.end, t.query.as_str()), (0, 12, "src"));
        let t = at_token("é @\"a b\" x", 7).unwrap();
        assert_eq!((t.start, t.end, t.query.as_str()), (2, 8, "a b"));
    }

    #[test]
    fn queries_resolve_their_directory() {
        let cwd = Path::new("/work/repo");
        let home = Some(Path::new("/home/me"));
        let q = |s| parse_query(s, cwd, home);
        assert_eq!(q("app").source, Source::Walk(cwd.into()));
        assert_eq!(q("src/ma").needle, "src/ma");
        assert_eq!(q("src/ma").source, Source::Walk(cwd.into()));
        let dir = |s| {
            let q = q(s);
            match q.source {
                Source::Dir(path) => (path, q.prefix, q.needle),
                Source::Walk(_) => panic!("{s} walked"),
            }
        };
        let home_dir = (PathBuf::from("/home/me/"), "~/".to_string(), String::new());
        assert_eq!(dir("~"), home_dir);
        assert_eq!(dir("~/"), home_dir);
        assert_eq!(
            dir("~/notes/to"),
            ("/home/me/notes/".into(), "~/notes/".into(), "to".into())
        );
        assert_eq!(dir("..").0, PathBuf::from("/work/repo/../"));
        assert_eq!(
            dir("../../x/y"),
            ("/work/repo/../../x/".into(), "../../x/".into(), "y".into())
        );
        assert_eq!(dir("./sr").0, PathBuf::from("/work/repo/./"));
        assert_eq!(
            dir("/etc/ho"),
            ("/etc/".into(), "/etc/".into(), "ho".into())
        );
        // No home: `~/` is left to fail as a literal directory.
        assert!(matches!(
            parse_query("~/x", cwd, None).source,
            Source::Dir(_)
        ));
    }

    #[test]
    fn an_existing_directory_under_the_cwd_scopes_the_query() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("docs/sub")).unwrap();
        std::fs::write(root.path().join("docs/sub/deep_name.md"), "").unwrap();
        std::fs::write(root.path().join("subtle.md"), "").unwrap();
        let q = parse_query("docs/su", root.path(), None);
        assert_eq!(q.source, Source::Walk(root.path().into()));
        assert_eq!((q.prefix.as_str(), q.needle.as_str()), ("docs/", "su"));
        let walked = list(&q.source).unwrap();
        let paths =
            |q: &Query| -> Vec<String> { q.matches(&walked).into_iter().map(|e| e.path).collect() };
        // Within docs only, relative to it, never docs itself.
        assert_eq!(paths(&q), ["sub/", "sub/deep_name.md"]);
        let q = parse_query("docs/", root.path(), None);
        assert_eq!(paths(&q), ["sub/", "sub/deep_name.md"], "shallow first");
        let q = parse_query("docs/deepname", root.path(), None);
        assert_eq!(paths(&q), ["sub/deep_name.md"], "found recursively");
        let q = parse_query("missing/su", root.path(), None);
        assert_eq!(q.source, Source::Walk(root.path().into()));
        assert_eq!(q.needle, "missing/su");
    }

    #[test]
    fn scoped_matches_keep_directory_classification_and_quoted_insertion() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("docs/my dir")).unwrap();
        std::fs::write(root.path().join("docs/my file.md"), "").unwrap();
        let query = parse_query("docs/my", root.path(), None);
        let entries = query.matches(&list(&query.source).unwrap());
        let directory = entries.iter().find(|entry| entry.is_dir()).unwrap();
        let file = entries.iter().find(|entry| !entry.is_dir()).unwrap();
        assert_eq!(directory.path, "my dir/");
        assert_eq!(file.path, "my file.md");
        let (text, cursor) = insertion(&query.prefix, directory);
        assert_eq!(text, "@\"docs/my dir/\"");
        assert_eq!(cursor, text.chars().count() - 1);
        let (text, cursor) = insertion(&query.prefix, file);
        assert_eq!(text, "@\"docs/my file.md\" ");
        assert_eq!(cursor, text.chars().count());
    }

    #[test]
    fn rank_prefers_better_then_shorter_matches() {
        let entries: Vec<Entry> = [
            "docs/approve.md",
            "src/app.rs",
            "src/",
            "src/apply/patch.rs",
        ]
        .iter()
        .map(|p| entry_for(p.trim_end_matches('/'), p.ends_with('/')))
        .collect();
        let ranked: Vec<_> = rank(&entries, "app").into_iter().map(|e| e.path).collect();
        assert_eq!(ranked[0], "src/app.rs");
        assert!(!ranked.contains(&"src/".to_string()));
        assert_eq!(rank(&entries, "").len(), 4);
        assert!(rank(&entries, "zzz").is_empty());
    }

    #[test]
    fn insertion_quotes_whitespace_and_continues_into_directories() {
        let file = |p: &str| entry_for(p, false);
        let dir = |p: &str| entry_for(p, true);
        let text = |prefix, entry| insertion(prefix, &entry).0;
        assert_eq!(text("", file("src/a.rs")), "@src/a.rs ");
        assert_eq!(insertion("~/", &dir("notes")), ("@~/notes/".into(), 9));
        assert_eq!(text("../", file("my file.md")), "@\"../my file.md\" ");
        assert_eq!(insertion("", &dir("my dir")), ("@\"my dir/\"".into(), 9));
    }

    #[test]
    fn walk_respects_ignore_files_and_skips_vcs_dirs() {
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
        for dir in [".git", ".jj/repo", "src", "target"] {
            std::fs::create_dir_all(p.join(dir)).unwrap();
        }
        for file in [
            ".gitignore",
            ".env",
            "src/main.rs",
            "target/out",
            ".jj/repo/x",
        ] {
            std::fs::write(p.join(file), "target\n").unwrap();
        }
        // A link to a directory is a directory; a link to its parent does
        // not loop.
        std::os::unix::fs::symlink(p.join("src"), p.join("linked")).unwrap();
        std::os::unix::fs::symlink(p, p.join("src/up")).unwrap();
        let walked: Vec<_> = list(&Source::Walk(p.into()))
            .unwrap()
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert_eq!(
            walked,
            [
                ".env",
                ".gitignore",
                "linked/",
                "src/",
                "src/main.rs",
                "src/up/"
            ]
        );
        let listed: Vec<_> = list(&Source::Dir(p.into()))
            .unwrap()
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert_eq!(listed, [".env", ".gitignore", "linked/", "src/", "target/"]);
        assert!(list(&Source::Dir(p.join("missing"))).is_err());
    }
}
