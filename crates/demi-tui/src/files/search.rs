use std::cmp::Reverse;
use std::collections::VecDeque;
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use super::{Anchor, Entry, Page, SearchSpec};

const WALK_LIMIT: usize = 50_000;
const MATCH_LIMIT: usize = 100;
const QUERY_LIMIT: usize = 4096;
// Keep Nucleo's per-match work and its u16 scoring arithmetic bounded.
const FUZZY_LIMIT: usize = 1024;

#[derive(Default)]
pub(crate) struct SearchCache {
    listing: Option<Listing>,
}

struct Listing {
    dir: PathBuf,
    spelled_dir: PathBuf,
    shallow: bool,
    limited: bool,
    entries: Vec<Entry>,
}

struct Scope<'a> {
    dir: PathBuf,
    spelled_dir: PathBuf,
    prefix: String,
    tail: &'a str,
}

impl SearchCache {
    pub(crate) fn search(
        &mut self,
        spec: &SearchSpec,
        cancelled: impl Fn() -> bool,
    ) -> Result<Page, String> {
        self.search_with_limit(spec, &cancelled, WALK_LIMIT)
    }

    pub(super) fn search_with_limit(
        &mut self,
        spec: &SearchSpec,
        cancelled: &impl Fn() -> bool,
        walk_limit: usize,
    ) -> Result<Page, String> {
        check_cancel(cancelled)?;
        if spec.query.len() > QUERY_LIMIT {
            return Err("Path query is too long".into());
        }
        if !can_spell(&spec.query)
            || excluded(Path::new(&spec.query))
            || (spec.query.starts_with('~') && spec.query != "~" && !spec.query.starts_with("~/"))
            || spec.query.starts_with("~//")
        {
            return Ok(Page::default());
        }
        let scope = Scope::resolve(spec, cancelled)?;
        if scope.tail.contains('/') && scope.tail.split('/').any(|part| matches!(part, "." | ".."))
        {
            return Ok(Page::default());
        }
        let explicit_self = scope.tail.is_empty() && !spec.query.is_empty();
        let directories_only = spec.directories_only || scope.tail.ends_with('/');
        let needle = scope.tail.trim_end_matches('/');

        // Literal probes aren't subject to discovery ignores or the entry cap.
        // Don't probe a suffix of a directory component that didn't resolve.
        check_cancel(cancelled)?;
        let exact = if !needle.is_empty() && !scope.tail.contains('/') {
            literal_metadata(&scope.dir.join(needle))?
                .filter(|m| m.is_dir() || (!directories_only && m.is_file()))
                .map(|m| child_entry(needle, m.is_dir()))
        } else {
            None
        };

        check_cancel(cancelled)?;
        // Canonical paths keep '.' / '..' and symlink aliases from enabling a
        // recursive scan of home, its ancestors, or the filesystem root.
        let shallow = scope.dir.parent().is_none()
            || spec.home.as_ref().is_some_and(|home| {
                home.starts_with(&scope.dir)
                    || home
                        .canonicalize()
                        .is_ok_and(|home| home.starts_with(&scope.dir))
            });
        // Aliases to the same directory can be subject to different ignore
        // rules. Reuse a listing only for the same physical and spelled root.
        if !self.listing.as_ref().is_some_and(|found| {
            found.dir == scope.dir
                && found.spelled_dir == scope.spelled_dir
                && found.shallow == shallow
        }) {
            self.listing = Some(Listing::scan(
                scope.dir,
                scope.spelled_dir,
                shallow,
                walk_limit,
                cancelled,
            )?);
        }
        let listing = self.listing.as_ref().expect("current listing");
        let (matches, more_matches) = rank(
            &listing.entries,
            exact.as_ref(),
            needle,
            directories_only,
            MATCH_LIMIT - usize::from(explicit_self),
            cancelled,
        )?;
        let mut rows = Vec::with_capacity(matches.len() + usize::from(explicit_self));
        if explicit_self {
            rows.push(Entry {
                path: scope.prefix.clone(),
            });
        }
        rows.extend(matches.into_iter().map(|entry| {
            // A literal leading tilde from a bare relative search must not
            // become a home alias when inserted or opened with Tab.
            let prefix = if scope.prefix.is_empty() && entry.path.starts_with('~') {
                "./"
            } else {
                scope.prefix.as_str()
            };
            Entry {
                path: format!("{prefix}{}", entry.path),
            }
        }));
        Ok(Page {
            needs_choice: rows.len() > 1 && (spec.query.is_empty() || scope.tail.contains('/')),
            rows,
            has_self: explicit_self,
            limited: listing.limited || more_matches,
        })
    }
}

