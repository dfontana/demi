use super::*;

fn jj_revision(w: &World, cwd: &Path, revset: &str) -> String {
    let mut command = Command::new("jj");
    w.env(&mut command);
    let output = command
        .current_dir(cwd)
        .args(["log", "-r", revset, "--no-graph", "-T", "commit_id"])
        .args(["--config", "snapshot.auto-update-stale=false"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "jj log -r {revset}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn bridge_dispatch_can_choose_main_when_trunk_resolves_to_root() {
    let mut w = World::new();
    let repo = w.repo("base-repo");
    w.repo_jj(&repo, &["bookmark", "set", "main", "-r", "@"]);
    w.repo_jj(
        &repo,
        &[
            "config",
            "set",
            "--repo",
            "revset-aliases.\"trunk()\"",
            "root()",
        ],
    );
    let root = jj_revision(&w, &repo, "root()");
    let main = jj_revision(&w, &repo, "main");
    assert_ne!(main, root, "main must point to a real non-root commit");
    assert_eq!(jj_revision(&w, &repo, "trunk()"), root);

    w.start();
    let mut owner = w.client();
    let director = owner.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    owner.idle(&director);
    let mut bridge = w.agent_client(&director);

    let default = bridge.ok(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":repo, "task":"default root base",
            "workspace":{"kind":"isolated"}
        }),
    );
    let default_id = default["id"].as_str().unwrap();
    let failed = owner.until(default_id, "default root base refusal", |row| {
        row["lifecycle"]["state"] == "failed"
    });
    let message = failed["lifecycle"]["message"].as_str().unwrap();
    assert!(message.contains("root commit"), "{message}");
    assert!(message.contains("demi dispatch --base"), "{message}");
    assert!(
        message.contains("dispatch` tool's `base` argument"),
        "{message}"
    );

    let explicit = bridge.ok(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":repo, "task":"explicit main base",
            "workspace":{"kind":"isolated", "base":"main"}
        }),
    );
    let explicit_id = explicit["id"].as_str().unwrap();
    let row = owner.idle(explicit_id);
    assert_eq!(
        row["parentId"], director,
        "spawn must use the bridge identity"
    );
    let workspace = PathBuf::from(row["cwd"].as_str().unwrap());
    assert_ne!(workspace, repo);
    // `workspace add` gives the new workspace its own working-copy commit on
    // top of the requested base.
    assert_eq!(jj_revision(&w, &workspace, "@-"), main);
}

#[test]
fn worker_children_join_by_default_and_isolated_ones_freeze_parent_without_its_base() {
    let mut w = World::new();
    let repo = w.repo("nested-base-repo");
    w.repo_jj(&repo, &["bookmark", "set", "main", "-r", "@"]);
    let main = jj_revision(&w, &repo, "main");

    w.start();
    let mut owner = w.client();
    let director = owner.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    owner.idle(&director);
    let mut dispatch = w.agent_client(&director);
    let parent_id = dispatch.ok(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":repo, "task":"parent with explicit main base",
            "workspace":{"kind":"isolated", "base":"main"}
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let parent = owner.idle(&parent_id);
    let parent_path = PathBuf::from(parent["cwd"].as_str().unwrap());
    assert_eq!(jj_revision(&w, &parent_path, "@-"), main);

    fs::write(
        parent_path.join("parent-only.txt"),
        "only in the parent's work\n",
    )
    .unwrap();
    let parent_snapshot = jj_revision(&w, &parent_path, "@");
    assert_ne!(parent_snapshot, main, "parent edit must be snapshotted");
    assert_eq!(jj_revision(&w, &parent_path, "@-"), main);

    // Omitting workspace/base joins the parent's workspace (owner).
    let mut nested_dispatch = w.agent_client(&parent_id);
    let joined_id = nested_dispatch.ok(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":parent_path, "task":"default nested child"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let joined = owner.idle(&joined_id);
    assert_eq!(joined["parentId"], parent_id);
    assert_eq!(joined["workspaceId"], parent["workspaceId"]);
    assert_eq!(joined["cwd"], parent["cwd"]);
    assert_eq!(jj_revision(&w, &parent_path, "@"), parent_snapshot);

    // Isolated without a base does not take the parent's dispatch-specific
    // `main` base: the nested checkpoint includes the parent's edits.
    let nested_id = nested_dispatch.ok(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":parent_path, "task":"isolated nested child",
            "workspace":{"kind":"isolated"}
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let nested = owner.idle(&nested_id);
    assert_eq!(nested["parentId"], parent_id);
    let nested_path = PathBuf::from(nested["cwd"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(nested_path.join("parent-only.txt")).unwrap(),
        "only in the parent's work\n"
    );
    assert_eq!(jj_revision(&w, &nested_path, "@-"), parent_snapshot);
    assert_eq!(jj_revision(&w, &parent_path, "@-"), parent_snapshot);
    let parent_after_checkpoint = jj_revision(&w, &parent_path, "@");

    // A real child base is explicit: it skips freezing and stays on `main`.
    let explicit_id = nested_dispatch.ok(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":parent_path, "task":"explicit-main child",
            "workspace":{"kind":"isolated", "base":"main"}
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let explicit = owner.idle(&explicit_id);
    let explicit_path = PathBuf::from(explicit["cwd"].as_str().unwrap());
    assert!(!explicit_path.join("parent-only.txt").exists());
    assert_eq!(jj_revision(&w, &explicit_path, "@-"), main);
    assert_eq!(jj_revision(&w, &parent_path, "@-"), parent_snapshot);
    assert_eq!(jj_revision(&w, &parent_path, "@"), parent_after_checkpoint);
}
