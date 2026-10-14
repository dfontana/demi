//! One-execution, confined `.gitignore` policy. No ambient ignore discovery or pathname I/O.
use std::{collections::HashMap, sync::atomic::AtomicBool};

use ignore::{
    Match,
    gitignore::{Gitignore, GitignoreBuilder},
};

use crate::{
    TargetState, Workspace,
    readonly::{Error, check_cancel},
};

const MAX_POLICY_FILE: usize = 16 * 1024;
const MAX_POLICY_TOTAL: usize = 128 * 1024;
const MAX_POLICY_PROBES: usize = 64;
const MAX_POLICY_LINES: usize = 1024;
const MAX_POLICY_LINE: usize = 4096;

/// Directory matchers are constructed at most once per operation, never shared across calls.
/// Policy errors use `Limit` (not `Denied`): search may skip a denied content file, but
/// must propagate *every* policy failure, including malformed or unreadable policy.
pub(super) struct Policy<'a> {
    workspace: &'a Workspace,
    cancelled: &'a AtomicBool,
    directories: HashMap<String, Option<Gitignore>>,
    bytes: usize,
    lines: usize,
}

impl<'a> Policy<'a> {
    pub(super) fn new(workspace: &'a Workspace, cancelled: &'a AtomicBool) -> Self {
        Self {
            workspace,
            cancelled,
            directories: HashMap::new(),
            bytes: 0,
            lines: 0,
        }
    }

    pub(super) fn load_directory(&mut self, directory: &str) -> Result<(), Error> {
        if self.directories.contains_key(directory) {
            return Ok(());
        }
        check_cancel(self.cancelled)?;
        if self.directories.len() == MAX_POLICY_PROBES {
            return Err(Error::Limit);
        }
        let path = if directory.is_empty() {
            ".gitignore".to_owned()
        } else {
            format!("{directory}/.gitignore")
        };
        let matcher = match self.workspace.inspect(&path).map_err(|_| Error::Limit)? {
            TargetState::Missing => None,
            TargetState::Regular { size } => {
                let size = usize::try_from(size).map_err(|_| Error::Limit)?;
                if size > MAX_POLICY_FILE || self.bytes + size > MAX_POLICY_TOTAL {
                    return Err(Error::Limit);
                }
                // Read re-resolves the path; races fail closed on error or overgrowth.
                let raw = self
                    .workspace
                    .read(&path, MAX_POLICY_FILE)
                    .map_err(|_| Error::Limit)?;
                self.bytes += raw.len();
                if self.bytes > MAX_POLICY_TOTAL || raw.contains(&0) {
                    return Err(Error::Limit);
                }
                let text = std::str::from_utf8(&raw).map_err(|_| Error::Limit)?;
                let mut builder =
                    GitignoreBuilder::new(if directory.is_empty() { "." } else { directory });
                builder.allow_unclosed_class(false);
                for (index, line) in text.split('\n').enumerate() {
                    check_cancel(self.cancelled)?;
                    let line = line.strip_suffix('\r').unwrap_or(line);
                    let line = if index == 0 {
                        line.strip_prefix('\u{feff}').unwrap_or(line)
                    } else {
                        line
                    };
                    if line.len() > MAX_POLICY_LINE {
                        return Err(Error::Limit);
                    }
                    if !line.is_empty() {
                        self.lines += 1; // Count comments too, not just compiled patterns.
                        if self.lines > MAX_POLICY_LINES {
                            return Err(Error::Limit);
                        }
                    }
                    builder.add_line(None, line).map_err(|_| Error::Limit)?;
                }
                Some(builder.build().map_err(|_| Error::Limit)?)
            }
        };
        self.directories.insert(directory.to_owned(), matcher);
        Ok(())
    }

    /// Check each parent *before* a child: a later negation cannot resurrect an
    /// excluded directory. A nested policy takes precedence over ancestor policy;
    /// within each matcher the last matching line wins.
    pub(super) fn permits(&mut self, path: &str, is_dir: bool) -> Result<bool, Error> {
        if path.is_empty() {
            self.load_directory("")?;
            return Ok(true);
        }
        let mut parent = "";
        let mut parents = Vec::new();
        for part in path.split('/') {
            self.load_directory(parent)?;
            parents.push(parent.to_owned());
            let end = parent.len() + usize::from(!parent.is_empty()) + part.len();
            // Path is validated by ReadOnly before this call; slicing is on component boundaries.
            let component = &path[..end];
            let component_is_dir = end != path.len() || is_dir;
            let mut decision = Match::None;
            for directory in &parents {
                if let Some(Some(matcher)) = self.directories.get(directory) {
                    let matched = matcher.matched(component, component_is_dir);
                    if !matched.is_none() {
                        decision = matched;
                    }
                }
            }
            if decision.is_ignore() {
                return Ok(false);
            }
            parent = component;
            // No policy inside the final file or directory unless traversed later.
        }
        Ok(true)
    }
}