impl<'a> Scope<'a> {
    fn resolve(spec: &'a SearchSpec, cancelled: &impl Fn() -> bool) -> Result<Self, String> {
        let query = match spec.query.as_str() {
            "~" => "~/",
            ".." => "../",
            query => query,
        };
        let (base, rest, mut prefix) = if let Some(rest) = query.strip_prefix('/') {
            (Path::new("/"), rest, "/".into())
        } else if let Some(rest) = query.strip_prefix("~/") {
            let home = spec.home.as_deref().ok_or("Home folder is unavailable")?;
            let prefix = if spec.anchor == Anchor::Absolute {
                directory_prefix(home)?
            } else {
                "~/".into()
            };
            (home, rest, prefix)
        } else {
            let cwd = &spec.cwd;
            let prefix = match spec.anchor {
                Anchor::Relative => String::new(),
                Anchor::Launch => match spec
                    .home
                    .as_ref()
                    .and_then(|home| cwd.strip_prefix(home).ok())
                {
                    Some(rest) if rest.as_os_str().is_empty() => "~/".into(),
                    Some(rest) => format!("~/{}", directory_prefix(rest)?),
                    None => directory_prefix(cwd)?,
                },
                Anchor::Absolute => directory_prefix(cwd)?,
            };
            (cwd.as_path(), query, prefix)
        };
        if !base.is_absolute() || excluded(base) {
            return Err("Path search has no usable starting folder".into());
        }
        // Never substitute a wider root if the starting directory disappeared
        // or a typed directory is a file, inaccessible, or a broken link.
        let mut dir = canonical(base)?;
        if !dir.is_dir() {
            return Err("Path search has no usable starting folder".into());
        }
        reject_excluded(&dir)?;
        let mut tail = rest;
        while let Some((component, next)) = tail.split_once('/') {
            check_cancel(cancelled)?;
            if !component.is_empty() {
                let path = dir.join(component);
                match literal_metadata(&path)? {
                    Some(m) if m.is_dir() => dir = path,
                    Some(_) => return Err(path_error(&path, "not a folder")),
                    None => break,
                }
            }
            tail = next;
        }
        dir = canonical(&dir)?;
        reject_excluded(&dir)?;
        let resolved = &rest[..rest.len() - tail.len()];
        prefix.push_str(resolved);
        if !can_spell(&prefix) {
            return Err("Path cannot be written as an @ reference".into());
        }
        Ok(Self {
            dir,
            spelled_dir: base.join(resolved),
            prefix,
            tail,
        })
    }
}

