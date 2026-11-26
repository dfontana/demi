//! Workspace RPC and CLI outcomes against disposable jj repositories and the scripted Pi peer.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
mod common;
use common::{BIN, WAIT, World, pi_pid, sql, wait_for_child_exit};

impl World {
    fn new() -> Self {
        Self::sandbox()
    }

    fn log_template(&self, dir: &Path, revset: &str, template: &str) -> String {
        self.jj(
            dir,
            &[
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                revset,
                "-T",
                template,
            ],
        )
    }

    fn commit_id(&self, dir: &Path, revset: &str) -> String {
        self.log_template(dir, revset, "commit_id ++ \"\\n\"")
            .trim()
            .to_owned()
    }

    fn change_id(&self, dir: &Path, revset: &str) -> String {
        self.log_template(dir, revset, "change_id")
    }

    /// `demi dispatch --isolated` of a named task off `base` in `repo`.
    fn dispatch_isolated(&self, repo: &Path, base: &str, name: &str, task: &str) -> String {
        let prompt = format!("{name}: {task}");
        self.expect_prompt(&prompt, "workspace task complete");
        self.ok(&Self::dispatch_args(repo, base, name, &prompt))
    }

    fn dispatch_args<'a>(
        repo: &'a Path,
        base: &'a str,
        name: &'a str,
        task: &'a str,
    ) -> [&'a str; 9] {
        [
            "dispatch",
            "--cwd",
            repo.to_str().unwrap(),
            "--isolated",
            "--base",
            base,
            "--name",
            name,
            task,
        ]
    }

    fn repo(&self, name: &str) -> PathBuf {
        self.init_repo(name, "seed.txt", "base\n", true)
    }
}

fn rpc(world: &World, method: &str, params: Value) -> Value {
    world.client().ok(method, params)
}

fn expect_task(world: &World, prompt: &str, output: &str) {
    world.expect_prompt(prompt, output);
}

fn held_task(prompt: &str) -> Value {
    json!({"expect":{"type":"prompt","message":prompt,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}},
        {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":prompt}]}}}
    ]})
}

