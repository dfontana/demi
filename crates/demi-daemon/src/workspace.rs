//! jj workspaces for isolated agents (DESIGN §9).
//!
//! Every jj command sets `snapshot.auto-update-stale=false`. Queries against
//! the owner's repo use `--ignore-working-copy`, so Demi never snapshots the
//! owner's own working copy; diffs run inside the agent's workspace so they
//! see its unsnapshotted edits. Demi deletes a directory only if it created
//! it and it lies under the workspaces root.
//!
//! One exception: `jj workspace add` must run with a working copy (jj 0.46
//! fails it under `--ignore-working-copy`), so creating a non-nested
//! workspace snapshots the owner's working copy, as any jj command would.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use demi_protocol::agent::Diffstat;
use demi_protocol::workspace::KeptEdits;

/// Local board identity: a verified canonical owning checkout plus the
/// filesystem identity of its `.jj/repo` directory (never a remote URL).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BoardStore {
    pub root: String,
    pub device: i64,
    pub inode: i64,
}

impl BoardStore {
    pub(crate) fn at_owner(owner: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let root = owner.to_str()?.to_owned();
        if root.chars().any(char::is_control) {
            return None;
        }
        let stat = owner.join(".jj/repo").metadata().ok()?;
        stat.is_dir().then_some(Self {
            root,
            device: stat.dev() as i64,
            inode: stat.ino() as i64,
        })
    }
}

#[derive(Debug)]
pub enum Error {
    /// The directory is not inside a jj repository.
    NotJj(PathBuf),
    /// The base revset doesn't resolve to exactly one commit.
    BadBase(String),
    Jj {
        args: String,
        stderr: String,
    },
    Io(std::io::Error),
    /// Refused to delete a directory Demi doesn't own.
    NotOwned(PathBuf),
    /// The recorded jj workspace name now belongs to another directory.
    NameReused {
        name: String,
        root: PathBuf,
    },
    /// The workspace name is no longer registered in its recorded store.
    NotRegistered {
        name: String,
        path: PathBuf,
    },
    /// The workspace's recorded path resolves to a different jj store.
    WrongStore {
        path: PathBuf,
        expected: PathBuf,
        actual: PathBuf,
    },
    /// The launch cwd is no longer a directory in the recorded workspace.
    WrongWorkspaceRoot {
        cwd: PathBuf,
        expected: PathBuf,
        actual: PathBuf,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotJj(p) => write!(f, "{} is not in a jj repository", p.display()),
            Error::BadBase(m) => write!(f, "bad base revision: {m}"),
            Error::Jj { args, stderr } => write!(f, "jj {args} failed: {}", stderr.trim()),
            Error::Io(e) => write!(f, "{e}"),
            Error::NotOwned(p) => write!(
                f,
                "refusing to delete {}: not a Demi-created workspace",
                p.display()
            ),
            Error::NameReused { name, root } => write!(
                f,
                "jj workspace {name} is now registered at {}; refusing to touch it",
                root.display()
            ),
            Error::NotRegistered { name, path } => write!(
                f,
                "jj workspace {name} is not registered at {}; refusing to use it",
                path.display()
            ),
            Error::WrongStore {
                path,
                expected,
                actual,
            } => write!(
                f,
                "jj workspace {} belongs to store {}, not recorded store {}",
                path.display(),
                actual.display(),
                expected.display()
            ),
            Error::WrongWorkspaceRoot {
                cwd,
                expected,
                actual,
            } => write!(
                f,
                "launch cwd {} resolves to jj workspace {}, not recorded workspace {}",
                cwd.display(),
                actual.display(),
                expected.display()
            ),
        }
    }
}

impl std::error::Error for Error {}

/// What jj 0.46 prints when another workspace rewrote this workspace's
/// working-copy commit.
const STALE_MARKER: &str = "working copy is stale";

impl Error {
    /// The command failed because the workspace's working copy is stale.
    pub fn is_stale(&self) -> bool {
        matches!(self, Error::Jj { stderr, .. } if stderr.contains(STALE_MARKER))
    }

    /// The operation a stale working copy was last updated at: jj 0.46 says
    /// "(not updated since operation <id>)".
    pub fn stale_op(&self) -> Option<String> {
        let Error::Jj { stderr, .. } = self else {
            return None;
        };
        let rest = stderr.split("not updated since operation ").nth(1)?;
        let op: String = rest.chars().take_while(char::is_ascii_hexdigit).collect();
        (!op.is_empty()).then_some(op)
    }
}

/// The command, run in the workspace, that brings back exactly the unsaved
/// files of `kept`: `jj restore --from <commit> --into @ <paths>`.
pub fn restore_command(kept: &KeptEdits) -> String {
    let paths: Vec<String> = kept.files.iter().map(|p| fileset_arg(p)).collect();
    format!(
        "jj restore --from {} --into @ {}",
        kept.commit,
        paths.join(" ")
    )
}