impl Listing {
    fn scan(
        dir: PathBuf,
        spelled_dir: PathBuf,
        shallow: bool,
        walk_limit: usize,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Self, String> {
        // Read raw entries so ignored and unrepresentable names count against
        // the budget too. `Walk::next` can internally skip arbitrarily many
        // such entries before returning, with no opportunity to cancel.
        let mut ignore = WalkBuilder::new("/")
            .hidden(false)
            .require_git(false)
            .build_matchers()
            .pop()
            .expect("one ignore root");
        let relative = dir.strip_prefix("/").expect("absolute scan directory");
        let spelled = ignore
            .normalize(&spelled_dir)
            .filter(|spelled| spelled != relative);
        let mut ignored = |path: &Path, is_dir| {
            ignore.matched(relative.join(path), is_dir).is_ignore()
                || spelled
                    .as_ref()
                    .is_some_and(|spelled| ignore.matched(spelled.join(path), is_dir).is_ignore())
        };
        let mut entries = Vec::new();
        let mut limited = shallow;
        let mut remaining = walk_limit;
        let mut pending = VecDeque::new();
        // An exact ignored directory is still selectable; discovery inside it
        // must not evade ignores on either side of an explicitly typed alias.
        if !ignored(Path::new(""), true) {
            pending.push_back((dir.clone(), PathBuf::new()));
        }
        'scan: while let Some((folder, parent)) = pending.pop_front() {
            check_cancel(cancelled)?;
            let read = match fs::read_dir(&folder) {
                Ok(read) => read,
                Err(error) if parent.as_os_str().is_empty() => {
                    return Err(path_error(&folder, error));
                }
                Err(_) => continue,
            };
            let mut read = read;
            loop {
                check_cancel(cancelled)?;
                if remaining == 0 {
                    limited = true;
                    break 'scan;
                }
                let Some(entry) = read.next() else { break };
                remaining -= 1;
                let Ok(entry) = entry else { continue };
                let name = entry.file_name();
                let Some(name) = name.to_str().filter(|name| can_spell(name)) else {
                    continue;
                };
                if excluded(Path::new(name)) {
                    continue;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = parent.join(name);
                if ignored(&path, kind.is_dir()) {
                    continue;
                }
                if kind.is_dir() && !shallow {
                    pending.push_back((entry.path(), path.clone()));
                }
                // Explicitly linked directories are usable results, but a
                // discovered symlink never queues another directory to scan.
                let is_dir = if kind.is_symlink() {
                    let Ok(Some(target)) = literal_metadata(&entry.path()) else {
                        continue;
                    };
                    if !target.is_dir() && !target.is_file() {
                        continue;
                    }
                    target.is_dir()
                } else if kind.is_dir() || kind.is_file() {
                    kind.is_dir()
                } else {
                    continue;
                };
                entries.push(child_entry(
                    path.to_str().expect("checked components"),
                    is_dir,
                ));
            }
        }
        Ok(Self {
            dir,
            spelled_dir,
            shallow,
            limited,
            entries,
        })
    }
}

fn rank<'a>(
    entries: &'a [Entry],
    exact: Option<&'a Entry>,
    needle: &str,
    directories_only: bool,
    limit: usize,
    cancelled: &impl Fn() -> bool,
) -> Result<(Vec<&'a Entry>, bool), String> {
    type Ranked<'a> = (Reverse<(u8, u16)>, usize, usize, &'a str, &'a Entry);
    let mut scores: Vec<Ranked<'a>> = Vec::new();
    let atom = (1..=FUZZY_LIMIT).contains(&needle.len()).then(|| {
        Atom::new(
            needle,
            CaseMatching::Smart,
            Normalization::Smart,
            AtomKind::Fuzzy,
            false,
        )
    });
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    let mut buf = Vec::new();
    for (literal, entry) in exact
        .into_iter()
        .map(|entry| (true, entry))
        .chain(entries.iter().map(|entry| (false, entry)))
    {
        check_cancel(cancelled)?;
        let path = entry.path.trim_end_matches('/');
        if (directories_only && !entry.is_dir())
            || (!literal && exact.is_some_and(|entry| entry.path.trim_end_matches('/') == path))
        {
            continue;
        }
        let score = if path == needle {
            (2, 0)
        } else if path.rsplit('/').next() == Some(needle) {
            (1, 0)
        } else if let Some(atom) = &atom {
            let Some(score) = atom.score(Utf32Str::new(path, &mut buf), &mut matcher) else {
                continue;
            };
            (0, score)
        } else if needle.is_empty() {
            (0, 0)
        } else {
            continue;
        };
        scores.push((
            Reverse(score),
            path.bytes().filter(|&ch| ch == b'/').count(),
            if needle.is_empty() { 0 } else { path.len() },
            entry.path.as_str(),
            entry,
        ));
    }
    let compare =
        |a: &Ranked<'a>, b: &Ranked<'a>| (&a.0, a.1, a.2, a.3).cmp(&(&b.0, b.1, b.2, b.3));
    let limited = scores.len() > limit;
    if limited {
        scores.select_nth_unstable_by(limit, compare);
        scores.truncate(limit);
    }
    scores.sort_unstable_by(compare);
    check_cancel(cancelled)?;
    Ok((
        scores
            .into_iter()
            .map(|(_, _, _, _, entry)| entry)
            .collect(),
        limited,
    ))
}

fn child_entry(path: &str, dir: bool) -> Entry {
    Entry {
        path: if dir { format!("{path}/") } else { path.into() },
    }
}

fn can_spell(text: &str) -> bool {
    !text
        .chars()
        .any(|ch| ch == '"' || crate::literal::inline_control(ch))
}

fn directory_prefix(path: &Path) -> Result<String, String> {
    let path = path.to_str().ok_or("Path is not UTF-8")?;
    Ok(format!("{}/", path.trim_end_matches('/')))
}

fn excluded(path: &Path) -> bool {
    path.components()
        .any(|part| part.as_os_str() == ".git" || part.as_os_str() == ".jj")
}

fn reject_excluded(path: &Path) -> Result<(), String> {
    if excluded(path) {
        Err("Version-control internals are excluded from path search".into())
    } else {
        Ok(())
    }
}

fn canonical(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize().map_err(|error| path_error(path, error))
}

fn literal_metadata(path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_symlink() => {
            let target = canonical(path)?;
            reject_excluded(&target)?;
            fs::metadata(target)
                .map(Some)
                .map_err(|error| path_error(path, error))
        }
        Ok(m) => Ok(Some(m)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(path_error(path, error)),
    }
}

fn path_error(path: &Path, error: impl std::fmt::Display) -> String {
    format!(
        "{}: {error}",
        crate::literal::safe_inline(&path.to_string_lossy())
    )
}

fn check_cancel(cancelled: &impl Fn() -> bool) -> Result<(), String> {
    if cancelled() {
        Err("Path search superseded".into())
    } else {
        Ok(())
    }
}
