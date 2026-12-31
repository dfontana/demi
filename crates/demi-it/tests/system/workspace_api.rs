//! Workspace RPC and CLI outcomes against disposable jj repositories and the scripted Pi peer.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use crate::common;
use common::{BIN, WAIT, World, pi_pid, sql, wait_for_child_exit};
use serde_json::{Value, json};

fn canonical_path(path: impl AsRef<Path>) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

impl World {
    fn for_workspace_api() -> Self {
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

    /// `demi agent dispatch --isolated` of a named task off `base` in `repo`.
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
    ) -> [&'a str; 10] {
        [
            "agent",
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

    fn bookmarked_repo(&self, name: &str) -> PathBuf {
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
fn settled_workspace_diffstat_is_persisted_and_cli_removal_guards_shared_users() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("review");
    let dispatch = world.dispatch_isolated(&repo, "main", "reviewer", "initial task");
    let id = dispatch.split_whitespace().nth(1).unwrap().to_owned();
    world.idle("reviewer");
    let workspace = PathBuf::from(world.row("reviewer")["cwd"].as_str().unwrap());
    fs::write(workspace.join("settled.txt"), "settled edit\n").unwrap();
    expect_task(&world, "record the edit", "edit recorded");
    world.ok(&["message", "send", "reviewer", "record the edit"]);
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
    let rpc_diff = rpc(&world, "workspaces.diff", json!({"id":id.as_str()}));
    assert!(
        rpc_diff.as_str().unwrap().contains("+settled edit"),
        "{rpc_diff}"
    );
    let ls = world.ok(&["agent", "ls"]);
    assert!(ls.contains("DIFF") && ls.contains("+1 -0"), "{ls}");

    // Keep the RPC-level workspace safeguard covered while the public CLI
    // exposes only agent removal. Workspace inspection uses JJ itself above.
    let refused = world
        .client()
        .request("workspaces.forget", json!({"id":id, "deleteDir":true}))
        .unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("still used by agent(s): reviewer"),
        "{refused}"
    );

    // A second agent joining the same workspace remains a user after the
    // creator is stopped, so default removal must continue to refuse.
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
    world.ok(&["agent", "stop", "reviewer", "--kill"]);
    world.until("reviewer", "stop before removal", |row| {
        row["lifecycle"]["state"] == "stopped"
    });
    let refused = world.demi(&["agent", "remove", "reviewer"]);
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(
        error.contains("still used by agent(s): joiner") && error.contains("--keep-workspace"),
        "{error}"
    );
    assert!(
        world
            .jj(&repo, &["workspace", "list"])
            .contains("demi-reviewer")
    );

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
    let refused = world.demi(&["agent", "remove", "reviewer"]);
    assert!(!refused.status.success());
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(
        error.contains("still used by agent(s): joiner") && error.contains("--keep-workspace"),
        "{error}"
    );
    let removed = world.ok(&["agent", "remove", "reviewer", "joiner"]);
    assert_eq!(
        removed.lines().collect::<Vec<_>>(),
        ["joiner: removed", "reviewer: removed"]
    );
    assert!(!workspace.exists());
    assert_eq!(
        world.jj(
            &repo,
            &[
                "--ignore-working-copy",
                "file",
                "show",
                "-r",
                "all() ~ ::@",
                "settled.txt"
            ],
        ),
        "settled edit\n",
        "default removal snapshots workspace edits before cleanup"
    );
    let relaunched = world.demi(&["message", "send", "reviewer", "after removal"]);
    assert!(!relaunched.status.success());
    assert!(
        String::from_utf8_lossy(&relaunched.stderr).contains("no agent named reviewer"),
        "removed agents cannot be resumed via send: {relaunched:?}"
    );
    let list = world.jj(&repo, &["workspace", "list"]);
    assert!(!list.contains("demi-reviewer"), "{list}");
}

#[test]
fn root_base_is_refused_before_dispatch_and_nested_children_pin_parent_without_a_new_commit() {
    let world = World::for_workspace_api();
    // An invalid base is rejected synchronously before the agent or workspace
    // is queued; it cannot fall back to trunk or start a harness.
    world.config("[limits]\nwriters_per_repo = 3\n");
    let repo = world.bookmarked_repo("nested");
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
        &[
            "agent",
            "dispatch",
            "--isolated",
            "--name",
            "nested",
            "nested task",
        ],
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
        &["agent", "dispatch", "--name", "deeper", "third-level task"],
    );
    let deeper_row = world.until("deeper", "start its turn", |row| {
        row["status"] == "thinking"
    });
    assert_eq!(deeper_row["parentId"], nested_id);
    assert_eq!(deeper_row["depth"], 3);
    assert!(nested_row["workspaceId"].is_string(), "{nested_row}");
    assert_eq!(deeper_row["workspaceId"], nested_row["workspaceId"]);
    assert_eq!(
        canonical_path(deeper_row["cwd"].as_str().unwrap()),
        canonical_path(nested_row["cwd"].as_str().unwrap())
    );
    // Parked, it no longer holds one of the three writer slots below.
    world.ok(&["agent", "stop", "--kill", "deeper"]);
    assert!(
        canonical_path(&child_path)
            .starts_with(canonical_path(world.path("home/data/demi/workspaces")))
    );
    assert_eq!(
        canonical_path(child_path.parent().unwrap()),
        canonical_path(parent_path.parent().unwrap())
    );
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
            "agent",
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
fn owner_can_resume_diff_and_remove_a_legacy_workspace_forked_from_a_linked_checkout() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("legacy-store");
    let linked = world.path("work/linked");
    world.jj(
        &repo,
        &[
            "workspace",
            "add",
            "--name",
            "linked",
            "-r",
            "main",
            linked.to_str().unwrap(),
        ],
    );
    let id = dispatch_isolated(&world, &linked, "legacy");
    let row = world.row("legacy");
    let ws = row["workspaceId"].as_str().unwrap();
    let path = PathBuf::from(row["cwd"].as_str().unwrap());
    world.ok(&["agent", "stop", "legacy"]);
    // Before dispatch-time placement was persisted, repo_root could be the
    // linked source checkout rather than the shared store owner.
    sql(
        &world,
        &format!(
            "UPDATE workspaces SET repo_root = '{}' WHERE id = '{ws}'",
            linked.display()
        ),
    );
    sql(
        &world,
        &format!("DELETE FROM workspace_placement WHERE workspace_id = '{ws}'"),
    );
    world.ok(&["agent", "resume", "legacy"]);
    world.idle("legacy");
    fs::write(path.join("legacy-edit"), "preserve me\n").unwrap();
    assert!(
        rpc(&world, "workspaces.diff", json!({"id":id}))
            .as_str()
            .unwrap()
            .contains("+preserve me")
    );
    world.ok(&["agent", "stop", "legacy"]);
    world.ok(&["agent", "remove", "legacy"]);
    assert!(!path.exists());
    assert!(world.jj(&repo, &["workspace", "list"]).contains("linked"));
    assert!(linked.join("seed.txt").exists());
}

#[test]
fn a_bookmark_named_after_the_pinned_hash_cannot_redirect_creation_or_diff() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("hash-bookmark");
    let pin = world.commit_id(&repo, "main");
    fs::write(repo.join("other.txt"), "not in main\n").unwrap();
    world.jj(&repo, &["commit", "-m", "other"]);
    world.jj(&repo, &["bookmark", "create", &pin, "-r", "@-"]);
    assert_ne!(world.commit_id(&repo, &pin), pin, "bare hash is shadowed");

    world.dispatch_isolated(&repo, "main", "pinned", "check exact base");
    let row = world.until("pinned", "finish dispatch", |row| {
        row["status"] == "idle" || row["lifecycle"]["state"] == "failed"
    });
    assert_eq!(row["lifecycle"]["state"], "running", "{row}");
    assert_eq!(world.commit_id(&repo, "demi-pinned@-"), pin);
    let path = PathBuf::from(world.row("pinned")["cwd"].as_str().unwrap());
    assert!(!path.join("other.txt").exists());
    let diff = rpc(&world, "workspaces.diff", json!({"id": row["id"]}));
    assert_eq!(diff, "", "diff must use the same exact pin");
}