fn clear_queue() -> Value {
    json!({"expect":{"type":"clear_queue"},"emit":[
        {"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}
    ]})
}

fn idle_abort() -> Value {
    json!({"expect":{"type":"abort"},"emit":[{"reply":{"success":true}}]})
}

#[test]
fn settled_workspace_diffstat_is_persisted_and_diff_forget_are_reachable() {
    let world = World::new();
    let repo = world.repo("review");
    let dispatch = world.dispatch_isolated(&repo, "main", "reviewer", "initial task");
    let id = dispatch.split_whitespace().nth(1).unwrap().to_owned();
    world.idle("reviewer");
    let workspace = PathBuf::from(world.row("reviewer")["cwd"].as_str().unwrap());
    fs::write(workspace.join("settled.txt"), "settled edit\n").unwrap();
    expect_task(&world, "record the edit", "edit recorded");
    world.ok(&["send", "reviewer", "record the edit"]);
    let row = world.until("reviewer", "persist a diffstat", |row| {
        row["status"] == "idle" && row["diffstat"]["files"] == 1
    });
    assert_eq!(
        row["diffstat"],
        json!({"files": 1, "added": 1, "removed": 0})
    );

    let ws_name = "demi-reviewer@";
    assert_eq!(world.row("reviewer")["jjWorkspace"], "demi-reviewer");
    let owner_diff = world.jj(&repo, &["diff", "-r", ws_name, "--git"]);
    assert!(owner_diff.contains("+settled edit"), "{owner_diff}");
    let cli_diff = world.ok(&["diff", "reviewer"]);
    assert!(cli_diff.contains("+settled edit"), "{cli_diff}");
    let ls = world.ok(&["ls"]);
    assert!(ls.contains("DIFF") && ls.contains("+1 -0"), "{ls}");

    // A live workspace owner blocks forget, including destructive removal.
    let refused = world.demi(&["forget", "reviewer", "--delete-dir"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("still used by agent(s): reviewer") && !stderr.contains(&id),
        "{stderr}"
    );

    // A second agent joining the same workspace remains a user after the
    // owner is stopped, so forgetting must continue to refuse.
    let workspace_id = world.row("reviewer")["workspaceId"]
        .as_str()
        .unwrap()
        .to_owned();
    expect_task(&world, "join the review workspace", "workspace joined");
    let joined = rpc(
        &world,
        "agents.spawn",
        json!({
            "task": "join the review workspace",
            "name": "joiner",
            "role": "worker",
            "cwd": workspace,
            "workspace": {"kind": "join", "workspace_id": workspace_id}
        }),
    );
    assert_eq!(joined["name"], "joiner");
    let joiner = world.idle("joiner");
    let joiner_id = joiner["id"].as_str().unwrap();
    let pid = pi_pid(&world, joiner_id, 1);
    world.ok(&["stop", "reviewer", "--kill"]);
    let refused = world.demi(&["forget", "reviewer", "--delete-dir"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("still used by agent(s): joiner"));

    // Registry stats survive a daemon restart because they live in SQLite.
    world.ok(&["daemon", "restart"]);
    assert_eq!(world.row("reviewer")["diffstat"], row["diffstat"]);

    // An interrupted workspace user still has a relaunch claim even after
    // the launch's writer was reaped. Removing the user drops that claim.
    assert_eq!(world.row("joiner")["lifecycle"]["state"], "interrupted");
    wait_for_child_exit(pid);
    assert_eq!(
        fs::read_to_string(world.agent_dir(joiner_id).join("writer.headless-1.proof")).unwrap(),
        "headless-1 reaped\n"
    );
    let refused = world.demi(&["forget", "reviewer", "--delete-dir"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("still used by agent(s): joiner"));
    assert!(world.ok(&["remove", "joiner"]).contains("joiner: removed"));
    let forgotten = world.ok(&["forget", "reviewer", "--delete-dir"]);
    assert!(forgotten.contains("directory deleted"), "{forgotten}");
    assert!(!workspace.exists());
    let relaunched = world.demi(&["send", "reviewer", "after forget"]);
    assert!(!relaunched.status.success());
    assert!(
        !String::from_utf8_lossy(&relaunched.stderr).is_empty(),
        "resuming a forgotten workspace must refuse: {relaunched:?}"
    );
    let list = world.jj(&repo, &["workspace", "list"]);
    assert!(!list.contains("demi-reviewer"), "{list}");
}

#[test]
fn root_base_is_refused_before_dispatch_and_nested_children_pin_parent_without_a_new_commit() {
    let world = World::new();
    // An invalid base is rejected synchronously before the agent or workspace
    // is queued; it cannot fall back to trunk or start a harness.
    world.config("[limits]\nwriters_per_repo = 3\n");
    let repo = world.repo("nested");
    fs::write(
        repo.join("owner-unsnapshotted.txt"),
        "owner stays untouched\n",
    )
    .unwrap();
    let parent_out = world.dispatch_isolated(&repo, "main", "parent", "parent task");
    let parent_id = parent_out.split_whitespace().nth(1).unwrap().to_owned();
    world.idle("parent");
    let owner_at = world.commit_id(&repo, "@");
    let parent_row = world.row("parent");
    assert_eq!(parent_row["parentId"], Value::Null);
    assert_eq!(parent_row["depth"], 1);
    let parent_path = PathBuf::from(parent_row["cwd"].as_str().unwrap());
    fs::write(parent_path.join("parent.txt"), "before nested dispatch\n").unwrap();
    let parent_change = world.change_id(&repo, "demi-parent@");

    world.expect_case("worker", vec![held_task("nested task")]);
    let nested_out = world.demi_as(
        &parent_path,
        &parent_id,
        &["dispatch", "--isolated", "--name", "nested", "nested task"],
    );
    let nested_id = nested_out.split_whitespace().nth(1).unwrap().to_owned();
    let nested_row = world.until("nested", "start its turn", |row| {
        row["status"] == "thinking"
    });
    assert_eq!(nested_row["parentId"], parent_id);
    assert_eq!(nested_row["depth"], 2);
    let child_path = PathBuf::from(nested_row["cwd"].as_str().unwrap());
    // No default depth limit, and a worker's child with no workspace choice
    // shares its caller's registered workspace (owner).
    world.expect_case("worker", vec![held_task("third-level task")]);
    world.demi_as(
        &child_path,
        &nested_id,
        &["dispatch", "--name", "deeper", "third-level task"],
    );
    let deeper_row = world.until("deeper", "start its turn", |row| {
        row["status"] == "thinking"
    });
    assert_eq!(deeper_row["parentId"], nested_id);
    assert_eq!(deeper_row["depth"], 3);
    assert!(nested_row["workspaceId"].is_string(), "{nested_row}");
    assert_eq!(deeper_row["workspaceId"], nested_row["workspaceId"]);
    assert_eq!(deeper_row["cwd"], nested_row["cwd"]);
    // Parked, it no longer holds one of the three writer slots below.
    world.ok(&["stop", "--kill", "deeper"]);
    assert!(child_path.starts_with(world.path("home/data/demi/workspaces")));
    assert_eq!(child_path.parent(), parent_path.parent());
    assert_eq!(
        fs::read_to_string(child_path.join("parent.txt")).unwrap(),
        "before nested dispatch\n"
    );

    // Placement snapshots the parent's current working-copy commit and pins
    // that exact commit; it does not create `jj new` in or rewrite the parent
    // workspace's change lineage.
    let parent_snapshot = world.commit_id(&parent_path, "@");
    let child_parent = world.commit_id(&repo, "demi-nested@-");
    assert_eq!(
        child_parent, parent_snapshot,
        "child base differs from parent snapshot"
    );
    assert_eq!(world.change_id(&repo, "demi-parent@"), parent_change);
    assert_eq!(world.commit_id(&repo, "@"), owner_at);
    assert_eq!(
        fs::read_to_string(repo.join("owner-unsnapshotted.txt")).unwrap(),
        "owner stays untouched\n"
    );

    // A subsequent parent edit is not pulled into the already-frozen child.
    fs::write(parent_path.join("after-child.txt"), "later parent edit\n").unwrap();
    assert!(!child_path.join("after-child.txt").exists());

    // Explicit bases take precedence and do not run `jj new` in the parent.
    let parent_ws = "demi-parent@";
    let parent_change = world.change_id(&repo, parent_ws);
    world.expect_case("worker", vec![held_task("explicit base task")]);
    let explicit_out = world.demi_as(
        &parent_path,
        &parent_id,
        &[
            "dispatch",
            "--isolated",
            "--base",
            "main",
            "--name",
            "explicit",
            "explicit base task",
        ],
    );
    assert!(explicit_out.starts_with("explicit "), "{explicit_out}");
    let explicit_row = world.until("explicit", "start its turn", |row| {
        row["status"] == "thinking"
    });
    let explicit_path = PathBuf::from(explicit_row["cwd"].as_str().unwrap());
    assert_eq!(
        world.commit_id(&repo, "demi-explicit@-"),
        world.commit_id(&repo, "main")
    );
    assert!(!explicit_path.join("parent.txt").exists());
    assert_eq!(world.change_id(&repo, parent_ws), parent_change);

    let launches_before = sql(&world, "SELECT COUNT(*) FROM launches")[0][0].clone();
    let root_out = world.demi(&World::dispatch_args(
        &repo,
        "root()",
        "root-base",
        "must fail",
    ));
    assert!(!root_out.status.success(), "root base must refuse dispatch");
    assert!(
        String::from_utf8_lossy(&root_out.stderr).contains("root commit"),
        "{}",
        String::from_utf8_lossy(&root_out.stderr)
    );
    assert!(!world.rows().iter().any(|row| row["name"] == "root-base"));
    assert_eq!(
        sql(&world, "SELECT COUNT(*) FROM launches")[0][0],
        launches_before
    );
    assert_eq!(world.commit_id(&repo, "@"), owner_at);
    assert_eq!(
        fs::read_to_string(repo.join("owner-unsnapshotted.txt")).unwrap(),
        "owner stays untouched\n"
    );
}

#[test]
fn isolated_dispatch_uses_parent_snapshot_only_through_bound_same_repo_lineage() {
    let world = World::new();
    let repo = world.repo("nested-identity");
    world.jj(
        &repo,
        &[
            "config",
            "set",
            "--repo",
            "revset-aliases.\"trunk()\"",
            "main",
        ],
    );
    let main = world.commit_id(&repo, "main");
    assert_ne!(main, world.commit_id(&repo, "root()"));
    let parent_id = dispatch_isolated(&world, &repo, "parent");
    let parent_path = PathBuf::from(world.row("parent")["cwd"].as_str().unwrap());
    fs::write(parent_path.join("parent.txt"), "parent edit\n").unwrap();
    let parent_change = world.change_id(&repo, "demi-parent@");
    let owner_change = world.change_id(&repo, "@");

    for (name, cwd, identity, inherits_parent) in [
        ("path-only", &parent_path, None, false),
        ("identity-only", &repo, Some(parent_id.as_str()), true),
    ] {
        let task = format!("{name}: not nested");
        world.expect_case("worker", vec![held_task(&task)]);
        let mut command = world.cmd(BIN);
        command
            .current_dir(cwd)
            .env("DEMI_SOCKET", world.path("rt/demid.sock"))
            .args(["dispatch", "--isolated", "--name", name, &task]);
        if let Some(id) = identity {
            command.env("DEMI_AGENT_ID", id);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let row = world.until(name, "start its turn", |row| row["status"] == "thinking");
        assert_eq!(row["parentId"], identity.map_or(Value::Null, Value::from));
        let child_path = PathBuf::from(row["cwd"].as_str().unwrap());
        assert_eq!(child_path.join("parent.txt").exists(), inherits_parent);
        let expected_base = if inherits_parent {
            world.commit_id(&parent_path, "@")
        } else {
            main.clone()
        };
        assert_eq!(
            world.commit_id(&child_path, "@-"),
            expected_base,
            "wrong exact base for {name}"
        );
        let ws = row["workspaceId"].as_str().unwrap();
        assert_eq!(
            sql(
                &world,
                &format!("SELECT base,base_commit FROM workspaces WHERE id = '{ws}'")
            ),
            json!([[if inherits_parent { "@" } else { "trunk()" }, expected_base]])
        );
        assert_eq!(world.change_id(&repo, "demi-parent@"), parent_change);
        assert_eq!(world.change_id(&repo, "@"), owner_change);
    }
}

#[test]
fn invalid_base_is_refused_before_agent_or_workspace_intent_is_persisted() {
    let world = World::new();
    let repo = world.repo("failed-state");
    let rejected = world.demi(&World::dispatch_args(
        &repo,
        "root()",
        "bad-root",
        "must fail before workspace add",
    ));
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("root commit"));
    assert!(world.rows().is_empty());
    assert_eq!(sql(&world, "SELECT COUNT(*) FROM workspaces"), json!([[0]]));
    assert_eq!(sql(&world, "SELECT COUNT(*) FROM launches"), json!([[0]]));
    world.ok(&["daemon", "restart"]);
    assert!(
        world.rows().is_empty(),
        "restart cannot invent a fallback dispatch"
    );
    assert_eq!(sql(&world, "SELECT COUNT(*) FROM workspaces"), json!([[0]]));
}

#[test]
fn restart_fails_unlaunched_creating_intents_and_preserves_unverified_leftovers() {
    let mut world = World::new();
    world.config("[limits]\nmax_running = 1\n");
    let repo = world.repo("creating-state");
    world.start_daemon(&[]);
    let task = "hold workspace capacity";
    world.expect_case("worker", vec![held_task(task)]);
    world.ok(&World::dispatch_args(&repo, "main", "blocker", task));
    world.until("blocker", "hold the only launch slot", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] != "idle"
    });

    let mut pending = Vec::new();
    for (name, directory_exists) in [("missing", false), ("leftover", true)] {
        let output = world.ok(&World::dispatch_args(
            &repo,
            "main",
            name,
            "prepare a workspace intent",
        ));
        assert!(output.starts_with(&format!("{name} ")), "{output}");
        let row = world.row(name);
        assert_eq!(row["lifecycle"]["state"], "queued");
        let workspace = PathBuf::from(row["cwd"].as_str().unwrap());
        let ws = row["workspaceId"].as_str().unwrap();
        assert_eq!(
            sql(
                &world,
                &format!("SELECT state,owned,base_commit FROM workspaces WHERE id = '{ws}'")
            ),
            json!([["creating", 0, world.commit_id(&repo, "main")]])
        );
        assert!(
            !world
                .agent_dir(row["id"].as_str().unwrap())
                .join("launch.1.json")
                .exists()
        );
        assert!(
            !workspace.exists(),
            "queued placement has not run jj workspace add"
        );
        if directory_exists {
            fs::create_dir_all(&workspace).unwrap();
            fs::write(workspace.join("keep.txt"), "unverified leftover\n").unwrap();
        }
        let id = row["id"].as_str().unwrap();
        // Reconstruct the crash window after admission but before the first
        // launch; a valid base was already resolved and persisted at dispatch.
        sql(
            &world,
            &format!(
                "UPDATE agents SET lifecycle = '{{\"state\":\"starting\"}}', run_status = '\"starting\"' WHERE id = '{id}'"
            ),
        );
        sql(
            &world,
            &format!("DELETE FROM admissions WHERE agent_id = '{id}'"),
        );
        pending.push((name, row, directory_exists, workspace));
    }

    world.kill_daemon();
    world.start_daemon(&[]);
    let mut client = world.client();
    for (name, prior, directory_exists, workspace) in pending {
        let row = world.until(name, "failed after daemon restart", |row| {
            row["lifecycle"]["state"] == "failed"
        });
        assert_eq!(
            row["lifecycle"],
            json!({"state":"failed", "message":"demid stopped before the agent started"})
        );
        assert_eq!(row["status"], "idle");
        assert!(row.get("jjWorkspace").is_none());
        let ws = prior["workspaceId"].as_str().unwrap();
        assert_eq!(
            sql(
                &world,
                &format!("SELECT state,owned,base_commit FROM workspaces WHERE id = '{ws}'")
            )[0][0],
            "failed"
        );
        let id = prior["id"].as_str().unwrap();
        assert_eq!(
            sql(
                &world,
                &format!("SELECT COUNT(*) FROM launches WHERE agent_id = '{id}'")
            ),
            json!([[0]])
        );
        assert!(!world.agent_dir(id).join("launch.1.json").exists());
        if directory_exists {
            let error = client
                .request(
                    "agents.remove",
                    json!({"id":row["id"], "workspace":"forget"}),
                )
                .unwrap_err();
            assert!(
                error["message"]
                    .as_str()
                    .unwrap()
                    .contains("not a Demi-created workspace"),
                "{error}"
            );
            assert_eq!(
                fs::read_to_string(workspace.join("keep.txt")).unwrap(),
                "unverified leftover\n"
            );
            // A standalone lead can be removed without choosing deletion;
            // the remaining unverified directory is not Demi's to delete.
            let kept = client.ok("agents.remove", json!({"id":row["id"], "workspace":"keep"}));
            assert_eq!(kept["workspaceForgotten"], false);
            assert_eq!(kept["workspacePath"], json!(workspace));
            assert!(workspace.exists(), "never delete an unverified leftover");
        } else {
            let removed = client.ok(
                "agents.remove",
                json!({"id":row["id"], "workspace":"forget"}),
            );
            assert_eq!(removed["workspacePath"], Value::Null);
            assert!(!workspace.exists());
        }
    }
    world.until("blocker", "interrupted after daemon restart", |row| {
        row["lifecycle"]["state"] == "interrupted"
    });
    world.ok(&["remove", "blocker", "--forget-workspace"]);
}

#[test]
fn forget_delete_dir_keeps_work_of_an_agent_killed_mid_turn() {
    let world = World::new();
    let repo = world.repo("killed");
    let slow = "slow: keep this turn active";
    world.expect_case("worker", vec![json!({
        "expect":{"type":"prompt","message":slow,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":slow}]}}}
        ]
    })]);
    world.ok(&World::dispatch_args(&repo, "main", "slow", slow));
    let row = world.until("slow", "start its turn", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] != "idle"
    });
    let workspace = PathBuf::from(row["cwd"].as_str().unwrap());
    fs::write(workspace.join("mid-turn.txt"), "mid turn\n").unwrap();
    assert!(world.ok(&["stop", "slow", "--kill"]).contains("stopped"));
    // The exit snapshot saves the mid-turn edit; later edits need forget's.
    world.until("slow", "stop and snapshot", |row| {
        row["lifecycle"]["state"] == "stopped" && row["diffstat"]["files"] == 1
    });
    fs::write(workspace.join("after-kill.txt"), "after kill\n").unwrap();

    world.ok(&["forget", "slow", "--delete-dir"]);
    assert!(!workspace.exists());
    let kept = |file: &str| {
        world.jj(
            &repo,
            &[
                "--ignore-working-copy",
                "file",
                "show",
                "-r",
                "all() ~ ::@",
                file,
            ],
        )
    };
    assert_eq!(kept("mid-turn.txt"), "mid turn\n");
    assert_eq!(kept("after-kill.txt"), "after kill\n");
}