/// A repo-relative path as a shell-safe jj fileset argument.
fn fileset_arg(path: &str) -> String {
    let plain = !path.starts_with('-')
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/-".contains(c));
    if plain {
        return path.to_owned();
    }
    let fileset = format!(
        "root-file:\"{}\"",
        path.replace('\\', "\\\\").replace('"', "\\\"")
    );
    format!("'{}'", fileset.replace('\'', r"'\''"))
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Arguments shared by every jj invocation Demi runs.
const FIXED_ARGS: [&str; 4] = [
    "--no-pager",
    "--color=never",
    "--config",
    "snapshot.auto-update-stale=false",
];

/// The default base: the target repo's trunk.
pub(crate) const DEFAULT_BASE: &str = "trunk()";

/// How to run jj: the program and any environment overrides (tests point
/// `JJ_CONFIG` and `HOME` at temporary files).
#[derive(Debug, Clone)]
pub struct Jj {
    pub program: PathBuf,
    pub env: Vec<(String, String)>,
}

impl Default for Jj {
    fn default() -> Self {
        Jj {
            program: "jj".into(),
            env: Vec::new(),
        }
    }
}

impl Jj {
    fn command(&self) -> Command {
        let mut c = Command::new(&self.program);
        c.envs(self.env.iter().map(|(k, v)| (k, v)));
        c
    }

    /// Runs jj with Demi's fixed options and returns stdout.
    fn run<I, S>(&self, repo: &Path, extra: &[&str], args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<_> = args.into_iter().map(|a| a.as_ref().to_owned()).collect();
        let mut command = self.command();
        // Paths jj prints (`diff --name-only`) are relative to the cwd.
        if repo.is_dir() {
            command.current_dir(repo);
        }
        let out = command
            .arg("--repository")
            .arg(repo)
            .args(FIXED_ARGS)
            .args(extra)
            .args(&args)
            .output()?;
        if !out.status.success() {
            return Err(Error::Jj {
                args: args
                    .iter()
                    .map(|a| a.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" "),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Read-only query against a repo: never snapshot its working copy.
    fn query<I, S>(&self, repo: &Path, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.run(repo, &["--ignore-working-copy"], args)
    }

    fn root_output(&self, dir: &Path) -> Result<Vec<u8>> {
        let out = self
            .command()
            .args(FIXED_ARGS)
            .args(["root", "--ignore-working-copy"])
            .current_dir(dir)
            .output()?;
        if !out.status.success() {
            return Err(Error::NotJj(dir.to_owned()));
        }
        Ok(out.stdout)
    }

    /// The jj repository root containing `dir`.
    pub fn repo_root(&self, dir: &Path) -> Result<PathBuf> {
        Ok(PathBuf::from(
            String::from_utf8_lossy(&self.root_output(dir)?).trim(),
        ))
    }

    /// Canonical owning root, shared by all workspaces of a repository.
    /// jj root names the current workspace; .jj/repo is either the owning
    /// repository directory or a pointer relative to .jj (jj 0.46).
    pub(crate) fn canonical_repo_root(&self, dir: &Path) -> Result<PathBuf> {
        Self::owning_root(&self.repo_root(dir)?)
    }

    fn owning_store(root: &Path) -> Result<PathBuf> {
        let store = root.join(".jj/repo");
        let store = if store.is_file() {
            root.join(".jj")
                .join(std::fs::read_to_string(store)?.trim())
        } else {
            store
        };
        Ok(std::fs::canonicalize(store)?)
    }

    fn owning_root(root: &Path) -> Result<PathBuf> {
        Self::owning_store(root)?
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .ok_or_else(|| Error::NotJj(root.to_owned()))
    }

    /// Resolve a registered jj checkout, not just a directory with a copied
    /// `.jj/repo` pointer. Queries do not snapshot the shared checkout.
    pub(crate) fn board_store(&self, cwd: &Path) -> Option<BoardStore> {
        let output = self.root_output(cwd).ok()?;
        let root =
            Path::new(std::str::from_utf8(output.strip_suffix(b"\n").unwrap_or(&output)).ok()?);
        let root = root.canonicalize().ok()?;
        if !cwd.canonicalize().ok()?.starts_with(&root) {
            return None;
        }
        let registered = self
            .query(
                &root,
                [
                    "workspace",
                    "list",
                    "-T",
                    "if(current_workspace, root.absolute())",
                ],
            )
            .ok()?;
        if !Path::new(&registered).is_absolute()
            || Path::new(&registered).canonicalize().ok()? != root
        {
            return None;
        }
        // Do not round a pointer to an unsupported alternate store (e.g.
        // `.jj/other`) into the neighbouring `.jj/repo` identity.
        let store = Self::owning_store(&root).ok()?;
        if !store.ends_with(".jj/repo") {
            return None;
        }
        BoardStore::at_owner(store.parent()?.parent()?)
    }

    /// Identify the exact workspace and owning jj store for a feature review.
    pub(crate) fn review_workspace(&self, dir: &Path) -> Result<(PathBuf, PathBuf)> {
        let invalid_path = || {
            Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "review requires an absolute UTF-8 jj workspace path without control characters",
            ))
        };
        let checked = |path: &Path| {
            path.is_absolute()
                && path
                    .to_str()
                    .is_some_and(|s| !s.chars().any(char::is_control))
        };
        if !checked(dir) {
            return Err(invalid_path());
        }
        let output = self.root_output(dir)?;
        let bytes = output.strip_suffix(b"\n").unwrap_or(&output);
        let root = Path::new(std::str::from_utf8(bytes).map_err(|_| invalid_path())?);
        if !checked(root) {
            return Err(invalid_path());
        }
        let root = root.canonicalize()?;
        let owner = Self::owning_root(&root)?;
        if !checked(&root) || !checked(&owner) {
            return Err(invalid_path());
        }
        // `jj git root` supports colocated and internal Git backends, but
        // refuses a jj repository backed by another store implementation.
        self.query(&root, ["git", "root"])?;
        Ok((root, owner))
    }

    /// Resolve the admission-time base before queuing. Validate even a bad
    /// base without mutating the source; an explicit or inherited `@` pins
    /// the snapshotted working copy. Other revsets use their committed value.
    pub fn pin_base(&self, source: &Path, revset: &str) -> Result<String> {
        let source = std::fs::canonicalize(source)?;
        let root = std::fs::canonicalize(self.repo_root(&source)?)?;
        if source != root {
            return Err(Error::NotJj(source));
        }
        let commit = self.resolve(&source, revset)?;
        let root_commit = self.resolve(&source, "root()")?;
        if commit == root_commit {
            return Err(Error::BadBase(format!(
                "{revset} resolves to the root commit; choose a non-root base with CLI `demi dispatch --base <rev>` or the native `dispatch` tool's `base` argument"
            )));
        }
        if revset.trim() == "@" {
            self.snapshot(&source)?;
            self.resolve(&source, "@")
        } else {
            Ok(commit)
        }
    }

    /// Resolves a revset to exactly one commit id.
    pub fn resolve(&self, repo: &Path, revset: &str) -> Result<String> {
        let out = self.query(
            repo,
            [
                "log",
                "--no-graph",
                "-r",
                revset,
                "-T",
                r#"commit_id ++ "\n""#,
            ],
        )?;
        let ids: Vec<&str> = out.lines().filter(|l| !l.is_empty()).collect();
        match ids.as_slice() {
            [one] => Ok((*one).to_owned()),
            [] => Err(Error::BadBase(format!("{revset} matches no commit"))),
            _ => Err(Error::BadBase(format!(
                "{revset} matches {} commits",
                ids.len()
            ))),
        }
    }

    /// Validate an immutable review pair and count changed paths without
    /// updating the working copy or resolving any user-provided revset.
    pub fn review_pair(&self, repo: &Path, base: &str, tip: &str) -> Result<u32> {
        fn full_id(id: &str) -> bool {
            id.len() == 40
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }
        if !full_id(base)
            || !full_id(tip)
            || base == "0000000000000000000000000000000000000000"
            || tip == "0000000000000000000000000000000000000000"
            || base == tip
        {
            return Err(Error::BadBase(
                "review endpoints must be distinct lowercase full commit IDs".into(),
            ));
        }
        for id in [base, tip] {
            let out = self.query(
                repo,
                [
                    "log",
                    "--no-graph",
                    "-r",
                    id,
                    "-T",
                    r#"commit_id ++ " " ++ conflict ++ "\n""#,
                ],
            )?;
            let mut lines = out.lines();
            let Some(line) = lines.next() else {
                return Err(Error::BadBase(format!("commit {id} does not resolve")));
            };
            let mut fields = line.split_whitespace();
            if fields.next() != Some(id) {
                return Err(Error::BadBase(format!(
                    "commit {id} does not resolve to itself"
                )));
            }
            if fields.next() != Some("false") {
                return Err(Error::BadBase(format!("commit {id} has conflicts")));
            }
            if lines.next().is_some() {
                return Err(Error::BadBase(format!("commit {id} is ambiguous")));
            }
        }
        let out = self.query(
            repo,
            [
                "diff",
                "--from",
                base,
                "--to",
                tip,
                "-T",
                r#"status ++ "\n""#,
            ],
        )?;
        u32::try_from(out.lines().filter(|line| !line.is_empty()).count())
            .map_err(|_| Error::BadBase("review diff has too many paths".into()))
    }

    /// Verify every commit between the pin and the tip, including interior
    /// conflicts/merge parents that aren't visible in the endpoint diff.
    pub(crate) fn review_lineage(&self, repo: &Path, base: &str, tip: &str) -> Result<()> {
        if [base, tip].iter().any(|id| {
            id.len() != 40
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }) || base == tip
        {
            return Err(Error::BadBase("expected distinct full commit IDs".into()));
        }
        let range = format!("{base}..{tip}");
        let log = self.query(
            repo,
            [
                "log", "--no-graph", "-r", &range, "-T",
                r#"commit_id ++ " " ++ conflict ++ " " ++ parents.map(|p| p.commit_id()).join(" ") ++ "\n""#,
            ],
        )?;
        let mut parents = std::collections::HashMap::new();
        for line in log.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            let [id, "false", parent] = fields.as_slice() else {
                return Err(Error::BadBase(format!(
                    "commit {} must have one parent and no conflicts",
                    fields.first().unwrap_or(&"<unknown>")
                )));
            };
            parents.insert(*id, *parent);
        }
        let mut current = tip;
        while current != base {
            current = parents.remove(current).ok_or_else(|| {
                Error::BadBase("lead tip does not descend directly from the pinned base".into())
            })?;
        }
        if !parents.is_empty() {
            return Err(Error::BadBase(
                "review range contains commits outside the lead lineage".into(),
            ));
        }
        Ok(())
    }

    /// Creates from a dispatch-time pinned revision in a chosen source
    /// workspace. Callers snapshot and resolve the base before admission;
    /// this method must not move a parent workspace to `@-` or otherwise
    /// choose a later base when a queued launch eventually runs.
    pub fn create_from(&self, plan: &Plan, command_workspace: &Path) -> Result<Created> {
        let source = std::fs::canonicalize(command_workspace)?;
        let source_root = std::fs::canonicalize(self.repo_root(&source)?)?;
        if source_root != source {
            return Err(Error::NotJj(command_workspace.to_owned()));
        }
        let actual_store = Self::owning_root(&source_root)?;
        let expected_store = Self::owning_root(&plan.repo)?;
        if actual_store != expected_store {
            return Err(Error::WrongStore {
                path: source_root,
                expected: expected_store,
                actual: actual_store,
            });
        }
        let base_commit = self.resolve(&source, &plan.base)?;
        let root_commit = self.resolve(&source, "root()")?;
        if base_commit == root_commit {
            return Err(Error::BadBase(format!(
                "{} resolves to the root commit; choose a non-root base with CLI `demi dispatch --base <rev>` or the native `dispatch` tool's `base` argument",
                plan.base
            )));
        }
        if let Some(parent) = plan.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let colocated = plan.repo.join(".git").exists();
        let mut args: Vec<&OsStr> = vec!["workspace".as_ref(), "add".as_ref()];
        if colocated {
            args.push("--colocate".as_ref());
        }
        args.extend([
            "--name".as_ref(),
            plan.name.as_ref(),
            "-r".as_ref(),
            base_commit.as_ref(),
            plan.path.as_os_str(),
        ]);
        self.run(&source, &[], args)?;
        self.verify_workspace(plan)?;
        let actual_base = self.resolve(&plan.path, "@-")?;
        if actual_base != base_commit {
            return Err(Error::BadBase(format!(
                "created workspace has parent {actual_base}, expected pinned {base_commit}"
            )));
        }
        Ok(Created {
            base_commit,
            colocated,
        })
    }

    /// Snapshot the working copy and return its diff from the pinned base.
    pub fn diff(&self, path: &Path, base_commit: &str) -> Result<String> {
        self.run(
            path,
            &[],
            ["diff", "--from", base_commit, "--to", "@", "--git"],
        )
    }

    /// Snapshot the working copy and return its diff with line counts.
    pub(crate) fn diff_with_stat(
        &self,
        path: &Path,
        base_commit: &str,
    ) -> Result<(String, Diffstat)> {
        let diff = self.diff(path, base_commit)?;
        let stat = count(&diff);
        Ok((diff, stat))
    }

    /// Files changed, lines added and removed since the base.
    pub fn diffstat(&self, path: &Path, base_commit: &str) -> Result<Diffstat> {
        Ok(self.diff_with_stat(path, base_commit)?.1)
    }

    /// Names of the repository's jj workspaces.
    pub fn workspace_names(&self, repo: &Path) -> Result<Vec<String>> {
        let out = self.query(repo, ["workspace", "list", "-T", r#"name ++ "\n""#])?;
        Ok(out
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// `None` when the working copy is fresh (it is snapshotted); when stale,
    /// the operation it was last updated at, from jj's error (empty if jj
    /// didn't name one).
    pub fn stale_since(&self, path: &Path) -> Result<Option<String>> {
        match self.snapshot(path) {
            Ok(()) => Ok(None),
            Err(e) if e.is_stale() => Ok(Some(e.stale_op().unwrap_or_default())),
            Err(e) => Err(e),
        }
    }

    /// `jj workspace update-stale` in the workspace jj knows as `name`.
    ///
    /// When the stale working copy had edits that were never snapshotted,
    /// jj 0.46 snapshots them on top of the workspace's old working-copy
    /// commit as a new visible commit beside the fresh `@` ("Concurrent
    /// modification detected"). It keeps the old commit's change id, so
    /// after a rebase it is divergent with the new `@`, and after a
    /// squash-out it still carries the files the owner already took.
    ///
    /// Callers hold the repository lock so the before/after head queries
    /// see only this update. The kept commit is a new visible head (not a
    /// working copy) whose change id is the old working-copy commit's, read
    /// at the stale operation; its unsaved files are its diff from that old
    /// commit. Returns `None` when nothing unsaved was kept.
    pub fn update_stale(
        &self,
        path: &Path,
        name: &str,
        stale_op: &str,
    ) -> Result<Option<KeptEdits>> {
        let wc = format!("{name}@");
        let old = if stale_op.is_empty() {
            None
        } else {
            self.query(
                path,
                [
                    "--at-op",
                    stale_op,
                    "log",
                    "--no-graph",
                    "-r",
                    &wc,
                    "-T",
                    r#"change_id ++ " " ++ commit_id"#,
                ],
            )
            .ok()
            .and_then(|l| {
                l.trim()
                    .split_once(' ')
                    .map(|(c, k)| (c.to_owned(), k.to_owned()))
            })
        };
        let heads = |jj: &Self| {
            jj.query(
                path,
                [
                    "log",
                    "--no-graph",
                    "-r",
                    "visible_heads() ~ working_copies()",
                    "-T",
                    r#"commit_id ++ " " ++ change_id ++ "\n""#,
                ],
            )
        };
        let before = heads(self)?;
        let before: Vec<&str> = before.lines().filter_map(|l| l.split(' ').next()).collect();
        self.run(path, &[], ["workspace", "update-stale"])?;
        let after = heads(self)?;
        let Some(commit) = after
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(commit, _)| !before.contains(commit))
            .find(|(_, change)| old.as_ref().is_none_or(|(c, _)| c == change))
            .map(|(commit, _)| commit.to_owned())
        else {
            return Ok(None);
        };
        let diff = match &old {
            Some((_, old_commit)) => self.query(
                path,
                ["diff", "--name-only", "--from", old_commit, "--to", &commit],
            )?,
            None => self.query(path, ["diff", "--name-only", "-r", &commit])?,
        };
        let paths: Vec<String> = diff
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        if paths.is_empty() {
            return Ok(None);
        }
        Ok(Some(KeptEdits {
            commit: commit.chars().take(12).collect(),
            files: paths,
        }))
    }

    /// Verify that the recorded workspace name, concrete path, and owning
    /// jj store still identify the same workspace. Call before every launch;
    /// a missing or reused name is never replaced by a cwd-based fallback.
    pub fn verify_workspace(&self, plan: &Plan) -> Result<()> {
        if std::fs::symlink_metadata(&plan.path)
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return Err(Error::NotRegistered {
                name: plan.name.clone(),
                path: plan.path.clone(),
            });
        }
        let out = self.query(
            &plan.repo,
            [
                "workspace",
                "list",
                "-T",
                r#"name ++ "\t" ++ root.absolute() ++ "\n""#,
            ],
        )?;
        let registered = out
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .find_map(|(name, root)| (name == plan.name).then(|| PathBuf::from(root)));
        let Some(root) = registered else {
            return Err(Error::NotRegistered {
                name: plan.name.clone(),
                path: plan.path.clone(),
            });
        };
        if canonical(&root) != canonical(&plan.path) {
            return Err(Error::NameReused {
                name: plan.name.clone(),
                root,
            });
        }
        let actual_root = std::fs::canonicalize(self.repo_root(&plan.path)?)?;
        if actual_root != std::fs::canonicalize(&plan.path)? {
            return Err(Error::NotRegistered {
                name: plan.name.clone(),
                path: plan.path.clone(),
            });
        }
        let actual_name = self.query(
            &actual_root,
            [
                "workspace",
                "list",
                "-T",
                r#"if(current_workspace, name ++ "\n")"#,
            ],
        )?;
        if actual_name.trim_end_matches('\n') != plan.name {
            return Err(Error::NotRegistered {
                name: plan.name.clone(),
                path: plan.path.clone(),
            });
        }
        let actual_store = Self::owning_root(&actual_root)?;
        let expected_store = Self::owning_root(&plan.repo)?;
        if actual_store != expected_store {
            return Err(Error::WrongStore {
                path: actual_root,
                expected: expected_store,
                actual: actual_store,
            });
        }
        Ok(())
    }

    /// Verify that an agent cwd has not been redirected through a symlink or
    /// nested `.jj` repository since placement. The cwd must still resolve to
    /// the exact recorded workspace root, not merely its owning store.
    pub fn verify_workspace_cwd(&self, cwd: &Path, plan: &Plan) -> Result<()> {
        let expected = std::fs::canonicalize(&plan.path)?;
        let cwd = std::fs::canonicalize(cwd)?;
        if !cwd.starts_with(&expected) {
            return Err(Error::WrongWorkspaceRoot {
                cwd: cwd.clone(),
                expected: expected.clone(),
                actual: cwd,
            });
        }
        let actual = std::fs::canonicalize(self.repo_root(&cwd)?)?;
        if actual != expected {
            return Err(Error::WrongWorkspaceRoot {
                cwd,
                expected,
                actual,
            });
        }
        Ok(())
    }

    /// Records the workspace's current files in its working-copy commit.
    pub fn snapshot(&self, path: &Path) -> Result<()> {
        self.run(path, &[], ["util", "snapshot"]).map(drop)
    }

    /// Forgets the jj workspace (and its git worktree, if colocated).
    ///
    /// The recorded name must still be registered at the recorded path: a
    /// forgotten name may since have been reused by an unrelated workspace,
    /// which must never be forgotten. A name no longer registered is already
    /// forgotten; an existing directory is then outside Demi's disposal
    /// authority and is left to the owner.
    ///
    /// An existing registered directory is snapshotted first, so unsaved
    /// agent edits survive as a visible commit; the forget refuses if that
    /// fails. A stale Demi-owned workspace is updated instead, and edits jj
    /// then kept in a separate commit are returned.
    ///
    /// With `delete_dir`, the Demi-owned directory is deleted afterwards.
    pub fn forget(
        &self,
        workspaces_root: &Path,
        plan: &Plan,
        owned: bool,
        delete_dir: bool,
    ) -> Result<Option<KeptEdits>> {
        if delete_dir {
            check_owned(workspaces_root, plan, owned)?;
        }
        if !self.registered_at_plan(plan)? {
            if delete_dir && !path_is_absent(&plan.path) {
                // A keep-dir forget handed the existing directory out of
                // Demi's management. Never infer ownership later from a path
                // that may have been moved or replaced; the owner can remove
                // it manually. A missing path is safe for cache-only retry.
                return Err(Error::NotOwned(plan.path.clone()));
            }
            return Ok(None);
        }
        if plan.path.exists() {
            self.verify_workspace(plan)?;
        }
        let kept = if plan.path.exists() {
            match self.snapshot(&plan.path) {
                Ok(()) => None,
                // A stale Demi-owned workspace: updating it keeps unsaved
                // edits as a visible commit, which is all the snapshot was for.
                Err(e) if owned && e.is_stale() => {
                    let op = e.stale_op().unwrap_or_default();
                    self.update_stale(&plan.path, &plan.name, &op)?
                }
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        self.query(&plan.repo, ["workspace", "forget", plan.name.as_str()])?;
        if delete_dir {
            remove_dir(workspaces_root, plan, owned)?;
        }
        Ok(kept)
    }

    /// Unregister a workspace left behind by an interrupted create. It is
    /// removable only while jj still proves the exact recorded name, path and
    /// store; an unregistered leftover is ambiguous and is deliberately kept.
    pub fn forget_failed_create(
        &self,
        workspaces_root: &Path,
        plan: &Plan,
        delete_dir: bool,
    ) -> Result<Option<KeptEdits>> {
        check_workspace_path(workspaces_root, plan)?;
        if !plan.path.exists() {
            return Ok(None);
        }
        if !self.registered_at_plan(plan)? {
            return Err(Error::NotOwned(plan.path.clone()));
        }
        self.verify_workspace(plan)?;
        let kept = match self.snapshot(&plan.path) {
            Ok(()) => None,
            Err(error) if error.is_stale() => {
                let op = error.stale_op().unwrap_or_default();
                self.update_stale(&plan.path, &plan.name, &op)?
            }
            Err(error) => return Err(error),
        };
        self.query(&plan.repo, ["workspace", "forget", plan.name.as_str()])?;
        if delete_dir {
            // Exact jj registration and store identity above is the evidence
            // that this unowned, failed-create path is a Demi provisioning
            // artifact. Keep the usual containment/symlink checks as well.
            remove_dir(workspaces_root, plan, true)?;
        }
        Ok(kept)
    }

    /// Whether `plan.name` is a registered jj workspace, refusing when that
    /// name now belongs to a workspace at another path.
    fn registered_at_plan(&self, plan: &Plan) -> Result<bool> {
        let out = self.query(
            &plan.repo,
            [
                "workspace",
                "list",
                "-T",
                r#"name ++ "\t" ++ root.absolute() ++ "\n""#,
            ],
        )?;
        let Some(root) = out
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .find_map(|(name, root)| (name == plan.name).then(|| PathBuf::from(root)))
        else {
            return Ok(false);
        };
        if canonical(&root) != canonical(&plan.path) {
            return Err(Error::NameReused {
                name: plan.name.clone(),
                root,
            });
        }
        Ok(true)
    }
}

/// `path` with symlinks resolved in its longest existing ancestor, so a
/// deleted directory still compares equal to jj's resolved record of it
/// (jj stores roots resolved; macOS `/var` is a symlink to `/private/var`).
pub(crate) fn path_is_absent(path: &Path) -> bool {
    matches!(
        std::fs::symlink_metadata(path),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            )
    )
}

fn canonical(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut base = path;
    loop {
        if let Ok(resolved) = std::fs::canonicalize(base) {
            return rest.iter().rev().fold(resolved, |p, c| p.join(c));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                base = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The directory must be strictly inside the workspaces root by plain path
/// components, under a parent that resolves inside the root, and not itself a
/// symlink. This is checked before jj is allowed to create it as well as before
/// an existing Demi-owned workspace is used or deleted.
fn check_workspace_path(workspaces_root: &Path, plan: &Plan) -> Result<()> {
    let inside = plan.path.strip_prefix(workspaces_root).is_ok_and(|rest| {
        rest.components().next().is_some()
            && rest
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
    });
    let safe_parent = plan
        .path
        .parent()
        .is_some_and(|p| canonical(p).starts_with(canonical(workspaces_root)));
    let symlink = std::fs::symlink_metadata(&plan.path).is_ok_and(|m| m.file_type().is_symlink());
    if !inside || !safe_parent || symlink {
        return Err(Error::NotOwned(plan.path.clone()));
    }
    Ok(())
}

/// Validate the not-yet-created path before passing it to `jj workspace add`.
pub(crate) fn validate_create_path(workspaces_root: &Path, plan: &Plan) -> Result<()> {
    check_workspace_path(workspaces_root, plan)?;
    if std::fs::symlink_metadata(&plan.path).is_ok() {
        return Err(Error::NotOwned(plan.path.clone()));
    }
    Ok(())
}

/// Validate an active workspace's ownership boundary before launching an
/// agent in it.
pub(crate) fn validate_owned_path(workspaces_root: &Path, plan: &Plan, owned: bool) -> Result<()> {
    check_workspace_path(workspaces_root, plan)?;
    if !owned {
        return Err(Error::NotOwned(plan.path.clone()));
    }
    Ok(())
}

fn check_owned(workspaces_root: &Path, plan: &Plan, owned: bool) -> Result<()> {
    validate_owned_path(workspaces_root, plan, owned)
}

/// Deletes the directory only when Demi created it under `workspaces_root`.
pub fn remove_dir(workspaces_root: &Path, plan: &Plan, owned: bool) -> Result<()> {
    check_owned(workspaces_root, plan, owned)?;
    match std::fs::remove_dir_all(&plan.path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// A workspace's cache directory, `<cache root>/<workspace id>`, or `None`
/// when the id is not one plain path component.
pub(crate) fn cache_dir(cache_root: &Path, workspace_id: &str) -> Option<PathBuf> {
    let mut components = Path::new(workspace_id).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) if name == workspace_id => {
            Some(cache_root.join(name))
        }
        _ => None,
    }
}

/// Deletes a Demi-owned workspace's cache directory, which Demi created at
/// `<cache root>/<workspace id>`. Never follows a symlink out of the root.
/// Tools leave read-only directories in caches (Go's module cache is
/// `0555`), so a refused delete makes the cache's own directories
/// owner-writable and tries once more. An I/O error names the path.
pub(crate) fn remove_cache_dir(cache_root: &Path, workspace_id: &str, owned: bool) -> Result<()> {
    let Some(dir) = cache_dir(cache_root, workspace_id).filter(|_| owned) else {
        return Err(Error::NotOwned(cache_root.join(workspace_id)));
    };
    let at = |e: std::io::Error| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", dir.display()),
        ))
    };
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() => {
            if let Err(e) = std::fs::remove_dir_all(&dir) {
                if e.kind() != std::io::ErrorKind::PermissionDenied {
                    return Err(at(e));
                }
                make_dirs_writable(&dir);
                std::fs::remove_dir_all(&dir).map_err(at)?;
            }
        }
        Ok(_) => std::fs::remove_file(&dir).map_err(at)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(at(e)),
    }
    Ok(())
}

/// Adds owner `rwx` to `dir` and every directory below it, without
/// following symlinks. Best effort: errors surface in the retried delete.
fn make_dirs_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let mode = meta.permissions().mode();
    if mode & 0o700 != 0o700 {
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode | 0o700));
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            make_dirs_writable(&entry.path());
        }
    }
}