#[test]
fn isolated_dispatch_uses_parent_snapshot_only_through_bound_same_repo_lineage() {
    let mut world = World::for_workspace_api();
    let data_root = world.path("home/data");
    fs::create_dir(&data_root).unwrap();
    let data_alias = world.path("home/data-alias");
    std::os::unix::fs::symlink(&data_root, &data_alias).unwrap();
    world.extra_env.push((
        "XDG_DATA_HOME".into(),
        data_alias.to_string_lossy().into_owned(),
    ));
    let repo = world.bookmarked_repo("nested-identity");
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
    let parent = world.row("parent");
    let parent_path = PathBuf::from(parent["cwd"].as_str().unwrap());
    let workspace_id = parent["workspaceId"].as_str().unwrap();
    let stored_path = PathBuf::from(
        sql(
            &world,
            &format!("SELECT path FROM workspaces WHERE id = '{workspace_id}'"),
        )[0][0]
            .as_str()
            .unwrap(),
    );
    let canonical_stored_path = canonical_path(&stored_path);
    assert!(stored_path.starts_with(data_alias.join("demi/workspaces")));
    assert_ne!(
        stored_path, canonical_stored_path,
        "symlink alias must differ"
    );
    assert!(canonical_stored_path.starts_with(canonical_path(data_root).join("demi/workspaces")));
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
            .args(["agent", "dispatch", "--isolated", "--name", name, &task]);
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

    // A canonical cwd that reaches a managed workspace through a replacement
    // symlink is not enough to authorize using the recorded workspace.
    let moved_path = stored_path.with_file_name("renamed-source-workspace");
    fs::rename(&stored_path, &moved_path).unwrap();
    std::os::unix::fs::symlink(&moved_path, &stored_path).unwrap();
    let before = world.rows().len();
    let output = world
        .cmd(BIN)
        .current_dir(canonical_path(&moved_path))
        .args([
            "agent",
            "dispatch",
            "--isolated",
            "--name",
            "symlinked-source",
            "must refuse",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success(), "source symlink was accepted");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("source workspace path") && stderr.contains("not a Demi-created workspace"),
        "wrong refusal for replaced source workspace: {stderr}"
    );
    assert_eq!(world.rows().len(), before, "refusal persisted a new agent");
}

#[test]
fn invalid_base_is_refused_before_agent_or_workspace_intent_is_persisted() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("failed-state");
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
fn workspace_free_project_reaps_nested_failed_dispatches_and_reuses_the_name() {
    use std::os::unix::fs::PermissionsExt;
    let mut world = World::for_workspace_api();
    let repo = world.bookmarked_repo("bound");
    // Fail only at add (after pinning) or at the subsequent admission
    // snapshot. All other JJ operations, including deletion, are native.
    let shim = world.path("jj");
    fs::write(&shim, r#"#!/bin/sh
PATH=${PATH#*:}
case "$*" in
  *"workspace add "*) if test -f "$HOME/bad-add"; then exec jj "$@" -r nonexistent_base; fi ;;
  *"snapshot.auto-update-stale=true util snapshot"*) if test -f "$HOME/bad-snapshot"; then echo "fixture snapshot failure" >&2; exit 1; fi ;;
esac
exec jj "$@"
"#).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).unwrap();
    world.extra_env.push((
        "PATH".into(),
        format!(
            "{}:{}",
            world.path("").display(),
            std::env::var("PATH").unwrap()
        ),
    ));
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = common::ensure_director(&mut owner);
    world.expect_prompt("Plan", "Ready");
    let project = owner.ok(
        "project.create",
        json!({
            "directorId":director, "operationId":"01M9TH7A28JVDZ30P89K9R0021",
            "text":"Plan", "repository":repo
        }),
    );
    let lead_id = project["leadId"].as_str().unwrap();
    owner.idle(lead_id);
    let mut lead = world.agent_client(lead_id);
    let middle = lead.id(
        "agents.spawn",
        json!({"role":"worker","cwd":repo,"workspace":{"kind":"shared"}}),
    );
    assert!(owner.idle(&middle)["workspaceId"].is_null());
    let mut parent = world.agent_client(&middle);
    let request = json!({"name":"nested","role":"worker","cwd":repo,"workspace":{"kind":"isolated","base":"main"}});
    for (flag, reason, created) in [
        ("bad-add", "nonexistent_base", false),
        ("bad-snapshot", "fixture snapshot failure", true),
    ] {
        let flag = world.path(&format!("home/{flag}"));
        fs::write(&flag, "").unwrap();
        let id = parent.id("agents.spawn", request.clone());
        let row = owner.until(&id, "fail during startup", |r| {
            r["lifecycle"]["state"] == "failed"
        });
        fs::remove_file(flag).unwrap();
        assert!(
            row["lifecycle"]["message"]
                .as_str()
                .unwrap()
                .contains(reason),
            "{row}"
        );
        assert_eq!(row["workspaceProjectLead"], lead_id);
        assert_eq!(row["workspaceCreator"], id);
        assert_eq!(row["jjWorkspace"].is_string(), created);
        let path = Path::new(row["cwd"].as_str().unwrap());
        assert_eq!(path.is_dir(), created);
        assert!(!world.agent_dir(&id).join("launch.1.json").exists());
        let remove = json!({"id":id, "workspace":"forget"});
        let denied = parent.request("agents.remove", remove.clone()).unwrap_err();
        assert!(
            denied["message"]
                .as_str()
                .unwrap()
                .contains("workspace's project lead")
        );
        let conflict = parent.request("agents.spawn", request.clone()).unwrap_err();
        assert!(
            conflict["message"]
                .as_str()
                .unwrap()
                .contains(&format!("{id} (failed)"))
        );
        lead.ok("agents.remove", remove);
        assert!(!path.exists());
        assert_eq!(
            sql(
                &world,
                &format!(
                    "SELECT state FROM workspaces WHERE id='{}'",
                    row["workspaceId"].as_str().unwrap()
                )
            ),
            json!([["forgotten"]])
        );
    }
    let retry = parent.id("agents.spawn", request);
    let active = owner.idle(&retry);
    assert_eq!(active["jjWorkspace"], "demi-nested");
    assert_eq!(parent.row(&retry)["workspaceProjectLead"], lead_id);

    // Explicit owner joins can cross trees. Joining does not grant the
    // worker visibility of a project lead outside its tree.
    let joined = owner.id(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":active["cwd"],
            "workspace":{"kind":"join", "workspace_id":active["workspaceId"]}
        }),
    );
    assert_eq!(owner.idle(&joined)["workspaceProjectLead"], lead_id);
    let mut outsider = world.agent_client(&joined);
    assert!(
        outsider
            .request("agents.get", json!({"id":lead_id}))
            .is_err()
    );
    assert!(outsider.row(&joined)["workspaceProjectLead"].is_null());
}

#[test]
fn restart_fails_unlaunched_creating_intents_and_preserves_unverified_leftovers() {
    let mut world = World::for_workspace_api();
    world.config("[limits]\nmax_running = 1\n");
    let repo = world.bookmarked_repo("creating-state");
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
    world.ok(&["agent", "remove", "blocker"]);
}

