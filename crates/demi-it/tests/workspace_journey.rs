//! Managed placement and handoff journey against disposable jj repos, a temp HOME,
//! and the fake Pi binary. No installed daemon or live harness is used.

use std::fs;
use std::path::{Path, PathBuf};

use demi_protocol::daemon::RpcError;
use serde_json::{Value, json};

mod common;
use common::{Client, World, sql, wait};

fn expect_held_task(world: &World, input: &str) {
    world.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},
            "emit":[
                {"reply":{"success":true,"data":{"disposition":"started"}}},
                {"record":{"type":"agent_start"}},
                {"record":{"type":"message_end","message":{"role":"user","content":input}}}
            ]
        })],
    );
}

fn cli_id(output: &str) -> &str {
    output.split_whitespace().nth(1).expect("dispatch id")
}

fn commit_id(world: &World, cwd: &Path, revset: &str) -> String {
    world
        .jj(
            cwd,
            &[
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                revset,
                "-T",
                "commit_id ++ \"\\n\"",
            ],
        )
        .trim()
        .to_owned()
}

fn no_launches(world: &World, id: &str) {
    assert_eq!(
        sql(
            world,
            &format!("SELECT COUNT(*) FROM launches WHERE agent_id = '{id}'"),
        )[0][0],
        0,
        "rejected placement must not start the fake harness"
    );
    assert!(
        !world.agent_dir(id).join("launch.1.json").exists(),
        "rejected placement must not write a launch manifest"
    );
}

/// Bad placement may be rejected at RPC admission or persisted as a failed
/// agent row, but must never acquire a workspace/launch by falling back to the
/// requested external cwd or a different base.
fn rejected_without_launch(world: &World, client: &mut Client, name: &str, params: Value) {
    let launches_before = sql(world, "SELECT COUNT(*) FROM launches")[0][0]
        .as_i64()
        .unwrap();
    match client.request("agents.spawn", params) {
        Err(error) => {
            assert_ne!(
                error["code"],
                Value::Null,
                "RPC rejection is typed: {error}"
            );
        }
        Ok(created) => {
            let id = created["id"].as_str().expect("spawn returns an id");
            let row = client.until(id, "failed placement", |row| {
                row["lifecycle"]["state"] == "failed"
            });
            assert_eq!(row["name"], name);
            no_launches(world, id);
        }
    }
    assert_eq!(
        sql(world, "SELECT COUNT(*) FROM launches")[0][0],
        launches_before,
        "a bad source/base must not launch a fallback harness"
    );
}

