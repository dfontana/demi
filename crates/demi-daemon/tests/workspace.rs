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

fn recording_jj(sb: &Sandbox) -> (Jj, PathBuf) {
    let wrapper = sb.root.join("jj-wrapper");
    let log = sb.root.join("jj-args.log");
    fs::write(
        &wrapper,
        "#!/bin/sh\nprintf '%s\\n' '__JJ_CALL__' >> \"$JJ_ARGV_LOG\"\nprintf '%s\\n' \"$@\" >> \"$JJ_ARGV_LOG\"\nexec jj \"$@\"\n",
    )
    .unwrap();
    let file = fs::File::open(&wrapper).unwrap();
    nix::sys::stat::fchmod(&file, nix::sys::stat::Mode::from_bits_truncate(0o755)).unwrap();

    let mut jj = sb.jj.clone();
    jj.program = wrapper;
    jj.env
        .push(("JJ_ARGV_LOG".into(), log.to_str().unwrap().to_owned()));
    (jj, log)
}

fn recorded_calls(log: &Path) -> Vec<Vec<String>> {
    let contents = fs::read_to_string(log).unwrap();
    let mut calls = Vec::new();
    let mut current = None;
    for line in contents.lines() {
        if line == "__JJ_CALL__" {
            if let Some(call) = current.replace(Vec::new()) {
                calls.push(call);
            }
        } else if let Some(call) = &mut current {
            call.push(line.to_owned());
        }
    }
    if let Some(call) = current {
        calls.push(call);
    }
    calls
}

#[test]
fn fixed_jj_arguments_cover_root_queries_and_workspace_creation() {
    let sb = Sandbox::new();
    let repo = sb.repo("fixed-args", false);
    let nested = repo.join("nested");
    fs::create_dir(&nested).unwrap();
    let (jj, log) = recording_jj(&sb);

    assert_eq!(jj.repo_root(&nested).unwrap(), repo);
    let plan = workspace::plan(&sb.workspaces, &repo, "w1", "demi-w1".into(), Some("main"));
    jj.create_from(&plan, &plan.repo).unwrap();

    let calls = recorded_calls(&log);
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert_eq!(
        calls[0],
        [
            "--no-pager",
            "--color=never",
            "--config",
            "snapshot.auto-update-stale=false",
            "root",
            "--ignore-working-copy",
        ]
    );
    for query in &calls[1..3] {
        assert_eq!(&query[..2], ["--repository", repo.to_str().unwrap()]);
        assert_eq!(
            &query[2..6],
            [
                "--no-pager",
                "--color=never",
                "--config",
                "snapshot.auto-update-stale=false",
            ]
        );
        assert!(
            query.contains(&"--ignore-working-copy".to_owned()),
            "{query:?}"
        );
    }
    let create = &calls[3];
    assert_eq!(&create[..2], ["--repository", repo.to_str().unwrap()]);
    assert_eq!(
        &create[2..6],
        [
            "--no-pager",
            "--color=never",
            "--config",
            "snapshot.auto-update-stale=false",
        ]
    );
    assert!(create.windows(2).any(|args| args == ["workspace", "add"]));
    assert!(
        !create.contains(&"--ignore-working-copy".to_owned()),
        "workspace add requires a working copy: {create:?}"
    );
}

#[test]
fn colocated_workspace_lifecycle() {
    let sb = Sandbox::new();
    let repo = sb.repo("proj", true);
    assert_eq!(sb.jj.repo_root(&repo.join(".")).unwrap(), repo);

    let plan = workspace::plan(&sb.workspaces, &repo, "w1", "demi-w1".into(), Some("main"));
    assert!(!plan.path.exists(), "planning does no external work");
    let created = sb.jj.create_from(&plan, &plan.repo).unwrap();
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
    let plan = workspace::plan(&sb.workspaces, &repo, "w2", "demi-w2".into(), Some("main"));
    let created = sb.jj.create_from(&plan, &plan.repo).unwrap();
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
    let plan = workspace::plan(
        &sb.workspaces,
        &repo,
        "root",
        "demi-root".into(),
        Some("root()"),
    );
    assert!(
        matches!(sb.jj.create_from(&plan, &plan.repo), Err(Error::BadBase(message)) if message.contains("root commit"))
    );
    assert!(!plan.path.exists());
}