#[test]
fn default_removal_keeps_work_of_an_agent_killed_mid_turn() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("killed");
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
    assert!(
        world
            .ok(&["agent", "stop", "slow", "--kill"])
            .contains("stopped")
    );
    // The exit snapshot saves the mid-turn edit; later edits need removal's.
    world.until("slow", "stop and snapshot", |row| {
        row["lifecycle"]["state"] == "stopped" && row["diffstat"]["files"] == 1
    });
    fs::write(workspace.join("after-kill.txt"), "after kill\n").unwrap();

    world.ok(&["agent", "remove", "slow"]);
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
fn lifecycle_commands_take_several_agents_and_carry_on_past_a_failure() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("several");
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

    let x_id = world.row("x")["id"].as_str().unwrap().to_owned();
    assert_eq!(rpc(&world, "workspaces.diff", json!({"id":x_id})), "");
    assert_eq!(
        world.ok(&["message", "interrupt", "x", "y"]),
        "x: interrupt requested\ny: interrupt requested\n"
    );
    let out = world.demi(&["agent", "stop", "x", "nope", "y", "x"]);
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

    let resumed = world.ok(&["agent", "resume", "x", "y"]);
    assert!(resumed.contains("x: resumed") && resumed.contains("y: resumed"));
    let both = world.demi(&["agent", "resume", "x", "--all"]);
    assert!(!both.status.success(), "an agent list and --all conflict");

    // Exercise both live and parked workspace cleanup in the same batch.
    world.ok(&["agent", "stop", "y"]);
    world.until("y", "park", |row| row["lifecycle"]["state"] == "parked");
    let killed = world.ok(&["agent", "stop", "--kill", "x", "y"]);
    assert!(killed.contains("y: stopped"), "{killed}");
    for name in ["x", "y"] {
        world.until(name, "kill", |row| row["lifecycle"]["state"] == "stopped");
    }
    let dirs: Vec<PathBuf> = ["x", "y"]
        .map(|n| PathBuf::from(world.row(n)["cwd"].as_str().unwrap()))
        .into();
    // The same agent by name and by id runs once, and default removal cleans
    // each eligible creator workspace in the same batch.
    let y_id = world.row("y")["id"].as_str().unwrap().to_owned();
    let removed = world.ok(&["agent", "remove", "x", "y", &y_id]);
    assert!(dirs.iter().all(|d| !d.exists()));
    assert_eq!(removed.matches("y: removed").count(), 1, "{removed}");
    assert!(removed.contains("x: removed") && removed.contains("y: removed"));

    world.ok(&["daemon", "restart"]);
    assert!(
        !world
            .rows()
            .iter()
            .any(|row| row["name"] == "x" || row["name"] == "y")
    );

    // One agent keeps the old single-error output.
    let single = world.demi(&["agent", "remove", "x"]);
    assert_eq!(
        String::from_utf8_lossy(&single.stderr),
        "demi: no agent named x\n"
    );
}

fn dispatch_isolated(world: &World, repo: &Path, name: &str) -> String {
    // Workspace setup does not need an invented transcript turn; the CLI's
    // dispatch positional task is required, so use the RPC's task-optional API.
    world.ok(&["agent", "ls"]);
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
        show = world.ok(&["data", "transcript", name]);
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
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("named");
    dispatch_isolated(&world, &repo, "Scout");
    let names = world.jj(&repo, &["workspace", "list", "-T", "name ++ \"\\n\""]);
    assert!(names.lines().any(|n| n == "demi-scout"), "{names}");
    assert_eq!(world.row("Scout")["jjWorkspace"], "demi-scout");
    let ls = world.ok(&["agent", "ls"]);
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

fn rewrite_workspace_parent(world: &World, repo: &Path, workspace: &Path, seed: &str) {
    // Rewrite the parent in the default checkout, not the worker's `@`.
    // Verify the failure mode of the old admission snapshot without repair.
    let old = fs::read_to_string(workspace.join("seed.txt")).unwrap();
    world.jj(repo, &["new", "main"]);
    fs::write(repo.join("seed.txt"), seed).unwrap();
    world.jj(repo, &["squash"]);
    let probe = world
        .cmd("jj")
        .current_dir(workspace)
        .args([
            "--config=snapshot.auto-update-stale=false",
            "util",
            "snapshot",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&probe.stderr);
    assert!(
        !probe.status.success() && stderr.contains("working copy is stale"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(workspace.join("seed.txt")).unwrap(), old);
}

#[test]
fn stale_live_send_recovers_once_and_preserves_dirty_edits_in_jj() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("stale-live");
    // A repo setting must not enable recovery on passive diff.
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
    let id = dispatch_isolated(&world, &repo, "worker");
    let workspace = PathBuf::from(world.row("worker")["cwd"].as_str().unwrap());
    let old_change = world.change_id(&workspace, "@");
    rewrite_workspace_parent(&world, &repo, &workspace, "rewritten\n");
    fs::write(workspace.join("dirty.txt"), "unsnapshotted agent edit\n").unwrap();
    let default_commit = world.commit_id(&repo, "@");
    fs::write(repo.join("owner.txt"), "unrelated unsnapshotted edit\n").unwrap();

    let diff = world
        .client()
        .request("workspaces.diff", json!({"id":id.as_str()}))
        .unwrap_err();
    let error = diff["message"].as_str().unwrap();
    assert!(error.contains("update-stale"), "{error}");
    assert_eq!(
        fs::read_to_string(workspace.join("seed.txt")).unwrap(),
        "base\n"
    );
    world.until("worker", "show stale", |row| row["workspaceStale"] == true);

    let prompt = "live delivery after parent rewrite";
    expect_task(&world, prompt, "live prompt handled");
    world.ok(&["message", "send", "worker", prompt]);
    let show = show_until(&world, "worker", "live prompt handled");
    assert_eq!(show.matches(prompt).count(), 1, "{show}");
    world.until("worker", "clear the stale flag", |row| {
        row["status"] == "idle" && row.get("workspaceStale").is_none()
    });
    assert_eq!(
        fs::read_to_string(workspace.join("seed.txt")).unwrap(),
        "rewritten\n"
    );
    assert_eq!(
        world.commit_id(&repo, "@"),
        default_commit,
        "do not snapshot the default checkout"
    );
    assert_eq!(
        fs::read_to_string(repo.join("owner.txt")).unwrap(),
        "unrelated unsnapshotted edit\n"
    );

    // Native JJ recovery preserves this edit in a divergent commit, not @.
    let preserved = world.commit_id(
        &repo,
        &format!("divergent() & change_id({old_change}) & files(dirty.txt)"),
    );
    assert_eq!(preserved.len(), 40, "{preserved}");
    assert_eq!(
        world.jj(
            &repo,
            &[
                "--ignore-working-copy",
                "file",
                "show",
                "-r",
                &preserved,
                "dirty.txt"
            ]
        ),
        "unsnapshotted agent edit\n"
    );
    assert!(!workspace.join("dirty.txt").exists());
    world.check_script_exit("worker");
    assert!(!world.agent_dir(&id).join("events.2.log").exists());
}

#[test]
fn stale_parked_send_resume_and_deferred_send_refresh_at_admission() {
    let world = World::for_workspace_api();
    world.config("[limits]\nmax_running = 1\n");
    let repo = world.bookmarked_repo("stale-parked");
    let id = dispatch_isolated(&world, &repo, "worker");
    let workspace = PathBuf::from(world.row("worker")["cwd"].as_str().unwrap());
    let park = |launch| {
        world.ok(&["agent", "stop", "worker"]);
        world.until("worker", "park", |r| r["lifecycle"]["state"] == "parked");
        world.assert_script_exit(&id, launch);
    };

    park(1);
    rewrite_workspace_parent(&world, &repo, &workspace, "before parked send\n");
    let parked = "parked delivery";
    expect_task(&world, parked, "parked prompt handled");
    world.ok(&["message", "send", "worker", parked]);
    let show = show_until(&world, "worker", "parked prompt handled");
    assert_eq!(show.matches(parked).count(), 1, "{show}");
    assert_eq!(
        fs::read_to_string(workspace.join("seed.txt")).unwrap(),
        "before parked send\n"
    );
    park(2);

    let hold = "hold capacity for deferred launch";
    world.expect_case("worker", vec![held_task(hold)]);
    world.ok(&World::dispatch_args(&repo, "main", "blocker", hold));
    world.until("blocker", "hold the only slot", |r| {
        r["status"] == "thinking"
    });
    let first = "first deferred message";
    let second = "second deferred message";
    for (prompt, response) in [(first, "first handled"), (second, "second handled")] {
        expect_task(&world, prompt, response);
        assert!(
            world
                .ok(&["message", "send", "worker", prompt])
                .contains("queued")
        );
    }
    // The checkout can become stale after the sends are already accepted.
    rewrite_workspace_parent(&world, &repo, &workspace, "after enqueue\n");
    assert!(!world.agent_dir(&id).join("events.3.log").exists());
    world.ok(&["agent", "stop", "blocker", "--kill"]);
    let show = show_until(&world, "worker", "second handled");
    assert_eq!(show.matches(first).count(), 1, "{show}");
    assert_eq!(show.matches(second).count(), 1, "{show}");
    assert!(
        show.find(first).unwrap() < show.find(second).unwrap(),
        "{show}"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("seed.txt")).unwrap(),
        "after enqueue\n"
    );
    assert!(world.idle("worker").get("held").is_none());
    park(3);

    // A normal JJ conflict in the recovered target is not an admission error.
    fs::write(workspace.join("seed.txt"), "agent side\n").unwrap();
    let worker_id = world.row("worker")["id"].as_str().unwrap().to_owned();
    let diff = rpc(&world, "workspaces.diff", json!({"id":worker_id}));
    assert!(diff.as_str().unwrap().contains("agent side"), "{diff}");
    rewrite_workspace_parent(&world, &repo, &workspace, "default side\n");
    assert_eq!(world.log_template(&workspace, "@", "conflict"), "true");
    world.ok(&["agent", "resume", "worker"]);
    world.idle("worker");
    let seed = fs::read_to_string(workspace.join("seed.txt")).unwrap();
    assert!(
        seed.contains("agent side") && seed.contains("default side"),
        "{seed}"
    );
    assert_eq!(world.log_template(&workspace, "@", "conflict"), "true");
    park(4);
    assert!(!world.agent_dir(&id).join("events.5.log").exists());
}

#[test]
fn stale_unmanaged_shared_checkout_is_left_alone_on_send() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("stale-default");
    world.ok(&["agent", "ls"]);
    rpc(
        &world,
        "agents.spawn",
        json!({
            "name": "shared", "role": "worker", "cwd": repo, "workspace": {"kind": "shared"}
        }),
    );
    world.idle("shared");
    let other = world.path("other-checkout");
    world.jj(
        &repo,
        &["workspace", "add", "-r", "main", other.to_str().unwrap()],
    );
    rewrite_workspace_parent(&world, &other, &repo, "logical default parent\n");
    let prompt = "shared send without repairing its checkout";
    expect_task(&world, prompt, "shared prompt handled");
    world.ok(&["message", "send", "shared", prompt]);
    let show = show_until(&world, "shared", "shared prompt handled");
    assert_eq!(show.matches(prompt).count(), 1, "{show}");
    assert_eq!(fs::read_to_string(repo.join("seed.txt")).unwrap(), "base\n");
    world.check_script_exit("shared");
}

