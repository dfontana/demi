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
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// The default base: the target repo's trunk.
pub const DEFAULT_BASE: &str = "trunk()";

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
        let out = self
            .command()
            .arg("--repository")
            .arg(repo)
            .args([
                "--no-pager",
                "--color=never",
                "--config",
                "snapshot.auto-update-stale=false",
            ])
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

    /// The jj repository root containing `dir`.
    pub fn repo_root(&self, dir: &Path) -> Result<PathBuf> {
        let out = self
            .command()
            .args([
                "--config",
                "snapshot.auto-update-stale=false",
                "root",
                "--ignore-working-copy",
                "--no-pager",
                "--color=never",
            ])
            .current_dir(dir)
            .output()?;
        if !out.status.success() {
            return Err(Error::NotJj(dir.to_owned()));
        }
        Ok(PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
    }

    /// Canonical owning root, shared by all workspaces of a repository.
    /// jj root names the current workspace; .jj/repo is either the owning
    /// repository directory or a pointer relative to .jj (jj 0.46).
    pub fn canonical_repo_root(&self, dir: &Path) -> Result<PathBuf> {
        let root = self.repo_root(dir)?;
        let store = root.join(".jj/repo");
        let store = if store.is_file() {
            root.join(".jj")
                .join(std::fs::read_to_string(store)?.trim())
        } else {
            store
        };
        let store = std::fs::canonicalize(store)?;
        store
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .ok_or_else(|| Error::NotJj(dir.to_owned()))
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

    /// Creates the workspace at `plan.path`. Colocated repos (a `.git` at the
    /// root) also get a git worktree, for tools that expect one.
    pub fn create(&self, plan: &Plan) -> Result<Created> {
        self.create_from(plan, &plan.repo)
    }

    /// Creates in the same repository but from a chosen existing workspace.
    /// Nested dispatch uses the parent's workspace so jj never advances the
    /// owner's checkout while creating the child.
    pub fn create_from(&self, plan: &Plan, command_workspace: &Path) -> Result<Created> {
        let base_commit = self.resolve(command_workspace, &plan.base)?;
        let root_commit = self.resolve(command_workspace, "root()")?;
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
        self.run(command_workspace, &[], args)?;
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
    pub fn diff_with_stat(&self, path: &Path, base_commit: &str) -> Result<(String, Diffstat)> {
        let diff = self.diff(path, base_commit)?;
        let stat = count(&diff);
        Ok((diff, stat))
    }

    /// Files changed, lines added and removed since the base.
    pub fn diffstat(&self, path: &Path, base_commit: &str) -> Result<Diffstat> {
        Ok(self.diff_with_stat(path, base_commit)?.1)
    }

    /// Snapshot a parent workspace, create its next working-copy commit and
    /// return the now-frozen previous commit (`@-`) for a nested child.
    pub fn freeze_parent(&self, path: &Path) -> Result<String> {
        self.run(path, &[], ["new"])?;
        self.resolve(path, "@-")
    }

    /// Records the workspace's current files in its working-copy commit.
    pub fn snapshot(&self, path: &Path) -> Result<()> {
        self.run(path, &[], ["util", "snapshot"]).map(drop)
    }

    /// Forgets the jj workspace (and its git worktree, if colocated). An
    /// existing directory is snapshotted first so unsaved agent edits survive
    /// as a visible commit; that snapshot must succeed before deleting.
    pub fn forget(
        &self,
        workspaces_root: &Path,
        plan: &Plan,
        owned: bool,
        delete_dir: bool,
    ) -> Result<()> {
        if delete_dir {
            check_owned(workspaces_root, plan, owned)?;
        }
        if plan.path.exists() {
            let snapshot = self.snapshot(&plan.path);
            if delete_dir {
                snapshot?;
            }
        }
        self.run(
            &plan.repo,
            &["--ignore-working-copy"],
            ["workspace", "forget", plan.name.as_str()],
        )?;
        if delete_dir {
            remove_dir(workspaces_root, plan, owned)?;
        }
        Ok(())
    }
}

fn check_owned(workspaces_root: &Path, plan: &Plan, owned: bool) -> Result<()> {
    let inside = plan.path.starts_with(workspaces_root) && plan.path != workspaces_root;
    if !owned || !inside {
        return Err(Error::NotOwned(plan.path.clone()));
    }
    Ok(())
}

/// Deletes the directory only when Demi created it under `workspaces_root`.
pub fn remove_dir(workspaces_root: &Path, plan: &Plan, owned: bool) -> Result<()> {
    check_owned(workspaces_root, plan, owned)?;
    if plan.path.exists() {
        std::fs::remove_dir_all(&plan.path)?;
    }
    Ok(())
}

/// FNV-1a: a stable, dependency-free short hash for directory names.
fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5u32, |h, b| {
        (h ^ u32::from(*b)).wrapping_mul(0x0100_0193)
    })
}

/// `<repo name>-<hash of its path>`, so repos with the same name don't collide.
pub fn repo_slug(repo: &Path) -> String {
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
    /// The jj workspace name, `demi-<id>`.
    pub name: String,
    pub base: String,
}

pub fn plan(workspaces_root: &Path, repo: &Path, id: &str, base: Option<&str>) -> Plan {
    Plan {
        repo: repo.to_owned(),
        path: workspaces_root.join(repo_slug(repo)).join(id),
        name: format!("demi-{id}"),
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
        let p = plan(Path::new("/ws"), Path::new("/code/demi"), "w1", None);
        assert_eq!(p.name, "demi-w1");
        assert_eq!(p.base, DEFAULT_BASE);
        assert_eq!(
            p.path,
            Path::new("/ws")
                .join(repo_slug(Path::new("/code/demi")))
                .join("w1")
        );
        assert_eq!(
            plan(Path::new("/ws"), Path::new("/r"), "w2", Some("main")).base,
            "main"
        );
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