#[test]
fn parked_agents_can_be_killed_and_forgotten_with_initial_disposal_choice() {
    let world = World::new();
    let repo = world.repo("parked");
    for name in ["a", "b"] {
        world.dispatch_isolated(&repo, "main", name, "task");
        world.idle(name);
    }
    assert_eq!(world.ok(&["diff", "a"]), "(no changes)\n");

    world.ok(&["stop", "a"]);
    world.until("a", "park", |row| row["lifecycle"]["state"] == "parked");
    assert!(world.ok(&["stop", "a", "--kill"]).contains("stopped"));
    assert_eq!(world.row("a")["lifecycle"]["state"], "stopped");

    world.ok(&["stop", "b"]);
    world.until("b", "park", |row| row["lifecycle"]["state"] == "parked");
    let workspace = PathBuf::from(world.row("b")["cwd"].as_str().unwrap());
    let deleted = world.ok(&["forget", "b", "--delete-dir"]);
    assert!(deleted.contains("directory deleted"), "{deleted}");
    assert!(!workspace.exists());
    world.ok(&["daemon", "restart"]);
    assert!(world.row("b").get("jjWorkspace").is_none());
    let resumed = world.demi(&["resume", "b"]);
    assert!(!resumed.status.success());
    assert!(
        !String::from_utf8_lossy(&resumed.stderr).is_empty(),
        "resuming a forgotten workspace must refuse: {resumed:?}"
    );
    let again = world.demi(&["forget", "b"]);
    assert!(!again.status.success());
    assert!(!String::from_utf8_lossy(&again.stderr).is_empty());
}

#[test]
fn lifecycle_commands_take_several_agents_and_carry_on_past_a_failure() {
    let world = World::new();
    let repo = world.repo("several");
    for name in ["x", "y"] {
        let prompt = format!("{name}: task");
        world.expect_case(
            "worker",
            vec![
                common::pi_text_exchange(&prompt, "task finished"),
                clear_queue(),
                idle_abort(),
            ],
        );
        world.ok(&World::dispatch_args(&repo, "main", name, &prompt));
        world.idle(name);
    }

    assert_eq!(
        world.ok(&["interrupt", "x", "y"]),
        "x: interrupted\ny: interrupted\n"
    );
    let out = world.demi(&["stop", "x", "nope", "y", "x"]);
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stdout, "x: parked\ny: parked\n");
    assert!(
        stderr.contains("nope: not stopped: no agent named nope"),
        "{stderr}"
    );
    assert!(stderr.contains("1 of 3 agents not stopped"), "{stderr}");
    for name in ["x", "y"] {
        world.until(name, "park", |row| row["lifecycle"]["state"] == "parked");
    }

    let resumed = world.ok(&["resume", "x", "y"]);
    assert!(resumed.contains("x: resumed") && resumed.contains("y: resumed"));
    let both = world.demi(&["resume", "x", "--all"]);
    assert!(!both.status.success(), "an agent list and --all conflict");

    world.ok(&["stop", "--kill", "x", "y"]);
    for name in ["x", "y"] {
        world.until(name, "kill", |row| row["lifecycle"]["state"] == "stopped");
    }
    let dirs: Vec<PathBuf> = ["x", "y"]
        .map(|n| PathBuf::from(world.row(n)["cwd"].as_str().unwrap()))
        .into();
    let forgotten = world.ok(&["forget", "x", "y", "--delete-dir"]);
    assert_eq!(forgotten.matches("forgotten; directory deleted").count(), 2);
    assert!(dirs.iter().all(|d| !d.exists()));
    // The same agent by name and by id runs once.
    let y_id = world.row("y")["id"].as_str().unwrap().to_owned();
    let removed = world.ok(&["remove", "x", "y", &y_id]);
    assert_eq!(removed.matches("y: removed").count(), 1, "{removed}");
    assert!(removed.contains("x: removed") && removed.contains("y: removed"));

    // One agent keeps the old single-error output.
    let single = world.demi(&["remove", "x"]);
    assert_eq!(
        String::from_utf8_lossy(&single.stderr),
        "demi: no agent named x\n"
    );
}

fn dispatch_isolated(world: &World, repo: &Path, name: &str) -> String {
    // Workspace setup does not need an invented transcript turn; the CLI's
    // dispatch positional task is required, so use the RPC's task-optional API.
    world.ok(&["ls"]);
    let spawned = rpc(
        world,
        "agents.spawn",
        json!({
            "name":name,
            "role":"worker",
            "cwd":repo,
            "workspace":{"kind":"isolated","base":"main"}
        }),
    );
    world.idle(name);
    spawned["id"].as_str().unwrap().to_owned()
}