#[test]
fn non_stale_jj_error_refuses_turn_and_relaunch_without_delivery() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("snapshot-error");
    let id = dispatch_isolated(&world, &repo, "worker");
    let workspace = PathBuf::from(world.row("worker")["cwd"].as_str().unwrap());
    let config = |value| {
        world.jj(
            &repo,
            &[
                "config",
                "set",
                "--repo",
                "snapshot.max-new-file-size",
                value,
            ],
        )
    };
    let assert_refused = |prompt| {
        let send = world.demi(&["message", "send", "worker", prompt]);
        let stderr = String::from_utf8_lossy(&send.stderr);
        assert!(!send.status.success(), "{send:?}");
        assert!(
            stderr.contains(workspace.to_str().unwrap())
                && stderr.contains("snapshot.max-new-file-size"),
            "{stderr}"
        );
        assert!(!world.ok(&["data", "transcript", "worker"]).contains(prompt));
        assert!(!world.agent_dir(&id).join("events.2.log").exists());
    };
    config("invalid-size");
    assert_refused("refused live text");
    assert!(world.row("worker").get("workspaceStale").is_none());
    // Keep the stop path independent from the snapshot failure under test.
    config("0");
    world.check_script_exit("worker");
    config("invalid-size");
    assert_refused("refused parked text");
    assert!(world.row("worker").get("held").is_none());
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
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("race");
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
        assert_eq!(
            canonical_path(root.trim()),
            canonical_path(Path::new(dir)),
            "{n}"
        );
        let at = world.commit_id(Path::new(dir), "@");
        assert_eq!(at, world.commit_id(&repo, &format!("{n}@")), "{n}");
    }
}

/// Re-review P2: dispatches from two workspaces of one repository share
/// one lock and one namespace, so same-slug names stay distinct.
#[test]
fn concurrent_same_slug_dispatches_from_two_workspaces_of_one_repo_get_distinct_names() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("p2");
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

#[test]
fn parked_stale_delete_preserves_tracked_and_new_edits_in_jj() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("stale-delete");
    fs::write(repo.join("tracked.txt"), "original tracked contents\n").unwrap();
    world.jj(&repo, &["squash"]);
    let id = dispatch_isolated(&world, &repo, "worker");
    let workspace = PathBuf::from(world.row("worker")["cwd"].as_str().unwrap());
    let change = world.change_id(&workspace, "@");
    world.ok(&["agent", "stop", "worker"]);
    world.until("worker", "park", |row| {
        row["lifecycle"]["state"] == "parked"
    });
    rewrite_workspace_parent(&world, &repo, &workspace, "new parent\n");
    fs::write(workspace.join("tracked.txt"), "late tracked edit\n").unwrap();
    fs::write(workspace.join("late.txt"), "late new file\n").unwrap();
    let owner_at = world.commit_id(&repo, "@");
    fs::write(repo.join("owner.txt"), "unsnapshotted owner edit\n").unwrap();

    let refusal = world
        .client()
        .request(
            "agents.remove",
            json!({"id":id, "workspace":"forget_keep_dir"}),
        )
        .unwrap_err();
    assert!(
        refusal["message"]
            .as_str()
            .unwrap()
            .contains("update-stale"),
        "{refusal}"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("tracked.txt")).unwrap(),
        "late tracked edit\n"
    );
    assert!(
        world
            .ok(&["agent", "remove", "worker"])
            .contains("worker: removed")
    );

    assert!(!workspace.exists());
    assert!(!world.ok(&["agent", "ls"]).contains("worker"));
    assert!(
        !world
            .jj(&repo, &["--ignore-working-copy", "workspace", "list"])
            .contains("demi-worker")
    );
    assert_eq!(world.commit_id(&repo, "@"), owner_at);
    assert_eq!(
        fs::read_to_string(repo.join("owner.txt")).unwrap(),
        "unsnapshotted owner edit\n"
    );

    // Both edits are visible in the separate commit created by native
    // recovery. Forget can abandon the empty other side, so the surviving
    // commit need not still be divergent.
    let saved = world.commit_id(&repo, &format!("change_id({change}) & files(late.txt)"));
    assert_eq!(saved.len(), 40, "{saved}");
    for (path, bytes) in [
        ("tracked.txt", "late tracked edit\n"),
        ("late.txt", "late new file\n"),
    ] {
        assert_eq!(
            world.jj(
                &repo,
                &["--ignore-working-copy", "file", "show", "-r", &saved, path]
            ),
            bytes
        );
    }
}