#[test]
fn nested_base_freezes_parent_without_touching_owner_checkout() {
    let sb = Sandbox::new();
    let repo = sb.repo("nested", true);
    let parent = workspace::plan(
        &sb.workspaces,
        &repo,
        "parent",
        "demi-parent".into(),
        Some("main"),
    );
    sb.jj.create_from(&parent, &parent.repo).unwrap();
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

    let child = workspace::plan(
        &sb.workspaces,
        &repo,
        "child",
        "demi-child".into(),
        Some(&frozen),
    );
    sb.jj.create_from(&child, &child.repo).unwrap();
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

    let bad = workspace::plan(
        &sb.workspaces,
        &repo,
        "w3",
        "demi-w3".into(),
        Some("nonexistent_bookmark"),
    );
    assert!(matches!(
        sb.jj.create_from(&bad, &bad.repo),
        Err(Error::Jj { .. })
    ));
    let many = workspace::plan(&sb.workspaces, &repo, "w4", "demi-w4".into(), Some("all()"));
    assert!(matches!(
        sb.jj.create_from(&many, &many.repo),
        Err(Error::BadBase(_))
    ));
    assert!(!many.path.exists());

    // Never delete a directory Demi didn't create, or one outside the root,
    // and refuse before touching jj.
    let plan = workspace::plan(&sb.workspaces, &repo, "w5", "demi-w5".into(), Some("main"));
    sb.jj.create_from(&plan, &plan.repo).unwrap();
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
    assert!(matches!(
        sb.jj.create_from(&dup, &dup.repo),
        Err(Error::Jj { .. })
    ));
}

/// Probe and update like the daemon does before a turn.
fn update(sb: &Sandbox, plan: &workspace::Plan) -> Option<demi_protocol::workspace::KeptEdits> {
    let op = sb.jj.stale_since(&plan.path).unwrap().expect("stale");
    sb.jj.update_stale(&plan.path, &plan.name, &op).unwrap()
}

/// Runs the kept commit's restore command in the workspace, exactly as the
/// agent is told to, and returns the files it changed in `@`.
fn follow(
    sb: &Sandbox,
    plan: &workspace::Plan,
    kept: &demi_protocol::workspace::KeptEdits,
) -> Vec<String> {
    let at = sb.sh(
        &plan.path,
        "jj",
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
    );
    sb.sh(&plan.path, "sh", &["-c", &workspace::restore_command(kept)]);
    let changed = sb.sh(
        &plan.path,
        "jj",
        &["diff", "--name-only", "--from", &at, "--to", "@"],
    );
    changed.lines().map(str::to_owned).collect()
}

