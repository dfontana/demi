//! jj workspaces for isolated agents (DESIGN §9).
//!
//! Demi disables automatic stale recovery except for the snapshot before
//! starting work in a verified, solely used managed workspace. Queries use
//! `--ignore-working-copy`. Pinning a literal `@` and provisioning via
//! `jj workspace add` can snapshot the source checkout without recovering it.
//! Explicit deletion for a verified parked creator may run `workspace
//! update-stale` before forgetting. Other cleanup never recovers a checkout.
//! Demi deletes a directory only if it created it under the workspaces root.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use demi_protocol::agent::Diffstat;
use tokio::io::AsyncReadExt;

/// Local board identity: a verified canonical owning checkout plus the
/// filesystem identity of its `.jj/repo` directory (never a remote URL).
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// An immutable checkout path and the verified store to which it belonged
/// at binding time. A linked checkout need not be the store owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectRepository {
    pub source: String,
    pub store: BoardStore,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The directory is not inside a jj repository.
    #[error("{0} is not in a jj repository")]
    NotJj(PathBuf),
    #[error(
        "workspace {0} is stale; run `jj workspace update-stale` there, inspect any divergent commit containing unsaved edits, then retry"
    )]
    Stale(PathBuf),
    #[error("jj admission snapshot for {path} failed: {}", .detail.trim())]
    AdmissionSnapshot { path: PathBuf, detail: String },
    /// The base revset doesn't resolve to exactly one commit.
    #[error("bad base revision: {0}")]
    BadBase(String),
    #[error("jj {args} failed: {}", .stderr.trim())]
    Jj { args: String, stderr: String },
    #[error("{0}")]
    Io(std::io::Error),
    /// Refused to delete a directory Demi doesn't own.
    #[error("refusing to delete {0}: not a Demi-created workspace")]
    NotOwned(PathBuf),
    /// The recorded jj workspace name now belongs to another directory.
    #[error("jj workspace {name} is now registered at {root}; refusing to touch it")]
    NameReused { name: String, root: PathBuf },
    /// The workspace name is no longer registered in its recorded store.
    #[error("jj workspace {name} is not registered at {path}; refusing to use it")]
    NotRegistered { name: String, path: PathBuf },
    /// The workspace's recorded path resolves to a different jj store.
    #[error("jj workspace {path} belongs to store {actual}, not recorded store {expected}")]
    WrongStore {
        path: PathBuf,
        expected: PathBuf,
        actual: PathBuf,
    },
    /// The launch cwd is no longer a directory in the recorded workspace.
    #[error(
        "launch cwd {cwd} resolves to jj workspace {actual}, not recorded workspace {expected}"
    )]
    WrongWorkspaceRoot {
        cwd: PathBuf,
        expected: PathBuf,
        actual: PathBuf,
    },
}