fn show_until(world: &World, name: &str, want: &str) -> String {
    let end = Instant::now() + WAIT;
    let mut show = String::new();
    while Instant::now() < end {
        show = world.ok(&["show", name]);
        if show.contains(want) {
            return show;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("{name} never showed {want:?}:\n{show}");
}

/// M3-03: workspaces are named after the agent; an existing name gets six
/// characters of the agent id.
#[test]
fn workspaces_are_named_after_the_agent_with_an_id_suffix_on_collision() {
    let world = World::new();
    let repo = world.repo("named");
    dispatch_isolated(&world, &repo, "Scout");
    let names = world.jj(&repo, &["workspace", "list", "-T", "name ++ \"\\n\""]);
    assert!(names.lines().any(|n| n == "demi-scout"), "{names}");
    assert_eq!(world.row("Scout")["jjWorkspace"], "demi-scout");
    let ls = world.ok(&["ls"]);
    assert!(ls.contains("(demi-scout@)"), "{ls}");

    // The owner already has a workspace called demi-taken.
    world.jj(
        &repo,
        &[
            "workspace",
            "add",
            "--name",
            "demi-taken",
            world.path("owner-taken").to_str().unwrap(),
        ],
    );
    let id = dispatch_isolated(&world, &repo, "taken");
    let lower = id.to_lowercase();
    let want = format!("demi-taken-{}", &lower[lower.len() - 6..]);
    assert_eq!(world.row("taken")["jjWorkspace"], want.as_str());
    let names = world.jj(&repo, &["workspace", "list", "-T", "name ++ \"\\n\""]);
    assert!(names.lines().any(|n| n == want), "{names}");
}

/// M3-02: the owner squashes a settled edit out of an idle agent's commit;
/// the workspace goes stale, and the next send updates it before the turn.
#[test]
fn a_stale_idle_workspace_is_updated_before_the_next_turn() {
    let world = World::new();
    let repo = world.repo("stale");
    // Even with the repo opting into jj's automatic update, Demi must refuse
    // an observational diff and update only at its guarded pre-turn boundary.
    world.jj(
        &repo,
        &[
            "config",
            "set",
            "--repo",
            "snapshot.auto-update-stale",
            "true",
        ],
    );
    dispatch_isolated(&world, &repo, "worker");
    let workspace = PathBuf::from(world.row("worker")["cwd"].as_str().unwrap());
    fs::write(workspace.join("done.txt"), "agent work\n").unwrap();
    expect_task(&world, "record it", "recorded edit");
    world.ok(&["send", "worker", "record it"]);
    world.until("worker", "settle with the edit", |row| {
        row["status"] == "idle" && row["diffstat"]["files"] == 1
    });

    world.jj(&repo, &["squash", "--from", "demi-worker@", "--into", "@"]);
    assert_eq!(
        fs::read_to_string(repo.join("done.txt")).unwrap(),
        "agent work\n"
    );
    let diff = world.demi(&["diff", "worker"]);
    assert!(!diff.status.success());
    let stderr = String::from_utf8_lossy(&diff.stderr);
    assert!(stderr.contains("demi-worker is stale"), "{stderr}");
    let row = world.until("worker", "show stale", |row| row["workspaceStale"] == true);
    assert_eq!(row["workspaceNotice"], Value::Null);
    let ls = world.ok(&["ls"]);
    assert!(ls.contains("stale"), "{ls}");

    // Staleness is separate from the persisted Active state. Reconciliation
    // must not auto-update it; the next turn probes it again after restart.
    world.ok(&["daemon", "restart"]);
    assert!(world.row("worker").get("workspaceStale").is_none());
    assert_eq!(
        sql(&world, "SELECT state FROM workspaces"),
        json!([["active"]])
    );
    let diff = world.demi(&["diff", "worker"]);
    assert!(!diff.status.success());
    assert!(String::from_utf8_lossy(&diff.stderr).contains("demi-worker is stale"));

    expect_task(&world, "next step", "ok: next step");
    world.ok(&["send", "worker", "next step"]);
    let show = show_until(&world, "worker", "ok: next step");
    assert!(
        !show.contains("[Demi]"),
        "no recovery commit, no note:\n{show}"
    );
    let row = world.until("worker", "settle updated", |row| {
        row["status"] == "idle" && row.get("workspaceStale").is_none()
    });
    assert_eq!(row["diffstat"]["files"], 0, "{row}");
    assert!(!workspace.join("done.txt").exists());
    assert!(world.ok(&["diff", "worker"]).contains("(no changes)"));

    // A parked agent is updated before its relaunch, too.
    fs::write(workspace.join("more.txt"), "more work\n").unwrap();
    expect_task(&world, "record more", "more work recorded");
    world.ok(&["send", "worker", "record more"]);
    world.until("worker", "settle with more", |row| {
        row["status"] == "idle" && row["diffstat"]["files"] == 1
    });
    world.ok(&["stop", "worker"]);
    world.until("worker", "park", |row| {
        row["lifecycle"]["state"] == "parked"
    });
    world.jj(&repo, &["squash", "--from", "demi-worker@", "--into", "@"]);
    expect_task(&world, "after park", "ok: after park");
    assert_eq!(
        world.ok(&["send", "worker", "after park"]),
        "worker: relaunched\n"
    );
    show_until(&world, "worker", "ok: after park");
    let row = world.until("worker", "settle relaunched", |row| {
        row["status"] == "idle" && row["diffstat"]["files"] == 0
    });
    assert!(row.get("workspaceStale").is_none(), "{row}");
}

#[test]
fn unsnapshotted_edits_of_a_stale_workspace_are_reported_to_owner_and_agent() {
    unsnapshotted_edits_survive(false);
}

#[test]
fn unsnapshotted_edits_survive_an_owner_rebase_as_a_divergent_commit() {
    unsnapshotted_edits_survive(true);
}

fn unsnapshotted_edits_survive(rebase: bool) {
    let world = World::new();
    let repo = world.repo(if rebase { "recover-rebase" } else { "recover" });
    dispatch_isolated(&world, &repo, "worker");

    // A settled workspace edit is folded into the owner, which rewrites the
    // worker's parent. An additional uncommitted edit must survive the guarded
    // stale update in its own recovery commit.
    let workspace = PathBuf::from(world.row("worker")["cwd"].as_str().unwrap());
    fs::write(workspace.join("base.txt"), "settled work\n").unwrap();
    expect_task(&world, "record base", "base recorded");
    world.ok(&["send", "worker", "record base"]);
    world.until("worker", "settle base edit", |row| {
        row["status"] == "idle" && row["diffstat"]["files"] == 1
    });
    if rebase {
        fs::write(repo.join("owner.txt"), "owner\n").unwrap();
        world.jj(&repo, &["commit", "-m", "owner work"]);
        world.jj(&repo, &["rebase", "-r", "demi-worker@", "-d", "@-"]);
    } else {
        world.jj(&repo, &["squash", "--from", "demi-worker@", "--into", "@"]);
    }

    let diff = world.demi(&["diff", "worker"]);
    assert!(!diff.status.success());
    assert!(String::from_utf8_lossy(&diff.stderr).contains("is stale"));
    world.until("worker", "mark stale", |row| row["workspaceStale"] == true);
    fs::write(workspace.join("unsaved.txt"), "unsaved worker edit\n").unwrap();

    // Slash input is not given the dynamically generated stale-note prefix;
    // the persisted notice and recovery commit below prove what refresh kept.
    expect_task(&world, "/status", "status checked");
    world.ok(&["send", "worker", "/status"]);
    let row = world.until("worker", "save stale unsnapshotted edit", |row| {
        row["status"] == "idle"
            && row.get("workspaceStale") != Some(&json!(true))
            && row["workspaceNotice"]
                .as_str()
                .is_some_and(|notice| notice.contains("unsaved.txt"))
    });
    let notice = row["workspaceNotice"].as_str().unwrap().to_owned();
    assert!(notice.contains("(unsaved.txt)"), "{notice}");
    let commit = notice_commit(&notice).to_owned();
    let restore = notice_restore(&notice).to_owned();
    let ls = world.ok(&["ls"]);
    assert!(ls.contains(&format!("worker: {notice}")));
    let show = world.ok(&["show", "worker"]);
    assert!(
        !show.contains("[Demi]"),
        "slash input defers the note:\n{show}"
    );
    assert_eq!(
        world.jj(
            &repo,
            &[
                "--ignore-working-copy",
                "file",
                "show",
                "-r",
                &commit,
                "unsaved.txt"
            ]
        ),
        "unsaved worker edit\n"
    );

    let continuation = stale_note_prompt(&notice, "carry on");
    expect_task(&world, &continuation, "recovery instructions received");
    world.ok(&["send", "worker", "carry on"]);
    let show = show_until(&world, "worker", "recovery instructions received");
    assert!(show.contains("[Demi] Your workspace was stale"), "{show}");
    assert!(show.contains(&restore), "{show}");
    assert!(show.contains(&commit), "{show}");
    let row = world.until("worker", "settle recovery prompt", |row| {
        row["status"] == "idle" && row.get("workspaceStale").is_none()
    });
    assert!(row.get("workspaceStale").is_none(), "{row}");

    // Following the report's command restores only the unsnapshotted file.
    let at = world.commit_id(&workspace, "@");
    let restored = world
        .cmd("sh")
        .current_dir(&workspace)
        .args(["-c", &restore])
        .output()
        .unwrap();
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    let changed = world.jj(
        &workspace,
        &["diff", "--name-only", "--from", &at, "--to", "@"],
    );
    assert_eq!(changed, "unsaved.txt\n");
    assert_eq!(
        fs::read_to_string(workspace.join("unsaved.txt")).unwrap(),
        "unsaved worker edit\n"
    );
}

fn notice_commit(notice: &str) -> &str {
    notice
        .strip_prefix("unsaved edits kept in commit ")
        .unwrap_or_else(|| panic!("unexpected workspace notice: {notice}"))
        .split_whitespace()
        .next()
        .unwrap()
}

fn notice_restore(notice: &str) -> &str {
    notice
        .split("run `")
        .nth(1)
        .unwrap_or_else(|| panic!("notice lacks restore command: {notice}"))
        .split('`')
        .next()
        .unwrap()
}

fn stale_note_prompt(notice: &str, input: &str) -> String {
    let rest = notice
        .strip_prefix("unsaved edits kept in commit ")
        .unwrap_or_else(|| panic!("unexpected workspace notice: {notice}"));
    let files = rest.split_once(" (").unwrap().1.split_once("):").unwrap().0;
    let commit = notice_commit(notice);
    let restore = notice_restore(notice);
    format!(
        "[Demi] Your workspace was stale (its commit was rewritten outside this workspace) and has been updated. Edits you made that weren't recorded yet ({files}) were saved in commit {commit}. Before continuing, bring back exactly those files with `{restore}`. It restores whole files: if one of them was already taken from your workspace (it may be in your parent commits now) or you changed it again since, check the result with `jj diff` and merge by hand. Then run `jj abandon {commit}` so the saved commit doesn't linger.\n\n{input}"
    )
}

fn dispatch_isolated_quiet(world: &World, repo: &Path, name: &str) -> Output {
    let prompt = format!("{name}: first task");
    expect_task(world, &prompt, "workspace ready");
    world.demi(&World::dispatch_args(repo, "main", name, &prompt))
}

/// Review P1: concurrent dispatches whose names slug alike get distinct jj
/// workspaces (jj would merge two concurrent adds of one name).
#[test]
fn concurrent_dispatches_with_colliding_names_get_distinct_workspaces() {
    let world = World::new();
    let repo = world.repo("race");
    world.config("[limits]\nwriters_per_repo = 8\n");
    let long_a = format!("{}-a", "l".repeat(40));
    let long_b = format!("{}-b", "l".repeat(40));
    let names = ["x y", "x-y", "X_Y", long_a.as_str(), long_b.as_str()];
    std::thread::scope(|scope| {
        let handles: Vec<_> = names
            .iter()
            .map(|name| scope.spawn(|| dispatch_isolated_quiet(&world, &repo, name)))
            .collect();
        for h in handles {
            let out = h.join().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    });
    let mut jj_names = Vec::new();
    let mut dirs = Vec::new();
    for name in names {
        let row = world.idle(name);
        jj_names.push(row["jjWorkspace"].as_str().unwrap().to_owned());
        dirs.push(row["cwd"].as_str().unwrap().to_owned());
    }
    let mut unique = jj_names.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), names.len(), "{jj_names:?}");
    let listed = world.jj(&repo, &["workspace", "list", "-T", "name ++ \"\\n\""]);
    for n in &jj_names {
        assert!(listed.lines().any(|l| l == n), "{n} in {listed}");
    }
    // Each jj workspace is its own directory's.
    for (n, dir) in jj_names.iter().zip(&dirs) {
        let root = world.jj(
            Path::new(dir),
            &["workspace", "root", "--ignore-working-copy"],
        );
        assert_eq!(root.trim(), dir.as_str(), "{n}");
        let at = world.commit_id(Path::new(dir), "@");
        assert_eq!(at, world.commit_id(&repo, &format!("{n}@")), "{n}");
    }
}

/// Re-review P2: dispatches from two workspaces of one repository share
/// one lock and one namespace, so same-slug names stay distinct.
#[test]
fn concurrent_same_slug_dispatches_from_two_workspaces_of_one_repo_get_distinct_names() {
    let world = World::new();
    let repo = world.repo("p2");
    let second = world.path("work/p2b");
    world.jj(
        &repo,
        &[
            "workspace",
            "add",
            "--name",
            "owner2",
            "-r",
            "main",
            second.to_str().unwrap(),
        ],
    );
    world.config("[limits]\nwriters_per_repo = 8\n");
    let pairs = [
        (&repo, "rr 1"),
        (&second, "rr-1"),
        (&repo, "RR_1"),
        (&second, "rr..1"),
    ];
    std::thread::scope(|scope| {
        let handles: Vec<_> = pairs
            .iter()
            .map(|(dir, name)| scope.spawn(|| dispatch_isolated_quiet(&world, dir, name)))
            .collect();
        for h in handles {
            let out = h.join().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    });
    let mut names: Vec<String> = pairs
        .iter()
        .map(|(_, name)| world.idle(name)["jjWorkspace"].as_str().unwrap().to_owned())
        .collect();
    let listed = world.jj(&repo, &["workspace", "list", "-T", "name ++ \"\\n\""]);
    for n in &names {
        assert!(listed.lines().any(|l| l == n), "{n} in {listed}");
    }
    names.sort();
    names.dedup();
    assert_eq!(names.len(), pairs.len(), "{names:?}");
}

/// Re-review P3: forgetting a stale workspace reports the commit jj kept
/// its unsaved edits in, and a forgotten workspace's name leaves `demi ls`.
#[test]
fn forgetting_a_stale_workspace_reports_its_kept_edits() {
    let world = World::new();
    let repo = world.repo("gone");
    dispatch_isolated(&world, &repo, "old");
    let workspace = PathBuf::from(world.row("old")["cwd"].as_str().unwrap());
    fs::write(workspace.join("done.txt"), "work\n").unwrap();
    expect_task(&world, "record it", "late edit recorded");
    world.ok(&["send", "old", "record it"]);
    world.until("old", "settle with the edit", |row| {
        row["status"] == "idle" && row["diffstat"]["files"] == 1
    });
    world.ok(&["stop", "old"]);
    world.until("old", "park", |row| row["lifecycle"]["state"] == "parked");
    world.jj(&repo, &["squash", "--from", "demi-old@", "--into", "@"]);
    fs::write(workspace.join("late.txt"), "unsaved\n").unwrap();
    assert!(world.ok(&["ls"]).contains("(demi-old@)"));

    let out = world.ok(&["forget", "old", "--delete-dir"]);
    assert!(out.contains("old: forgotten; directory deleted"), "{out}");
    let line = out
        .lines()
        .find(|l| l.contains("unsaved edits (late.txt) were kept in commit "))
        .unwrap_or_else(|| panic!("{out}"));
    let commit = line
        .split("kept in commit ")
        .nth(1)
        .unwrap()
        .split('.')
        .next()
        .unwrap();
    let files = world.jj(
        &repo,
        &["--ignore-working-copy", "diff", "--name-only", "-r", commit],
    );
    assert!(files.contains("late.txt"), "{files}");
    assert!(!workspace.exists());
    let ls = world.ok(&["ls"]);
    assert!(!ls.contains("(demi-old@)"), "{ls}");
    assert_eq!(world.row("old").get("jjWorkspace"), None);
}

/// Two stale workspaces retain their own unsnapshotted files in distinct jj
/// commits when forgotten; neither workspace's files are attributed to the other.
#[test]
fn stale_workspace_forget_attributes_kept_edits_to_each_workspace() {
    let world = World::new();
    let repo = world.repo("stale-pair");
    for name in ["p", "q"] {
        world.dispatch_isolated(&repo, "main", name, "seed workspace");
        world.idle(name);
        let workspace = PathBuf::from(world.row(name)["cwd"].as_str().unwrap());
        fs::write(workspace.join(format!("{name}-done.txt")), "settled work\n").unwrap();
        let prompt = format!("{name}: record settled work");
        expect_task(&world, &prompt, "settled work recorded");
        world.ok(&["send", name, &prompt]);
        world.until(name, "snapshot settled work", |row| {
            row["status"] == "idle" && row["diffstat"]["files"] == 1
        });
    }
    for name in ["p", "q"] {
        world.jj(
            &repo,
            &["squash", "--from", &format!("demi-{name}@"), "--into", "@"],
        );
        let workspace = PathBuf::from(world.row(name)["cwd"].as_str().unwrap());
        fs::write(
            workspace.join(format!("{name}-late.txt")),
            format!("late {name}\n"),
        )
        .unwrap();
        world.ok(&["stop", name]);
        world.until(name, "park", |row| row["lifecycle"]["state"] == "parked");
    }

    let kept_commit = |name: &str| {
        let output = world.ok(&["forget", name, "--delete-dir"]);
        let file = format!("{name}-late.txt");
        let line = output
            .lines()
            .find(|line| line.contains(&format!("unsaved edits ({file}) were kept in commit ")))
            .unwrap_or_else(|| panic!("{name} missing its kept edit: {output}"));
        line.split("kept in commit ")
            .nth(1)
            .unwrap()
            .split('.')
            .next()
            .unwrap()
            .to_owned()
    };
    let p_commit = kept_commit("p");
    let q_commit = kept_commit("q");
    assert_ne!(p_commit, q_commit);
    for (name, own, other) in [
        ("p", &p_commit, "q-late.txt"),
        ("q", &q_commit, "p-late.txt"),
    ] {
        let files = world.jj(
            &repo,
            &["--ignore-working-copy", "diff", "--name-only", "-r", own],
        );
        assert!(
            files.lines().any(|file| file == format!("{name}-late.txt")),
            "{name} commit lost its unsnapshotted edit: {files}"
        );
        assert!(
            files
                .lines()
                .all(|file| file.starts_with(&format!("{name}-"))),
            "{name} commit contains another workspace's edit: {files}"
        );
        assert!(
            !files.contains(other),
            "{name} commit contains another workspace's late edit: {files}"
        );
    }
}

/// Concurrent stale updates each preserve and report only their own workspace's
/// unsnapshotted files to the owner and the corresponding agent.
#[test]
fn concurrent_stale_updates_attribute_each_kept_commit_to_its_agent() {
    let world = World::new();
    let repo = world.repo("stale-pair-update");
    for name in ["p", "q"] {
        dispatch_isolated(&world, &repo, name);
    }
    for name in ["p", "q"] {
        let workspace = PathBuf::from(world.row(name)["cwd"].as_str().unwrap());
        fs::write(workspace.join(format!("{name}-done.txt")), "settled work\n").unwrap();
        let prompt = format!("{name}: record settled work");
        expect_task(&world, &prompt, "settled work recorded");
        world.ok(&["send", name, &prompt]);
        world.until(name, "settle workspace edit", |row| {
            row["status"] == "idle" && row["diffstat"]["files"] == 1
        });
        world.jj(
            &repo,
            &["squash", "--from", &format!("demi-{name}@"), "--into", "@"],
        );
        fs::write(
            workspace.join(format!("{name}-late.txt")),
            format!("late {name}\n"),
        )
        .unwrap();
    }
    for name in ["p", "q"] {
        let diff = world.demi(&["diff", name]);
        assert!(!diff.status.success());
        assert!(String::from_utf8_lossy(&diff.stderr).contains("is stale"));
    }

    for (_, prompt, output) in [
        ("p", "/status", "p status checked"),
        ("q", "/help", "q help checked"),
    ] {
        expect_task(&world, prompt, output);
    }
    std::thread::scope(|scope| {
        let world_ref = &world;
        let sends: Vec<_> = [("p", "/status"), ("q", "/help")]
            .into_iter()
            .map(|(name, prompt)| scope.spawn(move || world_ref.ok(&["send", name, prompt])))
            .collect();
        let outputs: Vec<_> = sends.into_iter().map(|send| send.join().unwrap()).collect();
        assert!(
            outputs.iter().any(|output| output == "p: sent\n"),
            "{outputs:?}"
        );
        assert!(
            outputs.iter().any(|output| output == "q: sent\n"),
            "{outputs:?}"
        );
    });

    let mut updates = Vec::new();
    for (name, other) in [("p", "q"), ("q", "p")] {
        let file = format!("{name}-late.txt");
        let row = world.until(name, "report its kept commit", |row| {
            row["status"] == "idle"
                && row["workspaceNotice"]
                    .as_str()
                    .is_some_and(|notice| notice.contains(&file))
        });
        let notice = row["workspaceNotice"].as_str().unwrap().to_owned();
        assert!(!notice.contains(&format!("{other}-late.txt")), "{notice}");
        let commit = notice_commit(&notice).to_owned();
        let restore = notice_restore(&notice).to_owned();
        assert_eq!(
            world.jj(
                &repo,
                &[
                    "--ignore-working-copy",
                    "file",
                    "show",
                    "-r",
                    &commit,
                    &file
                ]
            ),
            format!("late {name}\n")
        );
        updates.push((name, other, notice, commit, restore));
    }
    assert_ne!(updates[0].3, updates[1].3);
    let ls = world.ok(&["ls"]);
    for (name, _, notice, _, _) in &updates {
        assert!(ls.contains(&format!("{name}: {notice}")), "{ls}");
    }

    for (name, _, notice, _, _) in &updates {
        let continuation = stale_note_prompt(notice, "carry on");
        expect_task(
            &world,
            &continuation,
            &format!("{name} recovery instructions received"),
        );
    }
    std::thread::scope(|scope| {
        let world_ref = &world;
        let sends: Vec<_> = updates
            .iter()
            .map(|(name, ..)| scope.spawn(move || world_ref.ok(&["send", name, "carry on"])))
            .collect();
        for send in sends {
            send.join().unwrap();
        }
    });
    for (name, other, _, commit, restore) in &updates {
        let expected = format!("{name} recovery instructions received");
        let show = show_until(&world, name, &expected);
        assert!(show.contains("[Demi] Your workspace was stale"), "{show}");
        assert!(show.contains(restore), "{show}");
        assert!(show.contains(commit), "{show}");
        assert!(!show.contains(&format!("{other}-late.txt")), "{show}");
        assert!(
            !show.contains(&updates.iter().find(|u| u.0 == *other).unwrap().3),
            "{show}"
        );
    }
}

/// Observe the actual environment at the harness launch boundary, without
/// sending it a prompt or asking the scripted peer to interpret test commands.
fn record_launch_env(world: &mut World) {
    let script = r#"
set -eu
file="$HOME/env-$DEMI_AGENT_ID"
{
    printf 'DEMI_CACHE_DIR=%s\n' "${DEMI_CACHE_DIR-<unset>}"
    printf 'CARGO_TARGET_DIR=%s\n' "${CARGO_TARGET_DIR-<unset>}"
    printf 'CARGO_BUILD_TARGET_DIR=%s\n' "${CARGO_BUILD_TARGET_DIR-<unset>}"
    printf 'CARGO_BUILD_BUILD_DIR=%s\n' "${CARGO_BUILD_BUILD_DIR-<unset>}"
    printf 'DEMI_SCRATCH_DIR=%s\n' "${DEMI_SCRATCH_DIR-<unset>}"
    printf 'TMPDIR=%s\n' "${TMPDIR-<unset>}"
    printf 'WS_DIR=%s\n' "${WS_DIR-<unset>}"
    printf 'REPO_ONLY=%s\n' "${REPO_ONLY-<unset>}"
    printf 'UNRELATED=%s\n' "${UNRELATED-<unset>}"
} > "$file.tmp"
mv "$file.tmp" "$file"
exec "$0" scripted-pi "$@"
"#;
    world.extra_env.push((
        "DEMI_PI_COMMAND".into(),
        json!(["sh", "-c", script, BIN]).to_string(),
    ));
}

fn agent_env(world: &World, agent: &str, name: &str) -> String {
    let row = world.row(agent);
    let path = world.path(&format!("home/env-{}", row["id"].as_str().unwrap()));
    assert!(
        common::wait(|| path.is_file()),
        "no launch environment: {path:?}"
    );
    let env = fs::read_to_string(&path).unwrap();
    let key = format!("{name}=");
    env.lines()
        .find_map(|line| line.strip_prefix(&key))
        .unwrap_or_else(|| panic!("{name} missing from {path:?}"))
        .to_owned()
}

/// Every agent in a Demi workspace gets that workspace's `DEMI_CACHE_DIR`
/// outside its working copy; external shared agents get a per-checkout one; configured
/// `[launch.env]` templates expand against them; forget keeps the cache and
/// `--delete-dir` deletes it, never another directory.
#[test]
fn workspace_cache_dir_and_launch_env_follow_the_workspace() {
    let mut world = World::new();
    record_launch_env(&mut world);
    let repo = world.repo("cachey");
    let caches = world.path("home/.cache/demi");
    // The cache base can already exist and must keep its permissions.
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(&caches).unwrap();
    fs::set_permissions(&caches, fs::Permissions::from_mode(0o755)).unwrap();
    world.config(format!(
            "[launch.env]\nCARGO_TARGET_DIR = '{{cache}}/target'\nWS_DIR = '{{workspace}}'\n\n[repos.\"{}\".env]\nREPO_ONLY = 'yes {{repo}}'\n",
            repo.display()
        ));
    dispatch_isolated(&world, &repo, "w");
    let workspace = PathBuf::from(world.row("w")["cwd"].as_str().unwrap());
    let ws_id = world.row("w")["workspaceId"].as_str().unwrap().to_owned();
    assert_eq!(
        fs::metadata(&caches).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let cache = PathBuf::from(agent_env(&world, "w", "DEMI_CACHE_DIR"));
    assert!(cache.is_dir() && !cache.starts_with(&workspace));
    assert_eq!(cache, caches.join("scopes/v1/workspace").join(&ws_id));
    for (key, leaf) in [
        ("CARGO_BUILD_TARGET_DIR", "target"),
        ("CARGO_BUILD_BUILD_DIR", "target"),
        ("DEMI_SCRATCH_DIR", "scratch"),
        ("TMPDIR", "tmp"),
    ] {
        assert_eq!(
            agent_env(&world, "w", key),
            cache.join(leaf).display().to_string()
        );
    }
    assert_eq!(
        agent_env(&world, "w", "CARGO_TARGET_DIR"),
        cache.join("target").display().to_string()
    );
    assert_eq!(
        agent_env(&world, "w", "WS_DIR"),
        workspace.display().to_string()
    );
    assert_eq!(
        agent_env(&world, "w", "REPO_ONLY"),
        format!("yes {}", fs::canonicalize(&repo).unwrap().display())
    );

    // Cwd alone does not grant membership: the owner explicitly joins the
    // selected registered workspace and shares its cache.
    expect_task(&world, "inside task", "inside workspace ready");
    world.ok(&[
        "dispatch",
        "--join",
        &ws_id,
        "--cwd",
        workspace.to_str().unwrap(),
        "--name",
        "inside",
        "inside task",
    ]);
    world.idle("inside");
    assert_eq!(
        agent_env(&world, "inside", "DEMI_CACHE_DIR"),
        cache.display().to_string()
    );

    // A worker's child that names no workspace shares its caller's registered
    // workspace and cache; cwd alone does not grant workspace membership.
    let w_id = world.row("w")["id"].as_str().unwrap().to_owned();
    world.expect_case("worker", vec![held_task("joined task")]);
    world.demi_as(
        &workspace,
        &w_id,
        &["dispatch", "--name", "joined", "joined task"],
    );
    let joined_row = world.until("joined", "start its turn", |row| {
        row["status"] == "thinking"
    });
    assert_eq!(joined_row["workspaceId"], ws_id.as_str());
    assert_eq!(
        agent_env(&world, "joined", "DEMI_CACHE_DIR"),
        cache.display().to_string()
    );

    // Shared mode in the owner's checkout: a per-working-copy cache, and no
    // `{workspace}` to expand.
    expect_task(&world, "shared task", "shared workspace ready");
    world.ok(&[
        "dispatch",
        "--shared",
        "--cwd",
        repo.to_str().unwrap(),
        "--name",
        "shared",
        "shared task",
    ]);
    world.idle("shared");
    let shared = agent_env(&world, "shared", "DEMI_CACHE_DIR");
    assert!(
        Path::new(&shared).starts_with(caches.join("scopes/v1/checkout")),
        "{shared}"
    );
    assert_ne!(Path::new(&shared), cache);
    assert_eq!(agent_env(&world, "shared", "WS_DIR"), "<unset>");
    assert_eq!(
        agent_env(&world, "shared", "CARGO_TARGET_DIR"),
        format!("{shared}/target")
    );

    // Choose keep or delete on the first forget. A kept directory is not
    // later eligible for recursive deletion because its identity can change.
    let unrelated = caches.join("owner-files");
    fs::create_dir_all(&unrelated).unwrap();
    // A matching workspace ID in an unmanaged path grants no deletion rights.
    let matching_id = caches.join("ws").join(&ws_id);
    fs::create_dir_all(&matching_id).unwrap();
    fs::write(matching_id.join("keep"), "owner data").unwrap();
    fs::write(cache.join("artifact"), "built").unwrap();
    dispatch_isolated(&world, &repo, "kept");
    let kept_workspace = PathBuf::from(world.row("kept")["cwd"].as_str().unwrap());
    let kept_cache = PathBuf::from(agent_env(&world, "kept", "DEMI_CACHE_DIR"));
    assert_ne!(kept_cache, cache);
    fs::write(kept_cache.join("artifact"), "retain").unwrap();
    world.ok(&["stop", "w", "inside", "joined", "kept", "--kill"]);
    assert!(world.ok(&["forget", "kept"]).contains("directory kept"));
    assert!(kept_cache.join("artifact").exists() && kept_workspace.exists());
    world.ok(&["remove", "inside", "joined"]);
    assert!(
        world
            .ok(&["forget", "w", "--delete-dir"])
            .contains("directory deleted")
    );
    assert!(!cache.exists() && !workspace.exists());
    assert!(unrelated.exists());
    assert_eq!(
        fs::read_to_string(matching_id.join("keep")).unwrap(),
        "owner data"
    );
    assert!(PathBuf::from(&shared).exists());
}

/// A cache directory that can't be deleted never undoes the forget: the
/// workspace is recorded forgotten first, and the failure is reported with
/// its path. Read-only directories inside the cache (Go's module cache) are
/// made writable and deleted.
#[test]
fn a_cache_delete_failure_still_forgets_the_workspace_and_names_the_path() {
    use std::os::unix::fs::PermissionsExt;
    let mut world = World::new();
    record_launch_env(&mut world);
    let repo = world.repo("cachefail");
    dispatch_isolated(&world, &repo, "ro");
    dispatch_isolated(&world, &repo, "stuck");
    let cache_of = |name: &str| PathBuf::from(agent_env(&world, name, "DEMI_CACHE_DIR"));
    let (ro_cache, stuck_cache) = (cache_of("ro"), cache_of("stuck"));
    let list = rpc(&world, "cache.list", json!({}));
    let stuck_id = list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == stuck_cache.to_str().unwrap())
        .unwrap()["scopeId"]
        .as_str()
        .unwrap();
    world.ok(&["stop", "ro", "stuck", "--kill"]);

    // `chmod 555` directories inside the cache are deleted with it.
    let module = ro_cache.join("go/pkg/mod/x@v1");
    fs::create_dir_all(&module).unwrap();
    fs::write(module.join("x.go"), "package x\n").unwrap();
    for dir in [module.as_path(), module.parent().unwrap()] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
    }
    let out = world.demi(&["forget", "ro", "--delete-dir"]);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).is_empty(), "{out:?}");
    assert!(!ro_cache.exists());

    // Substituting the cache leaf with a link cannot delete the target and
    // does not undo the already completed source forget.
    let original = stuck_cache.with_extension("original");
    fs::rename(&stuck_cache, &original).unwrap();
    std::os::unix::fs::symlink(&original, &stuck_cache).unwrap();
    let out = world.demi(&["forget", "stuck", "--delete-dir"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("forgotten; directory deleted"),
        "{out:?}"
    );
    assert!(
        stderr.contains("warning: cache directory not deleted")
            && stderr.contains(&stuck_cache.display().to_string()),
        "{stderr}"
    );
    assert!(stuck_cache.is_symlink() && original.is_dir());
    fs::remove_file(&stuck_cache).unwrap();
    fs::rename(&original, &stuck_cache).unwrap();
    assert!(
        world.row("stuck")["jjWorkspace"].is_null(),
        "recorded forgotten"
    );
    let list = world.jj(&repo, &["workspace", "list"]);
    assert!(!list.contains("demi-stuck"), "{list}");
    world.restart();
    world.ok(&["cache", "prune", stuck_id, "--apply"]);
    assert!(!stuck_cache.exists());
}