/// M3-02: the owner rewrites an agent's working-copy commit from their own
/// workspace; the agent's workspace goes stale until `update-stale`.
#[test]
fn stale_workspace_is_detected_and_updated() {
    let sb = Sandbox::new();
    let repo = sb.repo("proj", false);
    let plan = workspace::plan(&sb.workspaces, &repo, "s1", "demi-s1".into(), Some("main"));
    let created = sb.jj.create_from(&plan, &plan.repo).unwrap();
    assert!(
        sb.jj
            .workspace_names(&repo)
            .unwrap()
            .contains(&"demi-s1".to_owned())
    );
    assert!(sb.jj.stale_since(&plan.path).unwrap().is_none());

    // Clean case: the edit was snapshotted before the owner squashed it out.
    fs::write(plan.path.join("b.txt"), "agent\n").unwrap();
    sb.jj.snapshot(&plan.path).unwrap();
    sb.sh(
        &repo,
        "jj",
        &["squash", "--from", "demi-s1@", "--into", "@"],
    );
    let err = sb
        .jj
        .diffstat(&plan.path, &created.base_commit)
        .unwrap_err();
    assert!(err.is_stale(), "{err}");
    assert!(err.stale_op().is_some(), "{err}");
    assert_eq!(update(&sb, &plan), None);
    assert!(sb.jj.stale_since(&plan.path).unwrap().is_none());
    assert!(
        !plan.path.join("b.txt").exists(),
        "the edit moved to the owner"
    );

    // Squash-out with an unsaved edit: jj keeps the old commit (with the
    // file the owner already took) plus the edit; only the edit is reported
    // and following the command brings back only it.
    fs::write(plan.path.join("c.txt"), "x\n").unwrap();
    sb.jj.snapshot(&plan.path).unwrap();
    sb.sh(
        &repo,
        "jj",
        &["squash", "--from", "demi-s1@", "--into", "@"],
    );
    fs::write(plan.path.join("d.txt"), "unsaved\n").unwrap();
    let kept = update(&sb, &plan).expect("kept");
    assert_eq!(kept.files, ["d.txt"]);
    let all = sb.sh(
        &repo,
        "jj",
        &[
            "--ignore-working-copy",
            "diff",
            "--name-only",
            "-r",
            &kept.commit,
        ],
    );
    assert!(
        all.contains("c.txt"),
        "the kept commit also holds landed work: {all}"
    );
    assert_eq!(follow(&sb, &plan, &kept), ["d.txt"]);
    assert!(!plan.path.join("c.txt").exists());

    // Rebase case: the kept commit is a divergent sibling sharing the new
    // `@`'s change id; it is still found and named by commit id. Paths with
    // spaces are quoted.
    fs::write(plan.path.join("g.txt"), "z\n").unwrap();
    sb.jj.snapshot(&plan.path).unwrap();
    fs::write(repo.join("owner.txt"), "owner\n").unwrap();
    sb.sh(&repo, "jj", &["commit", "-m", "owner work"]);
    sb.sh(&repo, "jj", &["rebase", "-r", "demi-s1@", "-d", "@-"]);
    fs::write(plan.path.join("h.txt"), "unsaved\n").unwrap();
    fs::write(plan.path.join("sp ace.txt"), "unsaved\n").unwrap();
    let kept = update(&sb, &plan).expect("kept");
    assert_eq!(kept.files, ["h.txt", "sp ace.txt"]);
    let divergent = sb.sh(
        &repo,
        "jj",
        &[
            "--ignore-working-copy",
            "log",
            "--no-graph",
            "-r",
            &kept.commit,
            "-T",
            "divergent",
        ],
    );
    assert_eq!(divergent, "true");
    assert_eq!(follow(&sb, &plan, &kept), ["h.txt", "sp ace.txt"]);

    // A stale Demi-owned workspace can still be forgotten and deleted.
    fs::write(plan.path.join("f.txt"), "y\n").unwrap();
    sb.jj.snapshot(&plan.path).unwrap();
    sb.sh(
        &repo,
        "jj",
        &["squash", "--from", "demi-s1@", "--into", "@"],
    );
    fs::write(plan.path.join("e.txt"), "unsaved\n").unwrap();
    sb.jj.forget(&sb.workspaces, &plan, true, true).unwrap();
    assert!(!plan.path.exists());
    let all = sb.sh(
        &repo,
        "jj",
        &[
            "--ignore-working-copy",
            "log",
            "--no-graph",
            "-r",
            "all()",
            "-T",
            "change_id ++ \"\\n\"",
            "--",
            "e.txt",
        ],
    );
    assert!(
        !all.trim().is_empty(),
        "the unsaved edit survives as a commit"
    );
}