/// FNV-1a: a stable, dependency-free short hash for directory names.
fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5u32, |h, b| {
        (h ^ u32::from(*b)).wrapping_mul(0x0100_0193)
    })
}

/// `<repo name>-<hash of its path>`, so repos with the same name don't collide.
pub(crate) fn repo_slug(repo: &Path) -> String {
    let name: String = repo
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".into())
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{name}-{:08x}", fnv1a(repo.as_os_str().as_encoded_bytes()))
}

/// What Demi will create, decided before any external work so the registry
/// row can be written first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub repo: PathBuf,
    pub path: PathBuf,
    /// The jj workspace name, `demi-<agent name>` (see [`jj_name`]).
    pub name: String,
    pub base: String,
}

/// Longest agent-name part of a workspace name.
const NAME_SLUG_MAX: usize = 32;

/// An agent name as a jj workspace name part: lowercase `[a-z0-9-]`, other
/// runs collapsed to one `-`, trimmed, at most 32 characters.
pub(crate) fn name_slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_matches('-').chars().take(NAME_SLUG_MAX).collect();
    slug.trim_end_matches('-').to_owned()
}

/// `demi-<agent name slug>`, or `demi-<id>` when the name has no usable
/// characters. When the repo already has that workspace, six characters of
/// the lowercase id are appended (`demi-scout-k3f9a2`).
pub fn jj_name(agent_name: &str, id: &str, existing: &[String]) -> String {
    let id = id.to_lowercase();
    let slug = match name_slug(agent_name) {
        s if s.is_empty() => id.clone(),
        s => s,
    };
    let name = format!("demi-{slug}");
    if !existing.contains(&name) {
        return name;
    }
    let tail: String = id
        .chars()
        .skip(id.chars().count().saturating_sub(6))
        .collect();
    format!("{name}-{tail}")
}