#[test]
fn native_stale_delete_failure_leaves_the_parked_agent_and_workspace_registered() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("stale-delete-failure");
    let id = dispatch_isolated(&world, &repo, "worker");
    let workspace = PathBuf::from(world.row("worker")["cwd"].as_str().unwrap());
    world.ok(&["agent", "stop", "worker"]);
    world.until("worker", "park", |row| {
        row["lifecycle"]["state"] == "parked"
    });
    rewrite_workspace_parent(&world, &repo, &workspace, "new parent\n");
    fs::write(workspace.join("late.txt"), "unsaved edit\n").unwrap();
    // The first snapshot detects staleness before rewriting anything. Native
    // recovery reaches this invalid revset when snapshotting late edits at
    // the old operation.
    world.jj(
        &repo,
        &[
            "config",
            "set",
            "--repo",
            "revset-aliases.'immutable_heads()'",
            "missing-immutable-head",
        ],
    );

    let refused = world.demi(&["agent", "remove", "worker"]);
    let error = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        error.contains("workspace update-stale failed") && error.contains("missing-immutable-head"),
        "{error}"
    );
    assert_eq!(world.row("worker")["id"], id);
    assert_eq!(world.row("worker")["lifecycle"]["state"], "parked");
    world.jj(
        &repo,
        &[
            "config",
            "unset",
            "--repo",
            "revset-aliases.'immutable_heads()'",
        ],
    );
    assert_eq!(world.commit_id(&repo, "demi-worker@").len(), 40);
    assert_eq!(
        fs::read_to_string(workspace.join("late.txt")).unwrap(),
        "unsaved edit\n"
    );
    assert!(!world.agent_dir(&id).join("events.2.log").exists());
}

#[test]
fn stale_remove_preserves_the_workspace_until_the_owner_reconciles_it() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("gone");
    dispatch_isolated(&world, &repo, "old");
    let workspace = PathBuf::from(world.row("old")["cwd"].as_str().unwrap());
    fs::write(workspace.join("done.txt"), "work\n").unwrap();
    expect_task(&world, "record it", "late edit recorded");
    world.ok(&["message", "send", "old", "record it"]);
    world.until("old", "settle with the edit", |row| {
        row["status"] == "idle" && row["diffstat"]["files"] == 1
    });
    world.ok(&["agent", "stop", "old", "--kill"]);
    world.until("old", "stop", |row| row["lifecycle"]["state"] == "stopped");
    world.jj(&repo, &["squash", "--from", "demi-old@", "--into", "@"]);
    fs::write(workspace.join("late.txt"), "unsaved\n").unwrap();
    assert!(world.ok(&["agent", "ls"]).contains("(demi-old@)"));

    let refused = world.demi(&["agent", "remove", "old"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("workspace update-stale"));
    assert_eq!(
        fs::read_to_string(workspace.join("late.txt")).unwrap(),
        "unsaved\n"
    );
    assert!(world.ok(&["agent", "ls"]).contains("(demi-old@)"));
    world.jj(&workspace, &["workspace", "update-stale"]);
    let out = world.ok(&["agent", "remove", "old"]);
    assert!(out.contains("old: removed"), "{out}");
    assert!(!workspace.exists());
    let ls = world.ok(&["agent", "ls"]);
    assert!(!ls.contains("old"), "{ls}");
    assert!(!world.jj(&repo, &["workspace", "list"]).contains("demi-old"));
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
/// `[launch.env]` templates expand against them; `--keep-workspace` retains the cache,
/// and default creator removal deletes it, never another directory.
#[test]
fn workspace_cache_dir_and_launch_env_follow_the_workspace() {
    let mut world = World::for_workspace_api();
    record_launch_env(&mut world);
    let repo = world.bookmarked_repo("cachey");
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
    assert!(cache.is_dir() && !cache.starts_with(canonical_path(&workspace)));
    assert_eq!(
        cache,
        canonical_path(caches.join("scopes/v1/workspace").join(&ws_id))
    );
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
        "agent",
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
        &["agent", "dispatch", "--name", "joined", "joined task"],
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
        "agent",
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
        canonical_path(&shared).starts_with(canonical_path(caches.join("scopes/v1/checkout"))),
        "{shared}"
    );
    assert_ne!(canonical_path(&shared), cache);
    assert_eq!(agent_env(&world, "shared", "WS_DIR"), "<unset>");
    assert_eq!(
        agent_env(&world, "shared", "CARGO_TARGET_DIR"),
        format!("{shared}/target")
    );

    // Explicit keep retains the managed source. It is not later eligible for
    // recursive deletion because its identity can change.
    let unrelated = caches.join("owner-files");
    fs::create_dir_all(&unrelated).unwrap();
    // A matching workspace ID in an unmanaged path grants no deletion rights.
    let matching_id = caches.join("ws").join(&ws_id);
    fs::create_dir_all(&matching_id).unwrap();
    fs::write(matching_id.join("keep"), "owner data").unwrap();
    fs::write(cache.join("artifact"), "built").unwrap();
    dispatch_isolated(&world, &repo, "kept");
    let kept_row = world.row("kept");
    let kept_workspace = PathBuf::from(kept_row["cwd"].as_str().unwrap());
    let kept_jj_workspace = kept_row["jjWorkspace"].as_str().unwrap().to_owned();
    let kept_cache = PathBuf::from(agent_env(&world, "kept", "DEMI_CACHE_DIR"));
    assert_ne!(kept_cache, cache);
    fs::write(kept_cache.join("artifact"), "retain").unwrap();
    world.ok(&[
        "agent", "stop", "w", "inside", "joined", "kept", "shared", "--kill",
    ]);
    let kept = world.ok(&["agent", "remove", "kept", "--keep-workspace"]);
    assert!(
        kept.contains("kept: removed") && kept.contains("Workspace kept at"),
        "{kept}"
    );
    assert!(kept_cache.join("artifact").exists() && kept_workspace.exists());
    assert!(
        world
            .jj(&repo, &["workspace", "list"])
            .contains(&kept_jj_workspace),
        "--keep-workspace must preserve its JJ workspace"
    );
    world.ok(&["agent", "remove", "inside", "joined"]);
    assert!(
        world.jj(&repo, &["workspace", "list"]).contains("demi-w"),
        "removing joiners alone must not forget their creator workspace"
    );
    let removed = world.ok(&["agent", "remove", "w"]);
    assert!(removed.contains("w: removed"), "{removed}");
    assert!(!cache.exists() && !workspace.exists());
    assert!(!world.jj(&repo, &["workspace", "list"]).contains("demi-w"));
    assert!(unrelated.exists());
    assert_eq!(
        fs::read_to_string(matching_id.join("keep")).unwrap(),
        "owner data"
    );
    assert!(PathBuf::from(&shared).exists());
    let shared_workspace = PathBuf::from(world.row("shared")["cwd"].as_str().unwrap());
    world.ok(&["agent", "remove", "shared"]);
    assert!(repo.is_dir() && repo.join("seed.txt").is_file());
    assert!(shared_workspace.is_dir() && PathBuf::from(&shared).exists());
}