#[test]
fn forget_refuses_a_name_reused_at_another_path() {
    let sb = Sandbox::new();
    let repo = sb.repo("reused", false);
    let plan = workspace::plan(
        &sb.workspaces,
        &repo,
        "old",
        "demi-old".into(),
        Some("main"),
    );
    sb.jj.create_from(&plan, &repo).unwrap();
    sb.jj.forget(&sb.workspaces, &plan, true, false).unwrap();
    fs::remove_dir_all(&plan.path).unwrap();
    let other = workspace::Plan {
        path: sb.root.join("external"),
        ..plan.clone()
    };
    sb.jj.create_from(&other, &repo).unwrap();
    fs::write(other.path.join("edit.txt"), "theirs\n").unwrap();
    for delete_dir in [false, true] {
        assert!(matches!(
            sb.jj.forget(&sb.workspaces, &plan, true, delete_dir),
            Err(Error::NameReused { .. })
        ));
    }
    assert!(sb.jj.workspace_names(&repo).unwrap().contains(&other.name));
    assert!(other.path.join("edit.txt").exists());
}

#[test]
fn deleting_a_forgotten_workspace_later_touches_only_its_own_directory() {
    let sb = Sandbox::new();
    let repo = sb.repo("leftover", false);
    let plan = workspace::plan(&sb.workspaces, &repo, "w", "demi-w".into(), Some("main"));
    sb.jj.create_from(&plan, &repo).unwrap();
    sb.jj.forget(&sb.workspaces, &plan, true, false).unwrap();
    assert!(plan.path.exists(), "plain forget keeps the directory");
    // A symlink or a path escaping the root is never deleted.
    let outside = sb.root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "keep\n").unwrap();
    let real = sb.root.join("real");
    fs::rename(&plan.path, &real).unwrap();
    std::os::unix::fs::symlink(&outside, &plan.path).unwrap();
    assert!(matches!(
        sb.jj.forget(&sb.workspaces, &plan, true, true),
        Err(Error::NotOwned(_))
    ));
    let escape = workspace::Plan {
        path: sb.workspaces.join("../outside"),
        ..plan.clone()
    };
    assert!(matches!(
        workspace::remove_dir(&sb.workspaces, &escape, true),
        Err(Error::NotOwned(_))
    ));
    assert!(outside.join("keep.txt").exists());
    fs::remove_file(&plan.path).unwrap();
    fs::rename(&real, &plan.path).unwrap();
    sb.jj.forget(&sb.workspaces, &plan, true, true).unwrap();
    assert!(!plan.path.exists());
    sb.jj.forget(&sb.workspaces, &plan, true, true).unwrap();
}

#[test]
fn deleting_a_workspace_whose_directory_vanished_leaves_the_owner_checkout_alone() {
    let sb = Sandbox::new();
    let repo = sb.repo("vanished", false);
    // Behind a symlinked data root (as macOS `/var`), jj records the
    // resolved path; the comparison must still match once the dir is gone.
    fs::create_dir(sb.root.join("real")).unwrap();
    std::os::unix::fs::symlink(sb.root.join("real"), sb.root.join("link")).unwrap();
    let root = sb.root.join("link/workspaces");
    let plan = workspace::plan(&root, &repo, "w", "demi-w".into(), Some("main"));
    sb.jj.create_from(&plan, &repo).unwrap();
    let owner_at = sb.jj.resolve(&repo, "@").unwrap();
    fs::write(repo.join("owner-unsaved.txt"), "owner work\n").unwrap();
    fs::remove_dir_all(plan.path.parent().unwrap()).unwrap();
    sb.jj.forget(&root, &plan, true, true).unwrap();
    assert!(!sb.jj.workspace_names(&repo).unwrap().contains(&plan.name));
    assert_eq!(
        sb.jj.resolve(&repo, "@").unwrap(),
        owner_at,
        "owner checkout not snapshotted"
    );
}
