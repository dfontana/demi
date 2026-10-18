//! DMI-008 read-policy primitives; `ReadOnly` is not itself an authorization boundary, so
//! direct calls require a trusted caller. The opt-in `NativeReadHost` +
//! `Runtime::start_with_tools` integration routes model calls through Store grants, durable
//! intent, and result fencing; this path is currently available as a library API only.
//! Synchronous I/O must run on a bounded blocking worker.
use std::sync::atomic::{AtomicBool, Ordering};

use demi_core::native::MAX_OUTPUT_BYTES;
use serde::{Deserialize, Serialize};

use crate::{Workspace, gitignore_policy::Policy};

const MAX_FILE_BYTES: usize = 64 * 1024;
const MAX_FILES: usize = 256;
const MAX_DIRECTORIES: usize = 64;
const MAX_DIRECTORY_ENTRIES: usize = 512;
const MAX_SCAN_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    ReadFile {
        path: String,
        max_bytes: usize,
    },
    ListFiles {
        path: String,
        max_depth: usize,
    },
    Search {
        path: String,
        query: String,
        max_depth: usize,
        max_hits: usize,
    },
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Data {
    Text {
        text: String,
    },
    Files {
        paths: Vec<String>,
    },
    Matches {
        hits: Vec<Hit>,
        skipped_files: usize,
    },
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Hit {
    pub path: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Reply {
    /// Supplied by the host's durable dispatch protocol, never by a model.
    pub invocation_id: String,
    pub untrusted: bool,
    pub data: Data,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Error {
    InvalidArguments,
    Denied,
    Limit,
    Cancelled,
    Binary,
}

/// Strict read policy. No Debug/Serialize implementation: redaction tokens are private.
/// Protected/hidden paths cannot be unignored; ignore prefixes only narrow access.
pub struct ReadOnly {
    workspace: Workspace,
    ignored: Vec<String>,
    secrets: Vec<String>,
    gitignore: bool,
}

impl ReadOnly {
    /// Legacy v1: protected built-ins and explicit prefixes only; never reads `.gitignore`.
    pub fn new(
        workspace: Workspace,
        ignored: Vec<String>,
        secrets: Vec<String>,
    ) -> Result<Self, Error> {
        Self::construct(workspace, ignored, secrets, false)
    }

    /// V2: additionally applies confined, bounded `.gitignore` files on each execute.
    /// An ignored parent cannot be re-enabled by a child negation; protected paths,
    /// explicit ignores and secrets always take precedence. Policy failures fail closed.
    pub fn with_gitignore(
        workspace: Workspace,
        ignored: Vec<String>,
        secrets: Vec<String>,
    ) -> Result<Self, Error> {
        Self::construct(workspace, ignored, secrets, true)
    }

    fn construct(
        workspace: Workspace,
        ignored: Vec<String>,
        secrets: Vec<String>,
        gitignore: bool,
    ) -> Result<Self, Error> {
        if ignored.len() > 64
            || secrets.len() > 32
            || ignored.iter().any(|p| crate::validate(p).is_err())
            || secrets
                .iter()
                .any(|s| s.len() < 8 || s.len() > 2048 || s.contains('\0'))
        {
            return Err(Error::InvalidArguments);
        }
        Ok(Self {
            workspace,
            ignored,
            secrets,
            gitignore,
        })
    }

    pub fn execute(
        &self,
        invocation_id: &str,
        request: Request,
        cancelled: &AtomicBool,
    ) -> Result<Reply, Error> {
        if invocation_id.is_empty()
            || invocation_id.len() > 128
            || !invocation_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
            || self.secrets.iter().any(|s| invocation_id.contains(s))
        {
            return Err(Error::InvalidArguments);
        }
        check_cancel(cancelled)?;
        let mut policy = self
            .gitignore
            .then(|| Policy::new(&self.workspace, cancelled));
        let data = match request {
            Request::ReadFile { path, max_bytes } => {
                if max_bytes == 0 || max_bytes > MAX_FILE_BYTES {
                    return Err(Error::InvalidArguments);
                }
                Data::Text {
                    text: self.read(&path, max_bytes, &mut policy)?,
                }
            }
            Request::ListFiles { path, max_depth } => Data::Files {
                paths: self.files(&path, max_depth, cancelled, &mut policy)?,
            },
            Request::Search {
                path,
                query,
                max_depth,
                max_hits,
            } => {
                if query.is_empty()
                    || query.len() > 256
                    || query.chars().any(char::is_control)
                    || max_hits == 0
                    || max_hits > 64
                {
                    return Err(Error::InvalidArguments);
                }
                let files = self.files(&path, max_depth, cancelled, &mut policy)?;
                let mut hits = Vec::new();
                let mut skipped_files = 0;
                let mut bytes = 0;
                for path in files {
                    check_cancel(cancelled)?;
                    // Charge worst-case read size BEFORE I/O, including denied/binary files.
                    bytes += MAX_FILE_BYTES;
                    if bytes > MAX_SCAN_BYTES {
                        return Err(Error::Limit);
                    }
                    let text = match self.read(&path, MAX_FILE_BYTES, &mut policy) {
                        Ok(text) => text,
                        Err(Error::Denied | Error::Binary) => {
                            skipped_files += 1;
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    for (line, text) in text.lines().enumerate() {
                        if text.contains(&query) {
                            if hits.len() == max_hits {
                                return Err(Error::Limit);
                            }
                            // Search sanitized text, not raw secret-bearing contents.
                            let mut snippet: String = text.chars().take(200).collect();
                            if text.chars().count() > 200 {
                                snippet.push('…');
                            }
                            hits.push(Hit {
                                path: path.clone(),
                                line: line + 1,
                                text: snippet,
                            });
                        }
                    }
                }
                Data::Matches {
                    hits,
                    skipped_files,
                }
            }
        };
        check_cancel(cancelled)?;
        let reply = Reply {
            invocation_id: invocation_id.into(),
            untrusted: true,
            data,
        };
        if serde_json::to_vec(&reply).map_err(|_| Error::Limit)?.len() > MAX_OUTPUT_BYTES {
            return Err(Error::Limit);
        }
        Ok(reply)
    }

    fn read(
        &self,
        path: &str,
        max_bytes: usize,
        policy: &mut Option<Policy<'_>>,
    ) -> Result<String, Error> {
        if !self.allowed(path) {
            return Err(Error::Denied);
        }
        if let Some(policy) = policy
            && !policy.permits(path, false)?
        {
            return Err(Error::Denied);
        }
        let bytes = self
            .workspace
            .read(path, max_bytes)
            .map_err(|_| Error::Denied)?;
        let text = String::from_utf8(bytes).map_err(|_| Error::Binary)?;
        // Private-key blocks are denied entirely; stripping one line would leave key material.
        if text.contains("-----BEGIN") && text.contains("PRIVATE KEY-----") {
            return Err(Error::Denied);
        }
        let mut text = text;
        for secret in &self.secrets {
            text = text.replace(secret, "[REDACTED]");
        }
        let mut redacted = String::new();
        for line in text.split_inclusive('\n') {
            let sensitive_assignment = line.split_once(['=', ':']).is_some_and(|(key, _)| {
                let key: String = key
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .flat_map(char::to_lowercase)
                    .collect();
                [
                    "password",
                    "passwd",
                    "secret",
                    "token",
                    "apikey",
                    "privatekey",
                ]
                .iter()
                .any(|label| key.contains(label))
            });
            if sensitive_assignment {
                redacted.push_str("[REDACTED SENSITIVE LINE]");
                if line.ends_with('\n') {
                    redacted.push('\n');
                }
            } else {
                redacted.push_str(line);
            }
        }
        Ok(redacted)
    }

    /// Apply the same versioned path policy as reads, but return raw pinned bytes:
    /// redaction is a display rule and must never define an edit's before-state.
    #[cfg(target_os = "linux")]
    pub(crate) fn edit_before(
        &self,
        path: &str,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, crate::EditIdentity), Error> {
        if !self.allowed(path) {
            return Err(Error::Denied);
        }
        let cancelled = AtomicBool::new(false);
        let mut policy = self
            .gitignore
            .then(|| Policy::new(&self.workspace, &cancelled));
        if let Some(policy) = policy.as_mut()
            && !policy.permits(path, false)?
        {
            return Err(Error::Denied);
        }
        self.workspace
            .edit_snapshot(path, max_bytes)
            .map_err(|_| Error::Denied)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn edit_writer_root(&self) -> crate::Result<std::os::fd::OwnedFd> {
        self.workspace.edit_directory()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn edit_supported_mode(&self, path: &str) -> crate::Result<(u32, u32, u32)> {
        self.workspace.edit_supported_mode(path)
    }

    fn allowed(&self, path: &str) -> bool {
        if !permits_unprotected_path(path) {
            return false;
        }
        if self.secrets.iter().any(|s| path.contains(s)) {
            return false;
        }
        if self.ignored.iter().any(|p| {
            path == p
                || path
                    .strip_prefix(p)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        }) {
            return false;
        }
        true
    }

    fn files(
        &self,
        start: &str,
        max_depth: usize,
        cancelled: &AtomicBool,
        policy: &mut Option<Policy<'_>>,
    ) -> Result<Vec<String>, Error> {
        if max_depth > 8 {
            return Err(Error::InvalidArguments);
        }
        if !start.is_empty() && !self.allowed(start) {
            return Err(Error::Denied);
        }
        if let Some(policy) = policy
            && !policy.permits(start, true)?
        {
            return Err(Error::Denied);
        }
        let mut directories = vec![(start.to_owned(), 0)];
        let mut visited = 0;
        let mut files = Vec::new();
        while let Some((directory, depth)) = directories.pop() {
            check_cancel(cancelled)?;
            visited += 1;
            if visited > MAX_DIRECTORIES {
                return Err(Error::Limit);
            }
            if let Some(policy) = policy.as_mut() {
                policy.load_directory(&directory)?;
            }
            let entries = self
                .workspace
                .list(&directory, MAX_DIRECTORY_ENTRIES)
                .map_err(|_| Error::Denied)?;
            for entry in entries {
                let path = if directory.is_empty() {
                    entry.name
                } else {
                    format!("{directory}/{}", entry.name)
                };
                if !self.allowed(&path) {
                    continue;
                }
                if let Some(policy) = policy.as_mut()
                    && !policy.permits(&path, entry.directory)?
                {
                    continue;
                }
                if entry.directory {
                    if depth < max_depth {
                        if directories.len() + visited >= MAX_DIRECTORIES {
                            return Err(Error::Limit);
                        }
                        directories.push((path, depth + 1));
                    }
                } else {
                    if files.len() == MAX_FILES {
                        return Err(Error::Limit);
                    }
                    files.push(path);
                }
            }
        }
        files.sort_unstable();
        Ok(files)
    }
}

/// Shared built-in path filter for read adapters and native resources. Checks the workspace
/// relative-path grammar and excludes hidden, generated/dependency, and secret-like names in
/// every component. This is not authorization, content redaction, an owner ignore policy, or
/// a filesystem check; callers must still resolve through `Workspace` at use time.
pub fn permits_unprotected_path(path: &str) -> bool {
    crate::validate(path).is_ok()
        && !path.split('/').any(|part| {
            let name = part.to_ascii_lowercase();
            name.starts_with('.')
                || [
                    "target",
                    "node_modules",
                    "dist",
                    "vendor",
                    "id_rsa",
                    "id_ed25519",
                ]
                .contains(&name.as_str())
                || name.starts_with("credentials")
                || name.starts_with("secrets")
                || [".pem", ".key", ".p12", ".pfx", ".sqlite", ".db"]
                    .iter()
                    .any(|s| name.ends_with(s))
        })
}

pub(super) fn check_cancel(cancelled: &AtomicBool) -> Result<(), Error> {
    if cancelled.load(Ordering::Relaxed) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}