/// Cache cleanup is best effort after workspace forgetting: the failure is
/// returned as an RPC warning, not an error. Read-only directories inside the
/// cache (Go's module cache) are made writable and deleted.
#[test]
fn workspace_forget_reports_cache_delete_failure_without_failing() {
    use std::os::unix::fs::PermissionsExt;
    let mut world = World::for_workspace_api();
    record_launch_env(&mut world);
    let repo = world.bookmarked_repo("cachefail");
    dispatch_isolated(&world, &repo, "ro");
    dispatch_isolated(&world, &repo, "stuck");
    let cache_of = |name: &str| PathBuf::from(agent_env(&world, name, "DEMI_CACHE_DIR"));
    let (ro_cache, stuck_cache) = (cache_of("ro"), cache_of("stuck"));
    let list = rpc(&world, "cache.list", json!({}));
    let cache_scope_id = list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == stuck_cache.to_str().unwrap())
        .unwrap()["scopeId"]
        .as_str()
        .unwrap();
    world.ok(&["agent", "stop", "ro", "stuck", "--kill"]);

    // `chmod 555` directories inside the cache are deleted with it.
    let module = ro_cache.join("go/pkg/mod/x@v1");
    fs::create_dir_all(&module).unwrap();
    fs::write(module.join("x.go"), "package x\n").unwrap();
    for dir in [module.as_path(), module.parent().unwrap()] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).unwrap();
    }
    let ro_id = world.row("ro")["id"].as_str().unwrap().to_owned();
    let result = world
        .client()
        .ok("workspaces.forget", json!({"id":ro_id, "deleteDir":true}));
    assert_eq!(result["cacheWarning"], Value::Null);
    assert!(!ro_cache.exists());

    // Substituting the cache leaf with a link cannot delete the target and
    // does not undo the already completed source removal.
    let original = stuck_cache.with_extension("original");
    fs::rename(&stuck_cache, &original).unwrap();
    std::os::unix::fs::symlink(&original, &stuck_cache).unwrap();
    let stuck_agent_id = world.row("stuck")["id"].as_str().unwrap().to_owned();
    let result = world.client().ok(
        "workspaces.forget",
        json!({"id":stuck_agent_id, "deleteDir":true}),
    );
    let warning = result["cacheWarning"].as_str().unwrap();
    assert!(
        warning.contains("cache cleanup incomplete")
            && warning.contains(&stuck_cache.display().to_string()),
        "{warning}"
    );
    assert!(stuck_cache.is_symlink() && original.is_dir());
    fs::remove_file(&stuck_cache).unwrap();
    fs::rename(&original, &stuck_cache).unwrap();
    assert!(world.row("stuck")["jjWorkspace"].is_null());
    let list = world.jj(&repo, &["workspace", "list"]);
    assert!(!list.contains("demi-stuck"), "{list}");
    world.restart();
    world.ok(&["repair", "cache", "prune", cache_scope_id, "--apply"]);
    assert!(!stuck_cache.exists());
}

#[test]
fn copied_cache_parents_block_new_forget_intent_even_with_the_same_marker() {
    use std::os::unix::fs::DirBuilderExt;

    for (replace_base, reason) in [
        (true, "cache root identity changed"),
        (false, "cache namespace workspace identity changed"),
    ] {
        let mut world = World::for_workspace_api();
        record_launch_env(&mut world);
        let repo = world.bookmarked_repo("cache-copy");
        dispatch_isolated(&world, &repo, "lead");
        let lead = world.row("lead");
        let source = PathBuf::from(lead["cwd"].as_str().unwrap());
        let scope = format!("workspace:{}", lead["workspaceId"].as_str().unwrap());
        let cache = PathBuf::from(agent_env(&world, "lead", "DEMI_CACHE_DIR"));
        fs::write(cache.join("output"), "keep").unwrap();
        world.ok(&["agent", "stop", "lead"]);
        world.until("lead", "park", |row| row["lifecycle"]["state"] == "parked");
        world.restart();
        assert!(source.is_dir() && cache.join("output").exists());

        // Replace either the entire base or just the workspace namespace
        // with private directories at the same path, copying even the proof.
        let base = canonical_path(world.path("home/.cache/demi"));
        let parent = if replace_base {
            &base
        } else {
            cache.parent().unwrap()
        };
        let saved = world.path("saved");
        let original = saved.join(cache.strip_prefix(parent).unwrap());
        fs::rename(parent, &saved).unwrap();
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&cache)
            .unwrap();
        for file in [".demi-cache-generation", "output"] {
            fs::copy(original.join(file), cache.join(file)).unwrap();
        }
        let remove = ["agent", "remove", "lead"];
        let failed = world.demi(&remove);
        let error = String::from_utf8_lossy(&failed.stderr);
        assert!(!failed.status.success() && !source.exists(), "{failed:?}");
        assert!(world.row("lead")["jjWorkspace"].is_null());
        assert_eq!(
            sql(&world, "SELECT state, pending_intent FROM cache_scopes"),
            json!([["ready", null]]),
            "{error}"
        );
        for text in [
            reason,
            "agent kept",
            "no pending forget",
            "--keep-workspace",
            &format!("demi repair cache prune {scope}"),
        ] {
            assert!(error.contains(text), "{error}");
        }
        assert!(!error.contains("retry removal"), "{error}");
        let preview = world.ok(&["repair", "cache", "prune", &scope]);
        assert!(
            preview.contains(reason) && preview.contains("copied"),
            "{preview}"
        );
        assert!(
            !preview.contains("--apply") && !preview.contains("checkout (kept)"),
            "{preview}"
        );
        assert!(
            !world
                .demi(&["repair", "cache", "prune", &scope, "--apply"])
                .status
                .success()
        );
        assert!(cache.join("output").exists() && original.join("output").exists());

        if replace_base {
            // The original may never return. The owner can still remove the
            // agent without dropping the cache record or deleting the copy.
            world.ok(&["agent", "remove", "lead", "--keep-workspace"]);
            assert!(cache.join("output").exists() && original.join("output").exists());
            assert_eq!(
                sql(&world, "SELECT state, pending_intent FROM cache_scopes"),
                json!([["ready", null]])
            );
            continue;
        }

        // Restoration alone cannot turn Ready into authority for combined
        // retry. Only explicit owner prune can now delete the original.
        fs::rename(parent, world.path("copy")).unwrap();
        fs::rename(saved, parent).unwrap();
        world.restart();
        let retry = world.demi(&remove);
        assert!(!retry.status.success() && cache.join("output").exists());
        assert!(String::from_utf8_lossy(&retry.stderr).contains("no pending forget"));
        world.ok(&["repair", "cache", "prune", &scope, "--apply"]);
        assert!(!cache.exists());
        world.ok(&remove);
    }
}

#[test]
fn combined_remove_retries_only_its_own_pending_cache_after_source_is_gone() {
    let mut world = World::for_workspace_api();
    record_launch_env(&mut world);
    let repo = world.bookmarked_repo("combined-cache-retry");
    dispatch_isolated(&world, &repo, "lead");
    let source = PathBuf::from(world.row("lead")["cwd"].as_str().unwrap());
    let cache = PathBuf::from(agent_env(&world, "lead", "DEMI_CACHE_DIR"));
    world.ok(&["agent", "stop", "lead", "--kill"]);
    let original = cache.with_extension("original");
    fs::rename(&cache, &original).unwrap();
    std::os::unix::fs::symlink(&original, &cache).unwrap();
    let remove = ["agent", "remove", "lead"];
    let first = world.demi(&remove);
    assert!(!first.status.success());
    let warning = String::from_utf8_lossy(&first.stderr);
    assert!(
        warning.contains("agent kept") && warning.contains("retry removal"),
        "{warning}"
    );
    assert!(!source.exists());
    fs::remove_file(&cache).unwrap();
    fs::rename(original, &cache).unwrap();
    // A later namespace replacement cannot retire the existing intent,
    // even if the leaf appears absent. Restore it to finish the same retry.
    let scope = format!("workspace:{}", cache.file_name().unwrap().to_str().unwrap());
    let namespace = cache.parent().unwrap();
    let saved = world.path("original-namespace");
    fs::rename(namespace, &saved).unwrap();
    fs::create_dir(namespace).unwrap();
    fs::set_permissions(namespace, fs::metadata(&saved).unwrap().permissions()).unwrap();
    world.restart();
    let blocked = world.demi(&remove);
    assert!(!blocked.status.success());
    let list = world.ok(&["repair", "cache", "ls"]);
    assert!(
        list.contains("pending") && list.contains("identity changed"),
        "{list}"
    );
    assert!(!list.contains("--apply"), "{list}");
    let preview = world.ok(&["repair", "cache", "prune", &scope]);
    assert!(
        preview.contains("pending") && !preview.contains("--apply"),
        "{preview}"
    );
    assert_eq!(
        sql(&world, "SELECT state, pending_intent FROM cache_scopes"),
        json!([["pending-delete", "workspace-forget"]])
    );
    fs::remove_dir(namespace).unwrap();
    fs::rename(saved, namespace).unwrap();
    world.ok(&remove);
    assert!(!cache.exists() && !source.exists());
    assert!(!world.rows().iter().any(|row| row["name"] == "lead"));
}