#[test]
fn combined_remove_retries_only_its_own_pending_cache_after_source_is_gone() {
    let mut world = World::new();
    record_launch_env(&mut world);
    let repo = world.repo("combined-cache-retry");
    dispatch_isolated(&world, &repo, "lead");
    let source = PathBuf::from(world.row("lead")["cwd"].as_str().unwrap());
    let cache = PathBuf::from(agent_env(&world, "lead", "DEMI_CACHE_DIR"));
    world.ok(&["stop", "lead", "--kill"]);
    let original = cache.with_extension("original");
    fs::rename(&cache, &original).unwrap();
    std::os::unix::fs::symlink(&original, &cache).unwrap();
    let remove = ["remove", "lead", "--forget-workspace"];
    let first = world.demi(&remove);
    assert!(!first.status.success());
    assert!(String::from_utf8_lossy(&first.stderr).contains("agent kept"));
    assert!(!source.exists());
    fs::remove_file(&cache).unwrap();
    fs::rename(original, &cache).unwrap();
    world.restart();
    world.ok(&remove);
    assert!(!cache.exists() && !source.exists());
    assert!(!world.rows().iter().any(|row| row["name"] == "lead"));
}

#[test]
fn repeated_forget_cannot_delete_replacement_source_or_touch_its_working_copy() {
    let world = World::new();
    let repo = world.repo("cache-replacement");
    dispatch_isolated(&world, &repo, "test-kept");
    let old = world.row("test-kept");
    let source = PathBuf::from(old["cwd"].as_str().unwrap());
    let name = old["jjWorkspace"].as_str().unwrap();
    world.ok(&["stop", "test-kept", "--kill"]);
    world.ok(&["forget", "test-kept"]);
    fs::rename(&source, source.with_extension("kept")).unwrap();
    world.jj(
        &repo,
        &[
            "workspace",
            "add",
            "--name",
            name,
            "-r",
            "main",
            source.to_str().unwrap(),
        ],
    );
    let sentinel = source.join("keep-replacement");
    fs::write(&sentinel, "replacement").unwrap();
    let unchanged = world.commit_id(&source, "@");
    let repeated = world.demi(&["forget", "test-kept", "--delete-dir"]);
    assert!(!repeated.status.success());
    let remove = world.demi(&["remove", "test-kept", "--forget-workspace"]);
    assert!(!remove.status.success());
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "replacement");
    assert_eq!(
        world.commit_id(&source, "@"),
        unchanged,
        "must not snapshot the replacement"
    );
    assert!(
        world
            .jj(&repo, &["--ignore-working-copy", "workspace", "list"])
            .contains(name)
    );
}