#[test]
fn explicit_shared_and_isolated_are_distinct_and_bad_source_or_base_never_falls_back() {
    let world = World::sandbox();
    let repo = world.init_repo("placement", "seed.txt", "base\n", true);
    let other = world.init_repo("external", "other.txt", "other base\n", true);
    let non_repo = world.path("work/not-a-repo");
    fs::create_dir_all(&non_repo).unwrap();

    // The owner can explicitly share its ordinary checkout or request a
    // separate linked workspace; the latter pins the resolved base commit.
    world.expect_prompt("read only", "shared task done");
    world.expect_prompt("implement", "isolated task done");
    expect_held_task(&world, "isolated external source");
    world.ok(&[
        "dispatch",
        "--shared",
        "--cwd",
        repo.to_str().unwrap(),
        "--name",
        "shared-owner",
        "read only",
    ]);
    let shared = world.idle("shared-owner");
    assert!(shared["workspaceId"].is_null(), "{shared}");
    assert_eq!(shared["cwd"], repo.display().to_string());

    world.ok(&[
        "dispatch",
        "--isolated",
        "--base",
        "main",
        "--cwd",
        repo.to_str().unwrap(),
        "--name",
        "isolated-owner",
        "implement",
    ]);
    let isolated = world.idle("isolated-owner");
    let workspace_id = isolated["workspaceId"]
        .as_str()
        .expect("isolated workspace");
    let isolated_path = PathBuf::from(isolated["cwd"].as_str().unwrap());
    assert_ne!(isolated_path, repo);
    assert!(isolated_path.starts_with(world.path("home/data/demi/workspaces")));
    assert_eq!(
        sql(
            &world,
            &format!("SELECT base_commit FROM workspaces WHERE id = '{workspace_id}'"),
        )[0][0],
        commit_id(&world, &repo, "main")
    );

    let mut owner = world.client();
    let mut lead_client = world.agent_client(isolated["id"].as_str().unwrap());
    let bad_shared = json!({
        "role":"worker", "name":"cross-repo-shared", "cwd":other,
        "task":"must not fall back to another checkout", "workspace":{"kind":"shared"}
    });
    rejected_without_launch(&world, &mut lead_client, "cross-repo-shared", bad_shared);

    // An explicit linked workspace is the only accepted cross-repo worker
    // placement; it must stay linked to the requested repo, not run in it.
    let external_id = lead_client.id(
        "agents.spawn",
        json!({
            "role":"worker", "name":"cross-repo-isolated", "cwd":other,
            "task":"isolated external source", "workspace":{"kind":"isolated", "base":"main"}
        }),
    );
    let external = owner.until(&external_id, "isolated external placement", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "thinking"
    });
    assert_ne!(external["cwd"], json!(other));
    assert!(external["workspaceId"].is_string(), "{external}");
    assert_eq!(
        sql(
            &world,
            &format!(
                "SELECT repo_root FROM workspaces WHERE id = '{}'",
                external["workspaceId"].as_str().unwrap()
            ),
        )[0][0],
        fs::canonicalize(other).unwrap().display().to_string()
    );

    rejected_without_launch(
        &world,
        &mut lead_client,
        "bad-source",
        json!({
            "role":"worker", "name":"bad-source", "cwd":non_repo,
            "task":"must fail without using the parent or external cwd",
            "workspace":{"kind":"isolated"}
        }),
    );
    rejected_without_launch(
        &world,
        &mut lead_client,
        "bad-base",
        json!({
            "role":"worker", "name":"bad-base", "cwd":isolated_path,
            "task":"must not fall back to the parent snapshot",
            "workspace":{"kind":"isolated", "base":"no-such-revision()"}
        }),
    );
}

fn board_post(caller: &mut Client, parent: &str, key: &str, draft: Value) -> Value {
    caller.ok(
        "boards.post",
        json!({"parentId":parent, "clientKey":key, "draft":draft}),
    )
}

fn assert_refused(client: &mut Client, method: &str, params: Value) -> Value {
    let error = client.request(method, params).unwrap_err();
    assert_eq!(error["code"], RpcError::REFUSED, "{method}: {error}");
    error
}