#[test]
fn interrupted_cache_retirement_retries_after_leaf_removal() {
    let mut world = World::for_workspace_api();
    record_launch_env(&mut world);
    let repo = world.bookmarked_repo("cache-retire");
    dispatch_isolated(&world, &repo, "lead");
    let cache = PathBuf::from(agent_env(&world, "lead", "DEMI_CACHE_DIR"));
    let source = PathBuf::from(world.row("lead")["cwd"].as_str().unwrap());
    world.ok(&["agent", "stop", "lead", "--kill"]);
    // Fail the final registry write, not the filesystem delete.
    sql(
        &world,
        "CREATE TRIGGER interrupt_retirement BEFORE DELETE ON cache_scopes
        BEGIN SELECT RAISE(ABORT, 'retirement interrupted'); END",
    );
    let remove = ["agent", "remove", "lead"];
    let failed = world.demi(&remove);
    let error = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success() && !cache.exists() && !source.exists());
    assert!(
        error.contains("retirement interrupted") && error.contains("agent kept"),
        "{error}"
    );
    assert!(
        error.contains("retry removal") && !error.contains("cache directory not deleted"),
        "{error}"
    );
    sql(&world, "DROP TRIGGER interrupt_retirement");
    world.restart();
    assert_eq!(
        sql(&world, "SELECT state, pending_intent FROM cache_scopes"),
        json!([["pending-delete", "workspace-forget"]])
    );
    world.ok(&remove);
    assert_eq!(sql(&world, "SELECT state FROM cache_scopes"), json!([]));
}

#[test]
fn default_removal_cannot_delete_replacement_source_or_touch_its_working_copy() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("cache-replacement");
    dispatch_isolated(&world, &repo, "test-kept");
    let old = world.row("test-kept");
    let source = PathBuf::from(old["cwd"].as_str().unwrap());
    let name = old["jjWorkspace"].as_str().unwrap();
    world.ok(&["agent", "stop", "test-kept", "--kill"]);
    world.client().ok(
        "workspaces.forget",
        json!({"id":old["id"], "deleteDir":false}),
    );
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
    let remove = world.demi(&["agent", "remove", "test-kept"]);
    assert!(!remove.status.success());
    assert!(
        String::from_utf8_lossy(&remove.stderr)
            .contains("workspace already forgotten; Demi will not delete source"),
        "{remove:?}"
    );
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
    let mut world = World::for_workspace_api();
    record_launch_env(&mut world);
    let repo = world.bookmarked_repo("cache-mkdir-failed");
    dispatch_isolated(&world, &repo, "stuck");
    let source = PathBuf::from(world.row("stuck")["cwd"].as_str().unwrap());
    let cache = PathBuf::from(agent_env(&world, "stuck", "DEMI_CACHE_DIR"));
    world.ok(&["agent", "stop", "stuck", "--kill"]);
    // Reproduce the durable state after creation intent but before mkdir
    // could make a leaf, e.g. due to ENOSPC. Only this test DB is modified.
    fs::remove_dir_all(&cache).unwrap();
    sql(
        &world,
        "UPDATE cache_scopes SET state='creating', leaf_dev=NULL, leaf_ino=NULL, generation=NULL",
    );
    world.ok(&["agent", "remove", "stuck"]);
    assert!(!source.exists());
    assert!(!cache.exists());
    assert!(!world.rows().iter().any(|row| row["name"] == "stuck"));
}

#[test]
fn recycled_cache_inode_cannot_supply_a_missing_generation_witness() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut world = World::for_workspace_api();
    record_launch_env(&mut world);
    let repo = world.bookmarked_repo("cache-witness");
    dispatch_isolated(&world, &repo, "lead");
    let cache = PathBuf::from(agent_env(&world, "lead", "DEMI_CACHE_DIR"));
    let scope = format!(
        "workspace:{}",
        world.row("lead")["workspaceId"].as_str().unwrap()
    );
    world.ok(&["agent", "stop", "lead", "--kill"]);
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
    let blocked = world.demi(&["repair", "cache", "prune", &scope, "--apply"]);
    assert!(!blocked.status.success());
    assert!(
        String::from_utf8_lossy(&blocked.stderr).contains("witness"),
        "{blocked:?}"
    );
    assert_eq!(fs::read_to_string(sentinel).unwrap(), "replacement");
}