pub fn plan(
    workspaces_root: &Path,
    repo: &Path,
    id: &str,
    jj_name: String,
    base: Option<&str>,
) -> Plan {
    Plan {
        repo: repo.to_owned(),
        path: workspaces_root.join(repo_slug(repo)).join(id),
        name: jj_name,
        base: base.unwrap_or(DEFAULT_BASE).to_owned(),
    }
}

/// A created workspace. `base_commit` pins the diff base even if trunk moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    pub base_commit: String,
    /// Whether a git worktree was made alongside (colocated repos).
    pub colocated: bool,
}

/// Counts files and +/- lines. `---`/`+++` are headers only before a file's
/// first hunk; inside hunks they are content.
fn count(git_diff: &str) -> Diffstat {
    let mut d = Diffstat {
        files: 0,
        added: 0,
        removed: 0,
    };
    let mut in_hunk = false;
    for line in git_diff.lines() {
        if line.starts_with("diff --git ") {
            d.files += 1;
            in_hunk = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
        } else if in_hunk && line.starts_with('+') {
            d.added += 1;
        } else if in_hunk && line.starts_with('-') {
            d.removed += 1;
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_pair_rejects_noncanonical_or_repeated_ids_before_running_jj() {
        let jj = Jj::default();
        let repo = Path::new("/does/not/need/to/exist");
        for (base, tip) in [
            ("abc", "def"),
            (
                "A000000000000000000000000000000000000000",
                "b000000000000000000000000000000000000000",
            ),
            (
                "0000000000000000000000000000000000000000",
                "b000000000000000000000000000000000000000",
            ),
            (
                "a000000000000000000000000000000000000000",
                "a000000000000000000000000000000000000000",
            ),
        ] {
            assert!(matches!(
                jj.review_pair(repo, base, tip),
                Err(Error::BadBase(_))
            ));
        }
    }

    #[test]
    fn slugs_are_stable_and_distinct() {
        let a = repo_slug(Path::new("/home/u/code/demi"));
        assert_eq!(a, repo_slug(Path::new("/home/u/code/demi")));
        assert!(a.starts_with("demi-") && a.len() == "demi-".len() + 8);
        assert_ne!(a, repo_slug(Path::new("/home/u/other/demi")));
        assert!(repo_slug(Path::new("/x/my repo!")).starts_with("my_repo_-"));
        assert!(repo_slug(Path::new("/")).starts_with("root-"));
    }

    #[test]
    fn cache_dirs_are_one_component_under_the_root_and_only_owned_ones_go() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cache/ws");
        assert_eq!(cache_dir(&root, "w1"), Some(root.join("w1")));
        for bad in ["", ".", "..", "a/b", "/abs", "../x"] {
            assert_eq!(cache_dir(&root, bad), None, "{bad}");
        }
        let dir = root.join("w1");
        std::fs::create_dir_all(dir.join("target/debug")).unwrap();
        std::fs::write(dir.join("target/debug/x"), "x").unwrap();
        // Not owned, or not one component: refused, nothing deleted.
        let outside = temp.path().join("precious");
        std::fs::create_dir_all(&outside).unwrap();
        assert!(matches!(
            remove_cache_dir(&root, "w1", false),
            Err(Error::NotOwned(_))
        ));
        assert!(matches!(
            remove_cache_dir(&root, "../../precious", true),
            Err(Error::NotOwned(_))
        ));
        assert!(dir.exists() && outside.exists());
        // A symlink in the root is removed, not followed.
        std::os::unix::fs::symlink(&outside, root.join("w2")).unwrap();
        remove_cache_dir(&root, "w2", true).unwrap();
        assert!(!root.join("w2").exists() && outside.exists());
        remove_cache_dir(&root, "w1", true).unwrap();
        assert!(!dir.exists() && root.exists());
        // Already gone is fine.
        remove_cache_dir(&root, "w1", true).unwrap();
        // Read-only directories inside (Go's module cache) are deleted too.
        use std::os::unix::fs::PermissionsExt;
        let ro = root.join("w3/go/pkg/mod/x@v1");
        std::fs::create_dir_all(&ro).unwrap();
        std::fs::write(ro.join("f.go"), "x").unwrap();
        for d in [ro.as_path(), ro.parent().unwrap()] {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        remove_cache_dir(&root, "w3", true).unwrap();
        assert!(!root.join("w3").exists());
    }

    #[test]
    fn plan_paths_and_names() {
        let p = plan(
            Path::new("/ws"),
            Path::new("/code/demi"),
            "w1",
            "demi-scout".into(),
            None,
        );
        assert_eq!(p.name, "demi-scout");
        assert_eq!(p.base, DEFAULT_BASE);
        assert_eq!(
            p.path,
            Path::new("/ws")
                .join(repo_slug(Path::new("/code/demi")))
                .join("w1")
        );
        assert_eq!(
            plan(
                Path::new("/ws"),
                Path::new("/r"),
                "w2",
                "n".into(),
                Some("main")
            )
            .base,
            "main"
        );
    }

    #[test]
    fn workspace_names_follow_the_agent_name() {
        assert_eq!(name_slug("Scout"), "scout");
        assert_eq!(name_slug("  Fix the API: v2!! "), "fix-the-api-v2");
        assert_eq!(name_slug("a__b--c"), "a-b-c");
        assert_eq!(name_slug("Ünïcode café"), "n-code-caf");
        assert_eq!(name_slug("!!!"), "");
        let long = name_slug(&"abcdefghij-".repeat(5));
        assert!(long.len() <= 32 && !long.ends_with('-'), "{long}");
        assert_eq!(long, "abcdefghij-abcdefghij-abcdefghij");

        assert_eq!(jj_name("Scout", "K3F9A2XY", &[]), "demi-scout");
        assert_eq!(jj_name("???", "K3F9A2XY", &[]), "demi-k3f9a2xy");
        let taken = vec!["default".to_owned(), "demi-scout".to_owned()];
        assert_eq!(jj_name("scout", "AB12K3F9A2", &taken), "demi-scout-k3f9a2");
        assert_eq!(jj_name("scout", "Ab1", &taken), "demi-scout-ab1");
    }

    #[test]
    fn stale_errors_name_their_operation_and_restore_commands_quote_paths() {
        let e = Error::Jj {
            args: "diff".into(),
            stderr: "Error: The working copy is stale (not updated since operation 8735ce837c8c).\nHint: …".into(),
        };
        assert!(e.is_stale());
        assert_eq!(e.stale_op().as_deref(), Some("8735ce837c8c"));
        let kept = KeptEdits {
            commit: "3174e3ba91c4".into(),
            files: vec!["src/a.rs".into(), "my file's \"x\".txt".into(), "-n".into()],
        };
        assert_eq!(
            restore_command(&kept),
            r#"jj restore --from 3174e3ba91c4 --into @ src/a.rs 'root-file:"my file'\''s \"x\".txt"' 'root-file:"-n"'"#
        );
    }

    #[test]
    fn review_lineage_checks_every_parent_and_interior_conflict() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let config = temp.path().join("jj.toml");
        std::fs::write(
            &config,
            "[user]\nname = 'Demi test'\nemail = 'test@example.invalid'\n",
        )
        .unwrap();
        let jj = Jj {
            env: vec![
                ("JJ_CONFIG".into(), config.to_str().unwrap().into()),
                ("HOME".into(), temp.path().to_str().unwrap().into()),
            ],
            ..Jj::default()
        };
        // Initializing a disposable store does not target the project checkout.
        let output = jj
            .command()
            .current_dir(&repo)
            .args(FIXED_ARGS)
            .args(["git", "init"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
        let run = |args: &[&str]| jj.run(&repo, &[], args).unwrap();
        let current = || jj.resolve(&repo, "@").unwrap();
        let file = repo.join("text");
        std::fs::write(&file, "base\n").unwrap();
        jj.snapshot(&repo).unwrap();
        let base = current();
        run(&["new", "-m", "left"]);
        std::fs::write(&file, "left\n").unwrap();
        jj.snapshot(&repo).unwrap();
        let left = current();
        run(&["new", "-m", "linear"]);
        let linear_tip = current();
        jj.review_lineage(&repo, &base, &linear_tip).unwrap();

        run(&["new", &base, "-m", "right"]);
        std::fs::write(&file, "right\n").unwrap();
        jj.snapshot(&repo).unwrap();
        let right = current();
        assert!(jj.review_lineage(&repo, &right, &linear_tip).is_err());
        run(&["new", &left, &right, "-m", "conflicting interior merge"]);
        run(&["new", "-m", "resolved tip"]);
        std::fs::write(&file, "resolved\n").unwrap();
        jj.snapshot(&repo).unwrap();
        let resolved = current();
        assert_eq!(jj.review_pair(&repo, &base, &resolved).unwrap(), 1);
        assert!(jj.review_lineage(&repo, &base, &resolved).is_err());
    }

    #[test]
    fn counts_git_diff_lines() {
        let d = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,2 +1,2 @@\n-a\n--- removed dashes\n+b\n+c\ndiff --git a/y b/y\nnew file mode 100644\n--- /dev/null\n+++ b/y\n@@ -0,0 +1 @@\n+++ added pluses\n";
        assert_eq!(
            count(d),
            Diffstat {
                files: 2,
                added: 3,
                removed: 2
            }
        );
    }
}