#[test]
fn destructive_remove_retires_a_creating_cache_with_no_leaf() {
    let mut world = World::new();
    record_launch_env(&mut world);
    let repo = world.repo("cache-mkdir-failed");
    dispatch_isolated(&world, &repo, "stuck");
    let source = PathBuf::from(world.row("stuck")["cwd"].as_str().unwrap());
    let cache = PathBuf::from(agent_env(&world, "stuck", "DEMI_CACHE_DIR"));
    world.ok(&["stop", "stuck", "--kill"]);
    // Reproduce the durable state after creation intent but before mkdir
    // could make a leaf, e.g. due to ENOSPC. Only this test DB is modified.
    fs::remove_dir_all(&cache).unwrap();
    sql(
        &world,
        "UPDATE cache_scopes SET state='creating', leaf_dev=NULL, leaf_ino=NULL, generation=NULL",
    );
    world.ok(&["remove", "stuck", "--forget-workspace"]);
    assert!(!source.exists());
    assert!(!cache.exists());
    assert!(!world.rows().iter().any(|row| row["name"] == "stuck"));
}

#[test]
fn recycled_cache_inode_cannot_supply_a_missing_generation_witness() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut world = World::new();
    record_launch_env(&mut world);
    let repo = world.repo("cache-witness");
    dispatch_isolated(&world, &repo, "lead");
    let cache = PathBuf::from(agent_env(&world, "lead", "DEMI_CACHE_DIR"));
    let scope = format!(
        "workspace:{}",
        world.row("lead")["workspaceId"].as_str().unwrap()
    );
    world.ok(&["stop", "lead", "--kill"]);
    fs::rename(&cache, cache.with_extension("original")).unwrap();
    fs::create_dir(&cache).unwrap();
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o700)).unwrap();
    let sentinel = cache.join("do-not-delete");
    fs::write(&sentinel, "replacement").unwrap();
    // Simulate a dev/inode match after reuse without assuming a particular
    // filesystem's allocation strategy. The durable generation is unchanged.
    let metadata = fs::metadata(&cache).unwrap();
    sql(
        &world,
        &format!(
            "UPDATE cache_scopes SET leaf_dev='{}', leaf_ino='{}'",
            metadata.dev(),
            metadata.ino()
        ),
    );
    let blocked = world.demi(&["cache", "prune", &scope, "--apply"]);
    assert!(!blocked.status.success());
    assert!(
        String::from_utf8_lossy(&blocked.stderr).contains("witness"),
        "{blocked:?}"
    );
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "replacement");
}