#[test]
fn siblings_coordinate_fold_and_clean_in_the_original_leads_workspace_before_pinning_review() {
    let world = World::sandbox();
    let repo = world.init_repo("managed-project", "seed.txt", "seed\n", true);
    world.expect_prompt("project lead", "lead ready");
    expect_held_task(&world, "UI worker");
    expect_held_task(&world, "API worker");
    world.ok(&[
        "dispatch",
        "--isolated",
        "--base",
        "main",
        "--cwd",
        repo.to_str().unwrap(),
        "--name",
        "lead",
        "project lead",
    ]);
    let lead = world.idle("lead");
    let lead_id = lead["id"].as_str().unwrap().to_owned();
    let lead_path = PathBuf::from(lead["cwd"].as_str().unwrap());
    let lead_workspace_id = lead["workspaceId"].as_str().unwrap().to_owned();
    let lead_workspace_name = lead["jjWorkspace"].as_str().unwrap().to_owned();
    let base = commit_id(&world, &lead_path, "@-");

    // A direct child can explicitly share only the lead's own managed
    // workspace. A second child gets an independent linked workspace.
    let shared_out = world.demi_as(
        &lead_path,
        &lead_id,
        &[
            "dispatch",
            "--shared",
            "--cwd",
            lead_path.to_str().unwrap(),
            "--name",
            "ui",
            "UI worker",
        ],
    );
    let ui_id = cli_id(&shared_out).to_owned();
    let ui = world.until("ui", "shared worker starts", |row| {
        row["status"] == "thinking"
    });
    assert_eq!(ui["workspaceId"], lead_workspace_id);
    assert_eq!(ui["cwd"], lead_path.display().to_string());

    let mut lead_client = world.agent_client(&lead_id);
    let api_id = lead_client.id(
        "agents.spawn",
        json!({
            "role":"worker", "name":"api", "cwd":lead_path, "task":"API worker",
            "workspace":{"kind":"isolated"}
        }),
    );
    let api = world.client().until(&api_id, "isolated API worker", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "thinking"
    });
    let api_path = PathBuf::from(api["cwd"].as_str().unwrap());
    let api_workspace_id = api["workspaceId"].as_str().expect("API workspace");
    assert_ne!(api_workspace_id, lead_workspace_id);
    assert_ne!(api_path, lead_path);
    assert_eq!(
        sql(
            &world,
            &format!("SELECT base_commit FROM workspaces WHERE id = '{api_workspace_id}'"),
        )[0][0],
        commit_id(&world, &lead_path, "@")
    );

    // API and UI use their common parent board as a pull-only handoff. Board
    // traffic does not steer either worker or the original lead.
    let mut api_client = world.agent_client(&api_id);
    let mut ui_client = world.agent_client(&ui_id);
    let mut owner = world.client();
    // Wait for both initial tasks to enter their journals. The strict fake
    // holds both turns, so no completion delivery can race the board checks.
    for (id, task) in [(&ui_id, "UI worker"), (&api_id, "API worker")] {
        assert!(wait(|| owner.transcript(id)["entries"]
            .to_string()
            .contains(task)));
    }
    let api_transcript = owner.transcript(&api_id)["entries"].clone();
    let ui_transcript = owner.transcript(&ui_id)["entries"].clone();
    let lead_transcript = owner.transcript(&lead_id)["entries"].clone();
    let section = board_post(
        &mut api_client,
        &lead_id,
        "api-contract",
        json!({
            "kind":"root", "topic":"contract", "title":"Response field",
            "body":"API emits `ready_at` as an optional RFC3339 string."
        }),
    );
    let thread_id = section["threadId"].as_str().unwrap().to_owned();
    assert_eq!(
        ui_client.ok("boards.threads", json!({"parentId":lead_id}))["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let thread_params = json!({"parentId":lead_id, "threadId":thread_id});
    assert_eq!(
        ui_client.ok("boards.thread", thread_params.clone())["root"]["author"]["id"],
        api_id
    );
    board_post(
        &mut ui_client,
        &lead_id,
        "ui-handoff",
        json!({
            "kind":"reply", "threadId":thread_id,
            "body":"UI renders the field as a localized date; missing means hidden.",
            "mentionIds":[api_id]
        }),
    );
    let response = api_client.ok("boards.thread", thread_params.clone());
    assert_eq!(response["replies"]["items"][0]["author"]["id"], ui_id);
    assert_eq!(response["replies"]["items"][0]["mentions"][0]["id"], api_id);
    assert_eq!(owner.transcript(&api_id)["entries"], api_transcript);
    assert_eq!(owner.transcript(&ui_id)["entries"], ui_transcript);
    assert_eq!(owner.transcript(&lead_id)["entries"], lead_transcript);

    // Before any child work is folded or reaped, the original lead cannot
    // publish a managed handoff. The owner cannot create that bridge-only
    // round either, and no partial feature becomes visible.
    let pre_fold_tip = commit_id(&world, &lead_path, "@");
    let refusal = json!({
        "title":"Managed project", "base":base, "tip":pre_fold_tip,
        "summary":"Attempt before folding subordinate work.",
        "expectedRound":null
    });
    assert_refused(&mut lead_client, "review.lead_publish", refusal.clone());
    assert_refused(&mut owner, "review.lead_publish", refusal);
    assert_eq!(owner.ok("review.list", json!({})), json!([]));

    // The child writes and commits only in its own linked workspace. The
    // original lead folds the change into its one retained lineage.
    fs::write(api_path.join("api.txt"), "API implementation\n").unwrap();
    world.jj(&api_path, &["commit", "-m", "API implementation"]);
    fs::write(lead_path.join("ui.txt"), "UI integration\n").unwrap();
    let api_jj_name = api["jjWorkspace"].as_str().unwrap();
    world.jj(
        &lead_path,
        &[
            "squash",
            "--from",
            &format!("{api_jj_name}@-"),
            "--into",
            &format!("{lead_workspace_name}@"),
            "--use-destination-message",
        ],
    );
    assert_eq!(
        fs::read_to_string(lead_path.join("api.txt")).unwrap(),
        "API implementation\n"
    );
    assert_eq!(
        fs::read_to_string(lead_path.join("ui.txt")).unwrap(),
        "UI integration\n"
    );

    // Cleanup is performed by the original lead. The independent child must
    // be explicitly forgotten; the shared child must not dispose the lead's
    // workspace. No child workspaces remain to block the managed handoff.
    lead_client.ok("agents.stop", json!({"id":api_id, "mode":"kill"}));
    lead_client.ok("agents.stop", json!({"id":ui_id, "mode":"kill"}));
    world.until("api", "stopped", |row| {
        row["lifecycle"]["state"] == "stopped"
    });
    world.until("ui", "stopped", |row| {
        row["lifecycle"]["state"] == "stopped"
    });
    lead_client.ok("agents.remove", json!({"id":api_id, "workspace":"forget"}));
    lead_client.ok("agents.remove", json!({"id":ui_id, "workspace":"keep"}));
    assert!(
        !api_path.exists(),
        "folded subordinate workspace is cleaned up"
    );
    assert!(lead_path.exists(), "the original lead workspace remains");
    let workspaces = world.jj(&repo, &["workspace", "list", "-T", "name ++ \"\\n\""]);
    assert!(workspaces.lines().any(|name| name == lead_workspace_name));
    assert!(!workspaces.lines().any(|name| name == api_jj_name));

    // A managed publish snapshots the exact registered lead workspace only;
    // its first accepted round is visible to the owner with immutable IDs.
    let tip = commit_id(&world, &lead_path, "@");
    assert_ne!(tip, pre_fold_tip, "folded work must advance the lead tip");
    let published = lead_client.ok(
        "review.lead_publish",
        json!({
            "title":"Managed project", "base":base, "tip":tip,
            "summary":"Folded API work and integrated UI in the original lead workspace.",
            "expectedRound":null
        }),
    );
    let feature_id = published["featureId"]
        .as_str()
        .expect("managed publish returns its assigned feature id")
        .to_owned();
    assert_eq!(published["managed"]["leadId"], lead_id);
    assert_eq!(published["managed"]["workspaceId"], lead_workspace_id);
    assert_eq!(
        published["managed"]["workspaceRoot"],
        lead_path.display().to_string()
    );
    assert_eq!(published["managed"]["pinnedBase"], base);
    assert_eq!(published["round"]["round"], 1);
    assert_eq!(published["round"]["base"], base);
    assert_eq!(published["round"]["tip"], tip);
    let listed = owner.ok("review.list", json!({}));
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["featureId"] == feature_id),
        "owner can see a managed handoff after the lead publishes: {listed}"
    );
    let detail: Value = serde_json::from_str(&world.ok(&["review", "get", &feature_id]))
        .expect("owner CLI review detail is JSON");
    let pinned = detail
        .pointer("/selectedRound")
        .or_else(|| detail.pointer("/rounds/0"))
        .expect("round 1 is selected or listed");
    assert_eq!(pinned["round"], 1);
    assert_eq!(pinned["base"], base);
    assert_eq!(pinned["tip"], tip);
    assert_eq!(
        detail["feature"]["workspaceRoot"],
        lead_path.display().to_string()
    );
    assert_eq!(detail["feature"]["managed"]["leadId"], lead_id);
    assert_eq!(
        detail["feature"]["managed"]["workspaceId"],
        lead_workspace_id
    );
    assert_eq!(detail["feature"]["managed"]["pinnedBase"], base);
    assert_eq!(pinned["managedEvidence"]["descendantAgents"], 0);
    assert_eq!(pinned["managedEvidence"]["descendantWorkspaces"], 0);

    let plan = world.ok(&["review", "hunk", &feature_id]);
    assert!(
        plan.contains(&format!("Pinned review round 1 ({base} → {tip})")),
        "{plan}"
    );
    assert!(plan.contains(&lead_path.display().to_string()), "{plan}");
    assert!(
        plan.contains("run manually"),
        "Hunk remains an owner-run external handoff: {plan}"
    );
}
