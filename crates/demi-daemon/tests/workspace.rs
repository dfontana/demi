//! Workspace operations against disposable jj repos. jj runs with a
//! temporary HOME and JJ_CONFIG, never the owner's.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use demi_daemon::workspace::{self, Error, Jj};
use demi_protocol::agent::Diffstat;
use tempfile::TempDir;

struct Sandbox {
    _tmp: TempDir,
    jj: Jj,
    root: PathBuf,
    workspaces: PathBuf,
}

impl Sandbox {
    fn new() -> Sandbox {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let config = tmp.path().join("jj.toml");
        fs::write(
            &config,
            "[user]\nname = \"Test\"\nemail = \"test@example.invalid\"\n",
        )
        .unwrap();
        let s = |p: &Path| p.to_str().unwrap().to_owned();
        let jj = Jj {
            program: "jj".into(),
            env: vec![
                ("HOME".into(), s(&home)),
                ("JJ_CONFIG".into(), s(&config)),
                ("XDG_CONFIG_HOME".into(), s(&home.join(".config"))),
                ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ],
        };
        let root = tmp.path().to_owned();
        Sandbox {
            workspaces: root.join("workspaces"),
            root,
            jj,
            _tmp: tmp,
        }
    }

    fn sh(&self, dir: &Path, program: &str, args: &[&str]) -> String {
        let out = Command::new(program)
            .args(args)
            .current_dir(dir)
            .envs(self.jj.env.iter().map(|(k, v)| (k, v)))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{program} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// A repo with one committed file and a `main` bookmark on it.
    fn repo(&self, name: &str, colocate: bool) -> PathBuf {
        let path = self.root.join(name);
        let flag = if colocate {
            "--colocate"
        } else {
            "--no-colocate"
        };
        self.sh(&self.root, "jj", &["git", "init", flag, name]);
        fs::write(path.join("a.txt"), "one\ntwo\n").unwrap();
        self.sh(&path, "jj", &["commit", "-m", "base"]);
        self.sh(&path, "jj", &["bookmark", "create", "main", "-r", "@-"]);
        path
    }
}

#[test]
fn colocated_workspace_lifecycle() {
    let sb = Sandbox::new();
    let repo = sb.repo("proj", true);
    assert_eq!(sb.jj.repo_root(&repo.join(".")).unwrap(), repo);

    let plan = workspace::plan(&sb.workspaces, &repo, "w1", Some("main"));
    assert!(!plan.path.exists(), "planning does no external work");
    let created = sb.jj.create(&plan).unwrap();
    assert!(created.colocated);
    assert_eq!(created.base_commit, sb.jj.resolve(&repo, "main").unwrap());
    assert!(
        plan.path.join(".git").exists(),
        "colocated workspace is a git worktree"
    );
    assert_eq!(
        fs::read_to_string(plan.path.join("a.txt")).unwrap(),
        "one\ntwo\n"
    );
    let worktrees = sb.sh(&repo, "git", &["worktree", "list"]);
    assert!(
        worktrees.contains(plan.path.to_str().unwrap()),
        "{worktrees}"
    );

    // The agent edits; the diff sees it without anyone snapshotting first.
    fs::write(plan.path.join("a.txt"), "one\n2\nthree\n").unwrap();
    fs::write(plan.path.join("b.txt"), "new\n").unwrap();
    let stat = sb.jj.diffstat(&plan.path, &created.base_commit).unwrap();
    assert_eq!(
        stat,
        Diffstat {
            files: 2,
            added: 3,
            removed: 1
        }
    );
    assert!(
        sb.jj
            .diff(&plan.path, &created.base_commit)
            .unwrap()
            .contains("+three")
    );

    // The owner's checkout is untouched by Demi's queries.
    assert_eq!(
        fs::read_to_string(repo.join("a.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert!(!repo.join("b.txt").exists());

    // An edit nobody snapshotted survives forget --delete-dir as a commit.
    fs::write(plan.path.join("c.txt"), "unsaved\n").unwrap();
    sb.jj.forget(&sb.workspaces, &plan, true, true).unwrap();
    assert!(!plan.path.exists());
    let kept = sb.sh(
        &repo,
        "jj",
        &[
            "--ignore-working-copy",
            "file",
            "show",
            "-r",
            "all() ~ ::@",
            "c.txt",
        ],
    );
    assert_eq!(kept, "unsaved\n");
    let worktrees = sb.sh(&repo, "git", &["worktree", "list"]);
    assert!(
        !worktrees.contains(plan.path.to_str().unwrap()),
        "{worktrees}"
    );
    let names = sb.sh(&repo, "jj", &["workspace", "list"]);
    assert!(!names.contains("demi-w1"), "{names}");
}

#[test]
fn explicit_base_creates_plain_jj_workspace_without_git_worktree() {
    let sb = Sandbox::new();
    let repo = sb.repo("plain", false);
    let plan = workspace::plan(&sb.workspaces, &repo, "w2", Some("main"));
    let created = sb.jj.create(&plan).unwrap();
    assert!(!created.colocated);
    assert!(!plan.path.join(".git").exists());
    assert_eq!(created.base_commit, sb.jj.resolve(&repo, "main").unwrap());
    assert_eq!(
        sb.jj.diffstat(&plan.path, &created.base_commit).unwrap(),
        Diffstat {
            files: 0,
            added: 0,
            removed: 0
        }
    );
    sb.jj.forget(&sb.workspaces, &plan, true, false).unwrap();
    assert!(
        plan.path.exists(),
        "forget without delete keeps the directory"
    );
}

#[test]
fn root_commit_is_never_an_accepted_base() {
    let sb = Sandbox::new();
    let repo = sb.repo("root-base", true);
    let plan = workspace::plan(&sb.workspaces, &repo, "root", Some("root()"));
    assert!(
        matches!(sb.jj.create(&plan), Err(Error::BadBase(message)) if message.contains("root commit"))
    );
    assert!(!plan.path.exists());
}

#[test]
fn nested_base_freezes_parent_without_touching_owner_checkout() {
    let sb = Sandbox::new();
    let repo = sb.repo("nested", true);
    let parent = workspace::plan(&sb.workspaces, &repo, "parent", Some("main"));
    sb.jj.create(&parent).unwrap();
    fs::write(parent.path.join("parent.txt"), "parent before child\n").unwrap();
    let owner_at = sb.jj.resolve(&repo, "@").unwrap();

    let frozen = sb.jj.freeze_parent(&parent.path).unwrap();
    assert_eq!(sb.jj.resolve(&parent.path, "@-").unwrap(), frozen);
    assert_eq!(sb.jj.resolve(&repo, "@").unwrap(), owner_at);
    assert_eq!(
        fs::read_to_string(repo.join("a.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert!(!repo.join("parent.txt").exists());

    let child = workspace::plan(&sb.workspaces, &repo, "child", Some(&frozen));
    sb.jj.create(&child).unwrap();
    assert_eq!(
        fs::read_to_string(child.path.join("parent.txt")).unwrap(),
        "parent before child\n"
    );
    fs::write(parent.path.join("later.txt"), "after child base\n").unwrap();
    assert!(!child.path.join("later.txt").exists());
    assert_eq!(
        sb.jj.diffstat(&child.path, &frozen).unwrap(),
        Diffstat {
            files: 0,
            added: 0,
            removed: 0
        }
    );
}

#[test]
fn refusals() {
    let sb = Sandbox::new();
    let repo = sb.repo("r", true);
    let not_repo = sb.root.join("not-a-repo");
    fs::create_dir(&not_repo).unwrap();
    assert!(matches!(sb.jj.repo_root(&not_repo), Err(Error::NotJj(_))));

    let bad = workspace::plan(&sb.workspaces, &repo, "w3", Some("nonexistent_bookmark"));
    assert!(matches!(sb.jj.create(&bad), Err(Error::Jj { .. })));
    let many = workspace::plan(&sb.workspaces, &repo, "w4", Some("all()"));
    assert!(matches!(sb.jj.create(&many), Err(Error::BadBase(_))));
    assert!(!many.path.exists());

    // Never delete a directory Demi didn't create, or one outside the root,
    // and refuse before touching jj.
    let plan = workspace::plan(&sb.workspaces, &repo, "w5", Some("main"));
    sb.jj.create(&plan).unwrap();
    assert!(matches!(
        sb.jj.forget(&sb.workspaces, &plan, false, true),
        Err(Error::NotOwned(_))
    ));
    let outside = workspace::Plan {
        path: repo.clone(),
        ..plan.clone()
    };
    assert!(matches!(
        sb.jj.forget(&sb.workspaces, &outside, true, true),
        Err(Error::NotOwned(_))
    ));
    assert!(
        sb.sh(&repo, "jj", &["workspace", "list"])
            .contains("demi-w5"),
        "still registered"
    );
    assert!(repo.join("a.txt").exists() && plan.path.exists());

    // A second workspace with the same name fails instead of clobbering.
    let dup = workspace::Plan {
        path: sb.workspaces.join("elsewhere"),
        ..plan.clone()
    };
    assert!(matches!(sb.jj.create(&dup), Err(Error::Jj { .. })));
}