#[test]
fn xdg_cache_inside_checkout_is_refused_without_creating_outputs() {
    let mut world = World::for_workspace_api();
    let repo = world.bookmarked_repo("bad-cache-root");
    let bad = repo.join("cache-home");
    world
        .extra_env
        .push(("XDG_CACHE_HOME".into(), bad.display().to_string()));
    world.ok(&["agent", "ls"]);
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
    let mut world = World::for_workspace_api();
    record_launch_env(&mut world);
    let repo = world.bookmarked_repo("retained-cache");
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
        serde_json::from_str(&world.ok(&["repair", "cache", "ls", "--json"])).unwrap();
    assert_eq!(list_json, list);
    let display = world.ok(&["repair", "cache", "ls"]);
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
        .args(["repair", "cache", "prune", id, "--apply"])
        .output()
        .unwrap();
    assert!(!worker_denied.status.success());
    expect_task(&world, "join task", "joined correctly");
    world.ok(&[
        "agent",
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
    world.ok(&["agent", "stop", "lead", "--kill"]);
    let blocked = rpc(&world, "cache.prune", json!({"scopeId":id}));
    assert!(!blocked["entry"]["blockers"].as_array().unwrap().is_empty());
    assert!(
        !world
            .demi(&["repair", "cache", "prune", id, "--apply"])
            .status
            .success()
    );
    assert!(cache.join("scratch/output").is_file());
    world.ok(&["agent", "stop", "joined", "--kill"]);
    world.ok(&["repair", "cache", "prune", id]);
    assert!(
        cache.join("scratch/output").is_file(),
        "preview is read-only"
    );
    world.ok(&["repair", "cache", "prune", id, "--apply"]);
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
    world.ok(&["agent", "resume", "lead"]);
    world.idle("lead");
    assert!(cache.join("scratch").is_dir());
    assert!(!cache.join("scratch/output").exists());
}

#[test]
fn queued_join_blocks_cache_prune_even_if_the_creator_is_dormant() {
    let mut world = World::for_workspace_api();
    record_launch_env(&mut world);
    world.config("[limits]\nmax_running = 1\n");
    let repo = world.bookmarked_repo("queue-cache");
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
    world.ok(&["agent", "stop", "lead", "--kill"]);
    let hold = "hold queue capacity";
    world.expect_case("worker", vec![held_task(hold)]);
    world.ok(&World::dispatch_args(&repo, "main", "blocker", hold));
    world.until("blocker", "hold the only launch slot", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] != "idle"
    });
    world.ok(&[
        "agent",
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
            .demi(&["repair", "cache", "prune", id, "--apply"])
            .status
            .success()
    );
    assert!(Path::new(&cache).is_dir());
    world.ok(&["agent", "stop", "queued", "--kill"]);
    world.ok(&["repair", "cache", "prune", id, "--apply"]);
    assert!(!Path::new(&cache).exists());
}

#[test]
fn shared_checkout_cache_survives_a_dormant_claim_but_not_owner_prune() {
    let mut world = World::for_workspace_api();
    record_launch_env(&mut world);
    let repo = world.bookmarked_repo("external-cache");
    expect_task(&world, "external build", "external checkout ready");
    world.ok(&[
        "agent",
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
    world.ok(&["agent", "stop", "external", "--kill"]);
    assert!(
        !world
            .demi(&["repair", "cache", "prune", id, "--apply"])
            .status
            .success()
    );
    world.ok(&["agent", "remove", "external"]);
    assert!(Path::new(&cache).exists());
    world.ok(&["repair", "cache", "prune", id, "--apply"]);
    assert!(!Path::new(&cache).exists() && repo.join("seed.txt").is_file());
}

/// A worker's child shares its caller's registered workspace for the same
/// repository and an existing mapped subdirectory. A cross-repo cwd must be
/// explicitly isolated, and a missing mapped subdirectory is refused.
#[test]
fn a_worker_child_shares_parent_workspace_only_for_valid_mapped_paths() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("parentrepo");
    let other = world.bookmarked_repo("otherrepo");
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
                "agent",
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
    assert_eq!(
        canonical_path(sub["cwd"].as_str().unwrap()),
        canonical_path(workspace.join("sub/dir"))
    );

    // A worker cannot fall back to a different repository's ordinary
    // checkout. Its cross-repo dispatch must explicitly request isolation.
    let implicit_external = world
        .cmd(BIN)
        .current_dir(&workspace)
        .env("DEMI_AGENT_ID", &lead_id)
        .env("DEMI_SOCKET", world.path("rt/demid.sock"))
        .args([
            "agent",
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
            "agent",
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
    assert_ne!(
        canonical_path(elsewhere["cwd"].as_str().unwrap()),
        canonical_path(&other)
    );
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
    assert_eq!(
        canonical_path(main["cwd"].as_str().unwrap()),
        canonical_path(&workspace)
    );
    fs::create_dir_all(repo.join("sub/dir")).unwrap();
    let mainsub = child("mainsub", &repo.join("sub/dir"));
    assert_eq!(mainsub["workspaceId"], ws_id.as_str(), "{mainsub}");
    assert_eq!(
        canonical_path(mainsub["cwd"].as_str().unwrap()),
        canonical_path(workspace.join("sub/dir"))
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
            "agent",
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
    assert_eq!(
        canonical_path(dotted["cwd"].as_str().unwrap()),
        canonical_path(&workspace)
    );
}

/// A `[launch.env]` template skipped for want of a place is unset, never
/// inherited from demid's own environment (which may hold another agent's
/// per-workspace value when demid was started from inside one).
#[test]
fn skipped_launch_env_templates_are_unset_not_inherited_from_demid() {
    let mut world = World::for_workspace_api();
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
        .args([
            "agent",
            "dispatch",
            "--name",
            "plain",
            "plain launch env task",
        ])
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

    let mut world = World::for_workspace_api();
    world.start_daemon(&[]);
    let repo = world.bookmarked_repo("director-cleanup");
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
    let canonical_lead_path = canonical_path(&path);
    let inventory = rpc(&world, "cache.list", json!({}));
    let cache = PathBuf::from(
        inventory["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| {
                entry["sourceRoot"]
                    .as_str()
                    .and_then(|source| fs::canonicalize(source).ok())
                    .as_ref()
                    == Some(&canonical_lead_path)
            })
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
    assert_eq!(lead["workspaceProjectLead"], lead_id);
    assert_eq!(owner.row(&nested_id)["workspaceProjectLead"], lead_id);
    assert_eq!(
        owner.row(&unrelated_id)["workspaceProjectLead"],
        unrelated_id
    );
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
    world.ok(&[
        "agent",
        "stop",
        "lead",
        "nested",
        "unrelated",
        "joiner",
        "--kill",
    ]);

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

#[test]
fn owner_removes_a_stopped_taken_workspace_lead_without_handback() {
    const PRIVATE: &str = "Owner-only check after taking over.";
    const RESULT: &str = "Private result retained by the owner.";
    let mut world = World::for_workspace_api();
    world.expect_prompt(PRIVATE, RESULT);
    world.start_daemon(&[]);
    let repo = world.bookmarked_repo("owner-taken-remove");
    let mut owner = world.client();
    let root = common::ensure_director(&mut owner);
    let mut director = world.agent_client(&root);
    for (name, operation) in [
        ("lead", "01M9TH7A28JVDZ30P89K9R0037"),
        ("kept", "01M9TH7A28JVDZ30P89K9R0038"),
    ] {
        let id = director.id(
            "agents.spawn",
            json!({"role":"worker", "cwd":repo, "name":name,
                   "workspace":{"kind":"isolated", "base":"main"}}),
        );
        let row = owner.idle(&id);
        let workspace = PathBuf::from(row["cwd"].as_str().unwrap());
        let jj_name = row["jjWorkspace"].as_str().unwrap();
        let taken = owner.ok(
            "project.takeQuiet",
            json!({"leadId":id, "directorId":root, "expectedRevision":0, "operationId":operation}),
        );
        assert_eq!(taken["authority"]["handler"], "owner");
        owner.ok(
            "agents.send",
            json!({"id":id, "text":PRIVATE, "authority":{"leadId":id, "revision":1}}),
        );
        assert!(common::wait(|| owner.ok("agents.result", json!({"id":id}))
            ["text"]
            == RESULT));
        world.ok(&["agent", "stop", &id, "--kill"]);
        owner.until(&id, "stop before deletion", |row| {
            row["lifecycle"]["state"] == "stopped"
        });
        assert!(
            director
                .request("agents.remove", json!({"id":id, "workspace":"forget"}))
                .is_err()
        );
        let keep = name == "kept";
        if keep {
            let output = world.ok(&["agent", "remove", &id, "--keep-workspace"]);
            assert!(
                output.contains(&format!("Workspace kept at {}.", workspace.display())),
                "{output}"
            );
        } else {
            // Substituting the checkout must fail closed, even for its owner.
            let moved = workspace.with_extension("saved");
            fs::rename(&workspace, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &workspace).unwrap();
            let refused = world.demi(&["agent", "remove", &id]);
            assert!(!refused.status.success());
            assert!(
                String::from_utf8_lossy(&refused.stderr).contains("not a Demi-created workspace")
            );
            assert_eq!(
                owner.ok("project.authority", json!({"leadId":id}))["authority"],
                taken["authority"]
            );
            assert_eq!(owner.ok("agents.result", json!({"id":id}))["text"], RESULT);
            assert!(director.request("agents.result", json!({"id":id})).is_err());
            assert!(workspace.is_symlink() && moved.is_dir());
            fs::remove_file(&workspace).unwrap();
            fs::rename(moved, &workspace).unwrap();
            assert_eq!(world.ok(&["agent", "remove", &id]), "lead: removed\n");
        }
        assert_eq!(workspace.is_dir(), keep);
        assert_eq!(
            world.jj(&repo, &["workspace", "list"]).contains(jj_name),
            keep
        );
        assert!(!world.rows().iter().any(|row| row["id"] == id));
        let status = owner.ok(
            "project.authority",
            json!({"leadId":id, "operationId":operation}),
        );
        assert!(status["authority"].is_null());
        assert_eq!(status["receipt"], taken);
    }
}

/// `demi agent remove lead kid` removes leaf first, whatever the order given, and
/// disposes the registered workspace only when it reaches its creator.
#[test]
fn remove_takes_children_first_and_forgets_the_original_creator_workspace() {
    let world = World::for_workspace_api();
    let repo = world.bookmarked_repo("removerepo");
    dispatch_isolated(&world, &repo, "lead");
    let workspace = PathBuf::from(world.row("lead")["cwd"].as_str().unwrap());
    let lead_id = world.row("lead")["id"].as_str().unwrap().to_owned();
    world.expect_case("worker", vec![held_task("kid: task")]);
    world.demi_as(
        &workspace,
        &lead_id,
        &["agent", "dispatch", "--name", "kid", "kid: task"],
    );
    let kid = world.until("kid", "start its turn", |row| row["status"] == "thinking");
    assert_eq!(kid["workspaceId"], world.row("lead")["workspaceId"]);
    world.ok(&["agent", "stop", "lead", "kid", "--kill"]);
    let out = world.ok(&["agent", "remove", "lead", "kid"]);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines, ["kid: removed", "lead: removed"], "{out}");
    assert!(
        !workspace.exists(),
        "creator cleanup deletes the registered workspace"
    );
}