impl Error {
    pub fn is_stale(&self) -> bool {
        matches!(self, Self::Stale(_))
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Arguments shared by every jj invocation Demi runs.
const DISPLAY_ARGS: [&str; 2] = ["--no-pager", "--color=never"];
const NO_STALE_RECOVERY: [&str; 2] = ["--config", "snapshot.auto-update-stale=false"];
const ADMISSION_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);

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
        if repo.is_dir() {
            command.current_dir(repo);
        }
        let out = command
            .arg("--repository")
            .arg(repo)
            .args(DISPLAY_ARGS)
            .args(NO_STALE_RECOVERY)
            .args(extra)
            .args(&args)
            .output()?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            if stderr.contains("working copy is stale") {
                return Err(Error::Stale(repo.to_owned()));
            }
            return Err(Error::Jj {
                args: args
                    .iter()
                    .map(|a| a.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" "),
                stderr: stderr.into_owned(),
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

    /// The jj workspace root containing `dir`.
    pub fn repo_root(&self, dir: &Path) -> Result<PathBuf> {
        let out = self
            .command()
            .args(DISPLAY_ARGS)
            .args(NO_STALE_RECOVERY)
            .args(["root", "--ignore-working-copy"])
            .current_dir(dir)
            .output()?;
        if !out.status.success() {
            return Err(Error::NotJj(dir.to_owned()));
        }
        // Strip JJ's line terminator, not whitespace that belongs to the path.
        let root = out
            .stdout
            .strip_suffix(b"\n")
            .and_then(|path| std::str::from_utf8(path).ok())
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| Error::NotJj(dir.to_owned()))?;
        Ok(root.to_owned())
    }

    /// Canonical checkout and store owner. Discover the workspace once; jj root
    /// names the current checkout, not the one containing the shared store.
    pub(crate) fn location(&self, dir: &Path) -> Result<(PathBuf, PathBuf)> {
        let root = self.repo_root(dir)?.canonicalize()?;
        let owner = Self::owning_root(&root)?;
        Ok((root, owner))
    }

    pub(crate) fn canonical_repo_root(&self, dir: &Path) -> Result<PathBuf> {
        self.location(dir).map(|(_, owner)| owner)
    }

    /// Resolve the store owner from a known checkout root (also handles legacy
    /// workspace rows that recorded a linked checkout rather than its owner).
    pub(crate) fn owning_root(root: &Path) -> Result<PathBuf> {
        let store = root.join(".jj/repo");
        let store = if store.is_file() {
            root.join(".jj").join(std::fs::read_to_string(store)?)
        } else {
            store
        };
        let store = store.canonicalize()?;
        // An alternate store (e.g. `.jj/other`) isn't the owning checkout's
        // `.jj/repo`, even if both stores have the same grandparent.
        store
            .parent()
            .and_then(Path::parent)
            .filter(|_| store.ends_with(".jj/repo"))
            .map(Path::to_path_buf)
            .ok_or_else(|| Error::NotJj(root.to_owned()))
    }

    fn verify_store(checkout: &Path, expected: &Path) -> Result<()> {
        let actual = Self::owning_root(checkout)?;
        if actual != expected {
            return Err(Error::WrongStore {
                path: checkout.to_owned(),
                expected: expected.to_owned(),
                actual,
            });
        }
        Ok(())
    }

    /// Resolve a registered jj checkout, not just a directory with a copied
    /// `.jj/repo` pointer. Queries do not snapshot the shared checkout.
    pub(crate) fn board_store(&self, cwd: &Path) -> Option<BoardStore> {
        let root = self.repo_root(cwd).ok()?.canonicalize().ok()?;
        if !cwd.canonicalize().ok()?.starts_with(&root) {
            return None;
        }
        self.registered_board_store(&root)
    }

    /// Unlike board discovery, this demands the exact canonical checkout.
    /// Do not follow a substituted symlink or promote a subdirectory.
    pub(crate) fn exact_board_store(&self, source: &Path) -> Option<BoardStore> {
        let (root, owner) = self.location(source).ok()?;
        if root != source || source.canonicalize().ok()? != source {
            return None;
        }
        let store = self.registered_board_store(&root)?;
        (Path::new(&store.root) == owner).then_some(store)
    }

    fn registered_board_store(&self, root: &Path) -> Option<BoardStore> {
        let registered = self
            .query(
                root,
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
        BoardStore::at_owner(&Self::owning_root(root).ok()?)
    }

    /// Under the store gate, require the exact checkout in the dispatch plan,
    /// never an ancestor discovered above a missing or substituted workspace.
    fn checked_source(&self, source: &Path, store_root: &Path) -> Result<PathBuf> {
        let source = std::fs::canonicalize(source)?;
        if self.repo_root(&source)?.canonicalize()? != source {
            return Err(Error::NotJj(source));
        }
        Self::verify_store(&source, store_root)?;
        Ok(source)
    }

    /// Pin a dispatch-time revset before queueing. Only an explicit or
    /// inherited `@` snapshots the source's working copy.
    pub fn pin_base(&self, source: &Path, store_root: &Path, revset: &str) -> Result<String> {
        let source = self.checked_source(source, store_root)?;
        let commit = self.resolve(&source, revset)?;
        if commit == ROOT_COMMIT {
            return Err(Error::BadBase(format!(
                "{revset} resolves to the root commit; choose a non-root base with CLI `demi agent dispatch --base <rev>` or the native `dispatch` tool's `base` argument"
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

    /// Creates from a dispatch-time pinned revision in a chosen source
    /// workspace. Callers snapshot and resolve the base before admission;
    /// this method must not move a parent workspace to `@-` or otherwise
    /// choose a later base when a queued launch eventually runs.
    /// Returns whether jj created a colocated Git worktree.
    pub fn create_from(&self, plan: &Plan, command_workspace: &Path, pin: &str) -> Result<bool> {
        let revision = pinned_revision(pin)?;
        let source = self.checked_source(command_workspace, &plan.repo)?;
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
            revision.as_ref(),
            plan.path.as_os_str(),
        ]);
        self.run(&source, &[], args)?;
        self.verify_workspace(plan)?;
        let actual_base = self.resolve(&plan.path, "@-")?;
        if actual_base != pin {
            return Err(Error::BadBase(format!(
                "created workspace has parent {actual_base}, expected pinned {pin}"
            )));
        }
        Ok(colocated)
    }

    /// Derive the currently unlanded stack without snapshotting the workspace.
    pub(crate) fn review_range(
        &self,
        path: &Path,
        dispatch_base: &str,
    ) -> Result<(String, String)> {
        let no_target = || Error::BadBase("No unique local trunk bookmark for this review".into());
        let trunk = self.query(
            path,
            [
                "log", "--no-graph", "-r", "trunk()", "-T",
                r#"commit_id ++ "\n" ++ local_bookmarks.map(|b| b.name() ++ "\t" ++ b.conflict() ++ "\n").join("") ++ remote_bookmarks.map(|b| b.name() ++ "\t" ++ b.conflict() ++ "\n").join("")"#,
            ],
        )?;
        let name = review_trunk_name(&trunk).ok_or_else(no_target)?;
        // trunk() can name a stale remote bookmark. Its corresponding local
        // bookmark, not the remote commit, is the landing boundary.
        let quoted = serde_json::to_string(name).map_err(|_| no_target())?;
        let check = format!(
            r#"commit_id ++ " " ++ conflict ++ " " ++ local_bookmarks.filter(|b| b.name() == {quoted} && !b.conflict()).len() ++ "\n""#
        );
        let base = self.query(
            path,
            [
                "log",
                "--no-graph",
                "-r",
                &format!("bookmarks(exact:{quoted})"),
                "-T",
                &check,
            ],
        )?;
        let base = base
            .trim_end()
            .strip_suffix(" false 1")
            .filter(|id| full_commit_id(id))
            .ok_or_else(no_target)?;
        let head = self.resolve(path, "@")?;
        if !full_commit_id(dispatch_base) || !full_commit_id(&head) {
            return Err(Error::BadBase(
                "Missing recorded review workspace history".into(),
            ));
        }
        let base_expr = format!("commit_id({base})");
        let dispatch_expr = format!("commit_id({dispatch_base})");
        self.resolve(path, &format!("{dispatch_expr} & ::{base_expr}"))
            .map_err(|_| {
                Error::BadBase("The workspace dispatch base is not on current local trunk".into())
            })?;
        let chain = self.query(
            path,
            [
                "log", "--no-graph", "--reversed", "-r",
                &format!("{base_expr}..commit_id({head})"), "-T",
                r#"commit_id ++ " " ++ empty ++ " " ++ conflict ++ " " ++ parents.map(|p| p.commit_id()).join(" ") ++ "\n""#,
            ],
        )?;
        let tip = review_tip(&chain, base, &head)?;
        Ok((base.to_owned(), tip.to_owned()))
    }

    /// Snapshot the working copy and return its diff from the pinned base.
    pub fn diff(&self, path: &Path, base_commit: &str) -> Result<String> {
        self.run(
            path,
            &[],
            [
                "diff",
                "--from",
                &pinned_revision(base_commit)?,
                "--to",
                "@",
                "--git",
            ],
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

    /// Verify that the recorded workspace name, concrete path, and owning
    /// jj store still identify the same workspace. Call before every launch;
    /// a missing or reused name is never replaced by a cwd-based fallback.
    pub fn verify_workspace(&self, plan: &Plan) -> Result<()> {
        if !self.registered_at_plan(plan)? {
            return Err(not_registered(plan));
        }
        self.verify_registered_workspace(plan)
    }

    /// After checking the store's registration, verify the checkout itself.
    fn verify_registered_workspace(&self, plan: &Plan) -> Result<()> {
        if std::fs::symlink_metadata(&plan.path)
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            return Err(not_registered(plan));
        }
        // --repository requires a workspace rooted at this exact directory;
        // unlike `jj root` it will not discover a parent checkout.
        let actual_name = self.query(
            &plan.path,
            [
                "workspace",
                "list",
                "-T",
                "if(current_workspace, json(name))",
            ],
        )?;
        if serde_json::from_str::<String>(&actual_name).as_deref().ok() != Some(plan.name.as_str())
        {
            return Err(not_registered(plan));
        }
        Self::verify_store(&plan.path, &plan.repo)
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

    /// Snapshot just before a turn, allowing jj's normal stale recovery. The
    /// caller holds the repo lock and has verified this owned workspace and
    /// ruled out other Demi users. Do not use for observation or cleanup.
    pub(crate) async fn snapshot_for_admission(&self, path: &Path) -> Result<()> {
        let failure = |detail: String| Error::AdmissionSnapshot {
            path: path.to_owned(),
            detail,
        };
        let mut child = tokio::process::Command::from(self.command())
            .current_dir(path)
            .arg("--repository")
            .arg(path)
            .args(DISPLAY_ARGS)
            .args([
                "--config",
                "snapshot.auto-update-stale=true",
                "util",
                "snapshot",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| failure(e.to_string()))?;
        let mut stderr = child.stderr.take().expect("piped jj stderr");
        let mut bytes = Vec::new();
        let output = tokio::time::timeout(ADMISSION_SNAPSHOT_TIMEOUT, async {
            tokio::try_join!(child.wait(), stderr.read_to_end(&mut bytes))
        })
        .await;
        let diagnostic = |reason: String| {
            let stderr = String::from_utf8_lossy(&bytes);
            if stderr.trim().is_empty() {
                failure(reason)
            } else {
                failure(format!("{reason}\n{}", stderr.trim_end()))
            }
        };
        let reason = match output {
            Ok(Ok((status, _))) if status.success() => return Ok(()),
            Ok(Ok((status, _))) => return Err(diagnostic(status.to_string())),
            Ok(Err(error)) => error.to_string(),
            Err(_) => format!(
                "timed out after {}s; jj may already have updated the working copy",
                ADMISSION_SNAPSHOT_TIMEOUT.as_secs()
            ),
        };
        // Do not leave a mutating jj process behind the repo lock.
        child
            .kill()
            .await
            .map_err(|e| diagnostic(format!("{reason}; stopping jj: {e}")))?;
        Err(diagnostic(reason))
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
    /// fails, including when the owner must reconcile a stale working copy.
    ///
    /// With `delete_dir`, the Demi-owned directory is deleted afterwards.
    pub fn forget(
        &self,
        workspaces_root: &Path,
        plan: &Plan,
        owned: bool,
        delete_dir: bool,
    ) -> Result<()> {
        self.forget_impl(workspaces_root, plan, owned, delete_dir, None)
    }

    /// The caller has fenced the parked creator and excluded every other
    /// workspace user. Explicit Delete may ask jj to recover a stale working
    /// copy, keeping any edits jj snapshots even if they land outside `@`.
    pub(crate) fn delete_parked_workspace(
        &self,
        workspaces_root: &Path,
        plan: &Plan,
        owned: bool,
        creator_cwd: &Path,
    ) -> Result<()> {
        self.forget_impl(workspaces_root, plan, owned, true, Some(creator_cwd))
    }

    fn forget_impl(
        &self,
        workspaces_root: &Path,
        plan: &Plan,
        owned: bool,
        delete_dir: bool,
        parked_creator_cwd: Option<&Path>,
    ) -> Result<()> {
        if delete_dir {
            validate_owned_path(workspaces_root, plan, owned)?;
        }
        if !self.registered_at_plan(plan)? {
            if delete_dir && !path_is_absent(&plan.path) {
                // A keep-dir forget handed the existing directory out of
                // Demi's management. Never infer ownership later from a path
                // that may have been moved or replaced; the owner can remove
                // it manually. A missing path is safe for cache-only retry.
                return Err(Error::NotOwned(plan.path.clone()));
            }
            return Ok(());
        }
        self.forget_registered(
            plan,
            !path_is_absent(&plan.path),
            delete_dir.then_some(workspaces_root),
            parked_creator_cwd,
        )
    }

    /// Unregister a workspace left behind by an interrupted create. It is
    /// removable only while jj still proves the exact recorded name, path and
    /// store; an unregistered leftover is ambiguous and is deliberately kept.
    pub fn forget_failed_create(
        &self,
        workspaces_root: &Path,
        plan: &Plan,
        delete_dir: bool,
    ) -> Result<()> {
        check_workspace_path(workspaces_root, plan)?;
        if path_is_absent(&plan.path) {
            return Ok(());
        }
        if !self.registered_at_plan(plan)? {
            return Err(Error::NotOwned(plan.path.clone()));
        }
        // Exact registration and local workspace identity are required even
        // though a failed provisioning attempt never set the owned bit.
        self.forget_registered(plan, true, delete_dir.then_some(workspaces_root), None)
    }

    fn forget_registered(
        &self,
        plan: &Plan,
        snapshot: bool,
        delete_under: Option<&Path>,
        parked_creator_cwd: Option<&Path>,
    ) -> Result<()> {
        if snapshot {
            self.verify_registered_workspace(plan)?;
            if let Err(error) = self.snapshot(&plan.path) {
                let (Some(root), Some(cwd), true) =
                    (delete_under, parked_creator_cwd, error.is_stale())
                else {
                    return Err(error);
                };
                let verify = || {
                    validate_owned_path(root, plan, true)?;
                    self.verify_workspace(plan)?;
                    self.verify_workspace_cwd(cwd, plan)
                };
                verify()?;
                // Use native recovery, not an ignore-working-copy snapshot.
                // JJ may save unsnapshotted edits in a divergent commit; we
                // neither resolve nor abandon it when forgetting the workspace.
                self.run(&plan.path, &[], ["workspace", "update-stale"])?;
                verify()?;
                self.snapshot(&plan.path)?;
            }
        }
        self.query(&plan.repo, ["workspace", "forget", plan.name.as_str()])?;
        if let Some(root) = delete_under {
            remove_dir(root, plan, true)?;
        }
        Ok(())
    }

    /// The store owner has the authority to forget this exact registration,
    /// even if the registered checkout itself was manually removed.
    fn registered_at_plan(&self, plan: &Plan) -> Result<bool> {
        Self::verify_store(&plan.repo, &plan.repo)?;
        let out = self.query(
            &plan.repo,
            [
                "workspace",
                "list",
                "-T",
                r#""[" ++ json(name) ++ "," ++ json(root.absolute()) ++ "]\n""#,
            ],
        )?;
        for line in out.lines() {
            let (name, root) = serde_json::from_str::<(String, PathBuf)>(line)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
            if name == plan.name {
                if !root.is_absolute() || canonical(&root) != canonical(&plan.path) {
                    return Err(Error::NameReused { name, root });
                }
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn not_registered(plan: &Plan) -> Error {
    Error::NotRegistered {
        name: plan.name.clone(),
        path: plan.path.clone(),
    }
}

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

/// `path` with symlinks resolved in its longest existing ancestor, so a
/// deleted directory still compares equal to jj's resolved record of it
/// (jj stores roots resolved; macOS `/var` is a symlink to `/private/var`).
fn canonical(path: &Path) -> PathBuf {
    crate::util::canonical_with_missing_tail(path).unwrap_or_else(|| path.to_owned())
}

// jj's virtual root in the Git backend.
const ROOT_COMMIT: &str = "0000000000000000000000000000000000000000";

/// A stored pin is an ID, not a revset symbol (even a full hex ID can name a bookmark).
fn pinned_revision(id: &str) -> Result<String> {
    if !full_commit_id(id) || id == ROOT_COMMIT {
        return Err(Error::BadBase(
            "workspace plan has an invalid pinned commit ID".into(),
        ));
    }
    Ok(format!("commit_id({id})"))
}

fn full_commit_id(id: &str) -> bool {
    id.len() == 40 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn review_trunk_name(output: &str) -> Option<&str> {
    let mut lines = output.lines();
    if !full_commit_id(lines.next()?) {
        return None;
    }
    let mut name = None;
    for line in lines {
        let candidate = line.strip_suffix("\tfalse")?;
        if candidate.is_empty()
            || candidate.chars().any(char::is_control)
            || name.is_some_and(|chosen| chosen != candidate)
        {
            return None;
        }
        name = Some(candidate);
    }
    name
}

fn review_tip<'a>(chain: &'a str, base: &str, head: &str) -> Result<&'a str> {
    let invalid = || {
        Error::BadBase(
            "Review needs a linear, conflict-free stack based on current local trunk".into(),
        )
    };
    let mut parent = base;
    let mut tip = None;
    for line in chain.lines() {
        let mut columns = line.split(' ');
        let (Some(commit), Some(empty), Some("false"), Some(actual_parent), None) = (
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
        ) else {
            return Err(invalid());
        };
        if actual_parent != parent || !full_commit_id(commit) || !matches!(empty, "true" | "false")
        {
            return Err(invalid());
        }
        if empty == "false" {
            tip = Some(commit);
        }
        parent = commit;
    }
    if !chain.is_empty() && parent != head {
        return Err(invalid());
    }
    tip.ok_or_else(|| Error::BadBase("No recorded unlanded changes to review".into()))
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

/// Deletes the directory only when Demi created it under `workspaces_root`.
pub fn remove_dir(workspaces_root: &Path, plan: &Plan, owned: bool) -> Result<()> {
    validate_owned_path(workspaces_root, plan, owned)?;
    match std::fs::remove_dir_all(&plan.path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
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

pub fn plan(workspaces_root: &Path, repo: &Path, id: &str, jj_name: String) -> Plan {
    Plan {
        repo: repo.to_owned(),
        path: workspaces_root.join(repo_slug(repo)).join(id),
        name: jj_name,
    }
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
    fn review_skips_only_trailing_empty_commits_and_rejects_unverified_history() {
        let base = "a".repeat(40);
        let tip = "b".repeat(40);
        let head = "c".repeat(40);
        let prefix = format!("{tip} false false {base}\n");
        assert_eq!(review_tip(&prefix, &base, &tip).unwrap(), tip);
        assert_eq!(
            review_tip(&format!("{prefix}{head} true false {tip}\n"), &base, &head).unwrap(),
            tip
        );
        assert!(review_tip(&format!("{prefix}{head} true true {tip}\n"), &base, &head).is_err());
        assert!(
            review_tip(
                &format!("{prefix}{head} false false {tip} {base}\n"),
                &base,
                &head
            )
            .is_err()
        );
        assert!(review_tip(&prefix, &base, &head).is_err());
        assert!(
            review_tip(&format!("{head} true false {base}\n"), &base, &head)
                .unwrap_err()
                .to_string()
                .contains("No recorded unlanded")
        );
    }

    #[test]
    fn review_trunk_must_name_one_unconflicted_bookmark() {
        let id = "b".repeat(40);
        assert_eq!(
            review_trunk_name(&format!("{id}\nmain\tfalse\nmain\tfalse\n")),
            Some("main")
        );
        assert_eq!(
            review_trunk_name(&format!("{id}\nmain\tfalse\nother\tfalse\n")),
            None
        );
        assert_eq!(review_trunk_name(&format!("{id}\nmain\ttrue\n")), None);
        assert_eq!(review_trunk_name(&format!("{id}\n{id}\n")), None);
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
    fn plan_paths_and_names() {
        let p = plan(
            Path::new("/ws"),
            Path::new("/code/demi"),
            "w1",
            "demi-scout".into(),
        );
        assert_eq!(p.name, "demi-scout");
        assert_eq!(
            p.path,
            Path::new("/ws")
                .join(repo_slug(Path::new("/code/demi")))
                .join("w1")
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
