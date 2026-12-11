use super::*;

fn jj_revision(w: &World, cwd: &Path, revset: &str) -> String {
    w.jj(cwd, &["log", "-r", revset, "--no-graph", "-T", "commit_id"])
        .trim()
        .to_owned()
}

#[test]
fn bridge_dispatch_can_choose_main_when_trunk_resolves_to_root() {
    let mut w = World::new();
    let repo = w.repo("base-repo");
    w.jj(&repo, &["bookmark", "set", "main", "-r", "@"]);
    w.jj(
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
    let director = owner.id("director.ensure", json!({}));
    owner.idle(&director);
    let mut bridge = w.agent_client(&director);

    let refused = bridge
        .request(
            "agents.spawn",
            json!({
                "role":"worker", "cwd":repo, "task":"default root base",
                "workspace":{"kind":"isolated"}
            }),
        )
        .unwrap_err();
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("root commit"), "{message}");
    assert!(message.contains("demi agent dispatch --base"), "{message}");
    assert!(
        message.contains("dispatch` tool's `base` argument"),
        "{message}"
    );

    let explicit = bridge.ok(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":repo,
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
fn worker_children_share_by_default_and_isolated_ones_pin_without_advancing_parent() {
    let mut w = World::new();
    let repo = w.repo("nested-base-repo");
    w.jj(&repo, &["bookmark", "set", "main", "-r", "@"]);
    let main = jj_revision(&w, &repo, "main");

    w.start();
    let mut owner = w.client();
    let director = owner.id("director.ensure", json!({}));
    owner.idle(&director);
    let mut dispatch = w.agent_client(&director);
    let parent_id = dispatch.id(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":repo,
            "workspace":{"kind":"isolated", "base":"main"}
        }),
    );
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
    let joined_id = nested_dispatch.id("agents.spawn", json!({"role":"worker", "cwd":parent_path}));
    let joined = owner.idle(&joined_id);
    assert_eq!(joined["parentId"], parent_id);
    assert_eq!(joined["workspaceId"], parent["workspaceId"]);
    assert_eq!(
        Path::new(joined["cwd"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        Path::new(parent["cwd"].as_str().unwrap())
            .canonicalize()
            .unwrap()
    );
    assert_eq!(jj_revision(&w, &parent_path, "@"), parent_snapshot);

    // Isolated without a base does not take the parent's dispatch-specific
    // `main` base: the nested checkpoint includes the parent's edits.
    let nested_id = nested_dispatch.id(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":parent_path,
            "workspace":{"kind":"isolated"}
        }),
    );
    let nested = owner.idle(&nested_id);
    assert_eq!(nested["parentId"], parent_id);
    let nested_path = PathBuf::from(nested["cwd"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(nested_path.join("parent-only.txt")).unwrap(),
        "only in the parent's work\n"
    );
    assert_eq!(jj_revision(&w, &nested_path, "@-"), parent_snapshot);
    assert_eq!(jj_revision(&w, &parent_path, "@-"), main);
    assert_eq!(jj_revision(&w, &parent_path, "@"), parent_snapshot);

    // An explicit child base uses `main` without rewriting the parent.
    let explicit_id = nested_dispatch.id(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":parent_path,
            "workspace":{"kind":"isolated", "base":"main"}
        }),
    );
    let explicit = owner.idle(&explicit_id);
    let explicit_path = PathBuf::from(explicit["cwd"].as_str().unwrap());
    assert!(!explicit_path.join("parent-only.txt").exists());
    assert_eq!(jj_revision(&w, &explicit_path, "@-"), main);
    assert_eq!(jj_revision(&w, &parent_path, "@-"), main);
    assert_eq!(jj_revision(&w, &parent_path, "@"), parent_snapshot);
}