#[test]
fn xdg_cache_inside_checkout_is_refused_without_creating_outputs() {
    let mut world = World::new();
    let repo = world.repo("bad-cache-root");
    let bad = repo.join("cache-home");
    world
        .extra_env
        .push(("XDG_CACHE_HOME".into(), bad.display().to_string()));
    world.ok(&["ls"]);
    rpc(
        &world,
        "agents.spawn",
        json!({
            "role":"worker", "name":"source-cache", "cwd":repo, "workspace":{"kind":"shared"}
        }),
    );
    let row = world.until("source-cache", "refuse a cache inside source", |w| {
        w["lifecycle"]["state"] == "failed"
    });
    assert!(row.to_string().contains("cache"), "{row}");
    assert!(
        !bad.exists(),
        "even directory provisioning must not write into source"
    );
}

/// Owner journey: keep a lead's source, inspect a protected cache while a
/// joiner is live, prune at quiescence, then resume with an empty cache.
#[test]
fn owner_prunes_a_retained_workspace_cache_and_resumes_cold() {
    let mut world = World::new();
    record_launch_env(&mut world);
    let repo = world.repo("retained-cache");
    dispatch_isolated(&world, &repo, "lead");
    let lead = world.row("lead");
    let ws = lead["workspaceId"].as_str().unwrap();
    let source = PathBuf::from(lead["cwd"].as_str().unwrap());
    let cache = PathBuf::from(agent_env(&world, "lead", "DEMI_CACHE_DIR"));
    fs::write(source.join("retained.txt"), "source").unwrap();
    fs::write(cache.join("scratch/output"), "generated").unwrap();

    // Unmanaged neighbors under the cache base are never inventory entries
    // or prune candidates, regardless of their directory names.
    let unmanaged = world.path("home/.cache/demi");
    for neighbor in ["ws", "repo", "owner-files"] {
        fs::create_dir_all(unmanaged.join(neighbor)).unwrap();
        fs::write(unmanaged.join(neighbor).join("keep"), "owner data").unwrap();
    }
    let list = rpc(&world, "cache.list", json!({}));
    let entries = list["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{list}");
    assert_eq!(list.as_object().unwrap().len(), 1, "{list}");
    let list_json: serde_json::Value =
        serde_json::from_str(&world.ok(&["cache", "list", "--json"])).unwrap();
    assert_eq!(list_json, list);
    let display = world.ok(&["cache", "list"]);
    assert!(display.contains(cache.to_str().unwrap()), "{display}");
    for neighbor in ["ws", "repo", "owner-files"] {
        assert!(
            !display.contains(unmanaged.join(neighbor).to_str().unwrap()),
            "{display}"
        );
    }
    let entry = entries
        .iter()
        .find(|e| e["path"] == cache.to_str().unwrap())
        .unwrap();
    let id = entry["scopeId"].as_str().unwrap();
    let worker_denied = world
        .cmd(BIN)
        .current_dir(&source)
        .env("DEMI_AGENT_ID", lead["id"].as_str().unwrap())
        .env("DEMI_SOCKET", world.path("rt/demid.sock"))
        .args(["cache", "prune", id, "--apply"])
        .output()
        .unwrap();
    assert!(!worker_denied.status.success());
    expect_task(&world, "join task", "joined correctly");
    world.ok(&[
        "dispatch",
        "--join",
        ws,
        "--cwd",
        source.to_str().unwrap(),
        "--name",
        "joined",
        "join task",
    ]);
    world.idle("joined");
    world.ok(&["stop", "lead", "--kill"]);
    let blocked = rpc(&world, "cache.prune", json!({"scopeId":id}));
    assert!(!blocked["entry"]["blockers"].as_array().unwrap().is_empty());
    assert!(
        !world
            .demi(&["cache", "prune", id, "--apply"])
            .status
            .success()
    );
    assert!(cache.join("scratch/output").is_file());
    world.ok(&["stop", "joined", "--kill"]);
    world.ok(&["cache", "prune", id]);
    assert!(
        cache.join("scratch/output").is_file(),
        "preview is read-only"
    );
    world.ok(&["cache", "prune", id, "--apply"]);
    assert!(!cache.exists());
    for neighbor in ["ws", "repo", "owner-files"] {
        assert_eq!(
            fs::read_to_string(unmanaged.join(neighbor).join("keep")).unwrap(),
            "owner data"
        );
    }
    assert_eq!(
        fs::read_to_string(source.join("retained.txt")).unwrap(),
        "source"
    );
    assert_eq!(world.row("lead")["workspaceId"], ws);
    world.ok(&["resume", "lead"]);
    world.idle("lead");
    assert!(cache.join("scratch").is_dir());
    assert!(!cache.join("scratch/output").exists());
}

#[test]
fn queued_join_blocks_cache_prune_even_if_the_creator_is_dormant() {
    let mut world = World::new();
    record_launch_env(&mut world);
    world.config("[limits]\nmax_running = 1\n");
    let repo = world.repo("queue-cache");
    dispatch_isolated(&world, &repo, "lead");
    let lead = world.row("lead");
    let ws = lead["workspaceId"].as_str().unwrap();
    let cwd = lead["cwd"].as_str().unwrap();
    let cache = agent_env(&world, "lead", "DEMI_CACHE_DIR");
    let list = rpc(&world, "cache.list", json!({}));
    let id = list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == cache)
        .unwrap()["scopeId"]
        .as_str()
        .unwrap();
    world.ok(&["stop", "lead", "--kill"]);
    let hold = "hold queue capacity";
    world.expect_case("worker", vec![held_task(hold)]);
    world.ok(&World::dispatch_args(&repo, "main", "blocker", hold));
    world.until("blocker", "hold the only launch slot", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] != "idle"
    });
    world.ok(&[
        "dispatch",
        "--join",
        ws,
        "--cwd",
        cwd,
        "--name",
        "queued",
        "queued task",
    ]);
    world.until("queued", "wait for admission", |row| {
        row["lifecycle"]["state"] == "queued"
    });
    let preview = rpc(&world, "cache.prune", json!({"scopeId":id}));
    assert!(!preview["entry"]["blockers"].as_array().unwrap().is_empty());
    assert!(
        !world
            .demi(&["cache", "prune", id, "--apply"])
            .status
            .success()
    );
    assert!(Path::new(&cache).is_dir());
    world.ok(&["stop", "queued", "--kill"]);
    world.ok(&["cache", "prune", id, "--apply"]);
    assert!(!Path::new(&cache).exists());
}

#[test]
fn shared_checkout_cache_survives_a_dormant_claim_but_not_owner_prune() {
    let mut world = World::new();
    record_launch_env(&mut world);
    let repo = world.repo("external-cache");
    expect_task(&world, "external build", "external checkout ready");
    world.ok(&[
        "dispatch",
        "--shared",
        "--cwd",
        repo.to_str().unwrap(),
        "--name",
        "external",
        "external build",
    ]);
    world.idle("external");
    let cache = agent_env(&world, "external", "DEMI_CACHE_DIR");
    let list = rpc(&world, "cache.list", json!({}));
    let id = list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == cache)
        .unwrap()["scopeId"]
        .as_str()
        .unwrap();
    world.ok(&["stop", "external", "--kill"]);
    assert!(
        !world
            .demi(&["cache", "prune", id, "--apply"])
            .status
            .success()
    );
    world.ok(&["remove", "external"]);
    assert!(Path::new(&cache).exists());
    world.ok(&["cache", "prune", id, "--apply"]);
    assert!(!Path::new(&cache).exists() && repo.join("seed.txt").is_file());
}

/// A worker's child shares its caller's registered workspace for the same
/// repository and an existing mapped subdirectory. A cross-repo cwd must be
/// explicitly isolated, and a missing mapped subdirectory is refused.
#[test]
fn a_worker_child_shares_parent_workspace_only_for_valid_mapped_paths() {
    let world = World::new();
    let repo = world.repo("parentrepo");
    let other = world.repo("otherrepo");
    dispatch_isolated(&world, &repo, "lead");
    let workspace = PathBuf::from(world.row("lead")["cwd"].as_str().unwrap());
    let ws_id = world.row("lead")["workspaceId"]
        .as_str()
        .unwrap()
        .to_owned();
    fs::create_dir_all(workspace.join("sub/dir")).unwrap();
    let lead_id = world.row("lead")["id"].as_str().unwrap().to_owned();
    let child = |name: &str, cwd: &Path| {
        let task = format!("{name}: task");
        world.expect_case("worker", vec![held_task(&task)]);
        world.demi_as(
            &workspace,
            &lead_id,
            &[
                "dispatch",
                "--cwd",
                cwd.to_str().unwrap(),
                "--name",
                name,
                &task,
            ],
        );
        world.until(name, "start its turn", |row| row["status"] == "thinking")
    };
    let sub = child("sub", &workspace.join("sub/dir"));
    assert_eq!(sub["workspaceId"], ws_id.as_str());
    assert_eq!(sub["cwd"], workspace.join("sub/dir").display().to_string());

    // A worker cannot fall back to a different repository's ordinary
    // checkout. Its cross-repo dispatch must explicitly request isolation.
    let implicit_external = world
        .cmd(BIN)
        .current_dir(&workspace)
        .env("DEMI_AGENT_ID", &lead_id)
        .env("DEMI_SOCKET", world.path("rt/demid.sock"))
        .args([
            "dispatch",
            "--cwd",
            other.to_str().unwrap(),
            "--name",
            "implicit-external",
            "must refuse",
        ])
        .output()
        .unwrap();
    assert!(!implicit_external.status.success());
    assert!(
        !world
            .rows()
            .iter()
            .any(|row| row["name"] == "implicit-external"),
        "failed cross-repo placement leaves no worker row"
    );
    world.expect_case("worker", vec![held_task("explicit external workspace")]);
    let explicit_external = world.demi_as(
        &workspace,
        &lead_id,
        &[
            "dispatch",
            "--isolated",
            "--base",
            "main",
            "--cwd",
            other.to_str().unwrap(),
            "--name",
            "elsewhere",
            "explicit external workspace",
        ],
    );
    assert!(
        explicit_external.starts_with("elsewhere "),
        "{explicit_external}"
    );
    let elsewhere = world.until("elsewhere", "start in external workspace", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "thinking"
    });
    assert!(elsewhere["workspaceId"].is_string(), "{elsewhere}");
    assert_ne!(elsewhere["cwd"], other.display().to_string());
    assert_eq!(
        sql(
            &world,
            &format!(
                "SELECT repo_root FROM workspaces WHERE id = '{}'",
                elsewhere["workspaceId"].as_str().unwrap()
            )
        )[0][0],
        fs::canonicalize(&other).unwrap().display().to_string()
    );

    // The repository's main checkout is the same repository: the child
    // shares the parent's workspace, never the owner's working copy.
    let main = child("main", &repo);
    assert_eq!(main["workspaceId"], ws_id.as_str(), "{main}");
    assert_eq!(main["cwd"], workspace.display().to_string());
    fs::create_dir_all(repo.join("sub/dir")).unwrap();
    let mainsub = child("mainsub", &repo.join("sub/dir"));
    assert_eq!(mainsub["workspaceId"], ws_id.as_str(), "{mainsub}");
    assert_eq!(
        mainsub["cwd"],
        workspace.join("sub/dir").display().to_string()
    );
    // Cwd alone does not grant a fallback to the workspace root when its
    // mapped subdirectory is missing. This must refuse before a launch.
    fs::create_dir_all(repo.join("only-main")).unwrap();
    let launches_before = sql(&world, "SELECT COUNT(*) FROM launches")[0][0].clone();
    let missing = world
        .cmd(BIN)
        .current_dir(&workspace)
        .env("DEMI_AGENT_ID", &lead_id)
        .env("DEMI_SOCKET", world.path("rt/demid.sock"))
        .args([
            "dispatch",
            "--cwd",
            repo.join("only-main").to_str().unwrap(),
            "--name",
            "missing",
            "must refuse",
        ])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(!world.rows().iter().any(|row| row["name"] == "missing"));
    assert_eq!(
        sql(&world, "SELECT COUNT(*) FROM launches")[0][0],
        launches_before
    );
    // A non-canonical cwd is stored normalized.
    let dotted = child("dotted", &workspace.join("sub/dir/../.."));
    assert_eq!(dotted["cwd"], workspace.display().to_string());
}

/// A `[launch.env]` template skipped for want of a place is unset, never
/// inherited from demid's own environment (which may hold another agent's
/// per-workspace value when demid was started from inside one).
#[test]
fn skipped_launch_env_templates_are_unset_not_inherited_from_demid() {
    let mut world = World::new();
    record_launch_env(&mut world);
    world.config("[launch.env]\nCARGO_TARGET_DIR = '{cache}/target'\nWS_DIR = '{workspace}'\n");
    // The first command starts demid with this environment.
    expect_task(&world, "plain launch env task", "plain launch verified");
    let out = world
        .cmd(BIN)
        .env("CARGO_TARGET_DIR", "/another/agents/target")
        .env("CARGO_BUILD_TARGET_DIR", "/another/agents/target")
        .env("CARGO_BUILD_BUILD_DIR", "/another/agents/build")
        .env("WS_DIR", "/another/agents/workspace")
        .env("DEMI_CACHE_DIR", "/another/agents/cache")
        .env("DEMI_SCRATCH_DIR", "/another/agents/cache/scratch")
        .env("TMPDIR", "/another/agents/cache/tmp")
        .env("UNRELATED", "kept")
        .args(["dispatch", "--name", "plain", "plain launch env task"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    world.idle("plain");
    // `work` is no repository: no cache and no workspace for this agent.
    for name in [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
        "WS_DIR",
        "DEMI_CACHE_DIR",
        "DEMI_SCRATCH_DIR",
        "TMPDIR",
    ] {
        assert_eq!(agent_env(&world, "plain", name), "<unset>", "{name}");
    }
    assert_eq!(agent_env(&world, "plain", "UNRELATED"), "kept");
    let error = world
        .client()
        .request(
            "agents.spawn",
            json!({
                "name":"bad-route", "role":"worker", "cwd":world.path("work"),
                "env":{"CARGO_BUILD_BUILD_DIR":"/not-a-managed-output"}
            }),
        )
        .unwrap_err();
    assert!(format!("{error:?}").contains("CARGO_BUILD_BUILD_DIR"));
    assert!(!world.rows().iter().any(|row| row["name"] == "bad-route"));
}

#[test]
fn director_can_reap_a_previously_registered_direct_lead_only_through_combined_removal() {
    use nix::fcntl::{Flock, FlockArg};

    let mut world = World::new();
    world.start_daemon(&[]);
    let repo = world.repo("director-cleanup");
    let mut owner = world.client();
    let director_id = common::ensure_director(&mut owner);
    let mut director = world.agent_client(&director_id);
    let spawn_isolated = |caller: &mut common::Client, name: &str, cwd: &Path| {
        let task = format!("{name}: task");
        world.expect_case("worker", vec![held_task(&task)]);
        let id = caller.id(
            "agents.spawn",
            json!({"role":"worker", "cwd":cwd, "name":name, "task":task,
                "workspace":{"kind":"isolated", "base":"main"}}),
        );
        world.until(name, "start its turn", |row| row["status"] == "thinking");
        id
    };
    let remove_args = |id: &str| json!({"id":id,"workspace":"forget"});
    let refuse = |caller: &mut common::Client, method: &str, params: Value, why: &str| {
        let error = caller.request(method, params).unwrap_err();
        assert_eq!(error["code"], demi_protocol::daemon::RpcError::REFUSED);
        assert!(error["message"].as_str().unwrap().contains(why), "{error}");
    };
    let lead_id = spawn_isolated(&mut director, "lead", &repo);
    let lead = world.row("lead");
    let path = PathBuf::from(lead["cwd"].as_str().unwrap());
    let inventory = rpc(&world, "cache.list", json!({}));
    let cache = PathBuf::from(
        inventory["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["sourceRoot"] == lead["cwd"])
            .unwrap()["path"]
            .as_str()
            .unwrap(),
    );
    let jj_name = lead["jjWorkspace"].as_str().unwrap();
    assert!(cache.is_dir());
    refuse(
        &mut director,
        "agents.remove",
        remove_args(&lead_id),
        "live harness",
    );

    let mut lead_client = world.agent_client(&lead_id);
    let nested_id = spawn_isolated(&mut lead_client, "nested", &path);
    let unrelated_id = spawn_isolated(&mut owner, "unrelated", &repo);
    world.expect_case("worker", vec![held_task("joiner task")]);
    let joiner = director.id(
        "agents.spawn",
        json!({"role":"worker", "cwd":path,
        "name":"joiner", "task":"joiner task",
        "workspace":{"kind":"join", "workspace_id":lead["workspaceId"]}}),
    );
    world.until("joiner", "start its turn", |row| {
        row["status"] == "thinking"
    });
    world.ok(&["stop", "lead", "nested", "unrelated", "joiner", "--kill"]);

    // Use the same registered creator and project lead after reopening the DB.
    world.restart();
    let mut owner = world.client();
    let mut director = world.agent_client(&director_id);
    let mut lead_client = world.agent_client(&lead_id);
    refuse(
        &mut director,
        "agents.remove",
        remove_args(&nested_id),
        "project lead",
    );
    // Director threads deny an outside-tree target before workspace checks.
    refuse(
        &mut director,
        "agents.remove",
        remove_args(&unrelated_id),
        "outside your reach",
    );
    refuse(
        &mut director,
        "agents.remove",
        remove_args(&joiner),
        "joined-agent removal",
    );
    for delete_dir in [false, true] {
        refuse(
            &mut director,
            "workspaces.forget",
            json!({"id":lead_id,"deleteDir":delete_dir}),
            "requires owner CLI/TUI or its project lead",
        );
    }
    refuse(
        &mut director,
        "agents.remove",
        remove_args(&lead_id),
        "still has children",
    );
    assert_eq!(
        lead_client.ok("agents.remove", remove_args(&nested_id))["workspaceForgotten"],
        true
    );
    refuse(
        &mut director,
        "agents.remove",
        remove_args(&lead_id),
        "still used by agent(s): joiner",
    );
    assert!(path.is_dir() && cache.is_dir());
    assert_eq!(owner.row(&lead_id)["jjWorkspace"], jj_name);

    // The owner can remove a dormant joiner without forgetting the workspace
    // and still has explicit cleanup authority over a separate project.
    owner.ok("agents.remove", json!({"id":joiner,"workspace":"keep"}));
    assert_eq!(
        owner.ok("agents.remove", remove_args(&unrelated_id))["workspaceForgotten"],
        true
    );

    // Even a stopped lead cannot be reaped with the writer fence held.
    let lock = fs::OpenOptions::new()
        .write(true)
        .open(world.agent_dir(&lead_id).join("shim.lock"))
        .unwrap();
    let guard = Flock::lock(lock, FlockArg::LockExclusiveNonblock).unwrap();
    refuse(
        &mut director,
        "agents.remove",
        remove_args(&lead_id),
        "session writer",
    );
    drop(guard);

    // A path substitution must still fail verification, with no mutation.
    let moved = path.with_extension("saved");
    fs::rename(&path, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &path).unwrap();
    refuse(
        &mut director,
        "agents.remove",
        remove_args(&lead_id),
        "not a Demi-created workspace",
    );
    assert!(path.is_symlink() && moved.is_dir() && cache.is_dir());
    assert_eq!(owner.row(&lead_id)["jjWorkspace"], jj_name);
    fs::remove_file(&path).unwrap();
    fs::rename(moved, &path).unwrap();

    assert_eq!(
        director.ok("agents.remove", remove_args(&lead_id))["workspaceForgotten"],
        true
    );
    assert!(!path.exists() && !cache.exists());
    assert!(!world.jj(&repo, &["workspace", "list"]).contains(jj_name));
    assert!(!world.rows().iter().any(|row| row["id"] == lead_id));
}

/// `demi remove lead kid` removes leaf first, whatever the order given, and
/// disposes the registered workspace only when it reaches its creator.
#[test]
fn remove_takes_children_first_and_forgets_the_original_creator_workspace() {
    let world = World::new();
    let repo = world.repo("removerepo");
    dispatch_isolated(&world, &repo, "lead");
    let workspace = PathBuf::from(world.row("lead")["cwd"].as_str().unwrap());
    let lead_id = world.row("lead")["id"].as_str().unwrap().to_owned();
    world.expect_case("worker", vec![held_task("kid: task")]);
    world.demi_as(
        &workspace,
        &lead_id,
        &["dispatch", "--name", "kid", "kid: task"],
    );
    let kid = world.until("kid", "start its turn", |row| row["status"] == "thinking");
    assert_eq!(kid["workspaceId"], world.row("lead")["workspaceId"]);
    world.ok(&["stop", "lead", "kid", "--kill"]);
    let out = world.ok(&["remove", "lead", "kid", "--forget-workspace"]);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines, ["kid: removed", "lead: removed"], "{out}");
    assert!(
        !workspace.exists(),
        "creator cleanup deletes the registered workspace"
    );
}
