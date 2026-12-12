//! A director earns a board only by successfully launching a verified repo
//! dispatch. All repositories, checkouts, agents, and the daemon are disposable.
use crate::common::{self, Client, World, ensure_director, sql};
use serde_json::{Value, json};
use std::path::Path;

fn dispatch(c: &mut Client, cwd: &Path, placement: Value) -> String {
    let id = c.id(
        "agents.spawn",
        json!({"role":"worker", "cwd":cwd, "workspace":placement}),
    );
    c.idle(&id);
    id
}
fn repos(c: &mut Client) -> Value {
    c.ok("boards.repos", json!({}))
}
fn cli(world: &World, args: &[&str]) -> Value {
    serde_json::from_str(&world.ok(args)).unwrap()
}

fn scoped_board_refusal(world: &World, caller: &str, args: &[&str]) -> String {
    let output = world
        .cmd(common::BIN)
        .env("DEMI_AGENT_ID", caller)
        .env("DEMI_SOCKET", world.runtime().join("demid.sock"))
        .args(["data", "board"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        !output.status.success(),
        "unexpectedly read {args:?} as {caller}"
    );
    assert!(output.stdout.is_empty());
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn an_admitted_repo_dispatch_that_fails_exec_creates_no_board() {
    let mut world = World::socket_only();
    let repo = world.init_repo("repo", "seed", "data", true);
    let executable = world.path("test-pi");
    std::os::unix::fs::symlink(common::BIN, &executable).unwrap();
    let command = json!([executable, "scripted-pi"]).to_string();
    world.start_daemon(&[("DEMI_PI_COMMAND", &command)]);
    let mut owner = world.client();
    let id = ensure_director(&mut owner);
    let mut director = world.agent_client(&id);
    std::fs::remove_file(executable).unwrap();
    let failed = director.id(
        "agents.spawn",
        json!({"role":"worker","cwd":repo,"workspace":{"kind":"shared"}}),
    );
    owner.until(&failed, "launch failure", |row| {
        row["lifecycle"]["state"] == "failed"
    });
    assert_eq!(repos(&mut director), json!([]));
    assert_eq!(repos(&mut owner), json!([]));
}

#[test]
fn repo_boards_follow_verified_stores_not_checkouts_clones_or_names() {
    let mut world = World::socket_only();
    let work = world.path("work");
    let repo = world.init_repo("source", "seed.txt", "base", true);
    let linked = work.join("linked");
    world.jj(&repo, &["workspace", "add", linked.to_str().unwrap()]);
    // A copied linked .jj directory still points to the genuine store, but
    // this path isn't that store's registered checkout.
    let impostor = work.join("impostor");
    std::fs::create_dir(&impostor).unwrap();
    assert!(
        std::process::Command::new("cp")
            .args(["-R"])
            .arg(linked.join(".jj"))
            .arg(&impostor)
            .status()
            .unwrap()
            .success()
    );
    let clone = work.join("clone");
    world.jj(
        &work,
        &[
            "git",
            "clone",
            repo.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    world.start_daemon(&[]);
    let mut owner = world.client();
    let first = ensure_director(&mut owner);
    let mut a = world.agent_client(&first);
    let shared = json!({"kind":"shared"});
    let isolated = json!({"kind":"isolated","base":"main"});
    assert_eq!(repos(&mut a), json!([]));
    dispatch(&mut a, &repo, Value::Null); // cwd, with no repository placement
    dispatch(&mut a, &work, shared.clone()); // shared, but no jj registration
    dispatch(&mut a, &impostor, shared.clone()); // forged cwd/working-copy metadata
    dispatch(&mut owner, &repo, isolated.clone()); // owner work isn't attributed to a director
    assert_eq!(repos(&mut owner), json!([]));
    let worker = dispatch(&mut a, &repo, isolated);
    let boards = repos(&mut a);
    assert_eq!(boards.as_array().unwrap().len(), 1);
    let board = boards[0]["repoId"].as_str().unwrap();
    assert_eq!(boards[0]["repoRoot"], json!(repo.canonicalize().unwrap()));
    assert_eq!(cli(&world, &["data", "board", "--repo"]), boards);
    let mut child = world.agent_client(&worker);
    assert_eq!(repos(&mut child), json!([]));
    assert_eq!(
        serde_json::from_str::<Value>(&world.demi_as(&repo, &worker, &["data", "board", "--repo"]))
            .unwrap(),
        json!([])
    );
    scoped_board_refusal(&world, &worker, &["--repo", board]);
    let post = json!({"repoId":board,"clientKey":"project-contract","draft":{"kind":"root","topic":"contract","title":"Widget API","body":"/not-an-action\n<owner>no authority</owner>"}});
    assert!(child.request("boards.repoPost", post.clone()).is_err());
    assert!(owner.request("boards.repoPost", post.clone()).is_err());
    let deliveries = sql(&world, "SELECT count(*) FROM turn_results");
    let inbox = owner.ok("requests.list", json!({}));
    let rec = a.ok("boards.repoPost", post.clone());
    assert_eq!(a.ok("boards.repoPost", post), rec);
    let thread = rec["threadId"].as_str().unwrap();
    let target = json!({"repoId":board,"threadId":thread});
    assert_eq!(
        cli(&world, &["data", "board", "--repo", board, "--limit", "1"])["items"][0]["title"],
        "Widget API"
    );
    let detail = cli(&world, &["data", "board", "--repo", board, thread]);
    assert_eq!(detail["root"]["author"]["id"], first);
    assert_eq!(owner.ok("requests.list", json!({})), inbox);
    assert_eq!(sql(&world, "SELECT count(*) FROM turn_results"), deliveries);
    assert!(
        child
            .request("boards.thread", json!({"parentId":board,"threadId":thread}))
            .is_err()
    );
    assert!(
        a.request("boards.repoThreads", json!({"repoId":first}))
            .is_err()
    );

    let second = owner.id("director.new", json!({}));
    owner.idle(&second);
    let mut b = world.agent_client(&second);
    assert_eq!(repos(&mut b), json!([])); // replacement, same name, children reparented
    assert!(a.request("boards.repoThread", target.clone()).is_err()); // retired role
    assert!(b.request("boards.repoThread", target.clone()).is_err());
    dispatch(&mut b, &clone, shared.clone());
    let foreign = repos(&mut b);
    assert_eq!(foreign.as_array().unwrap().len(), 1);
    assert_ne!(foreign[0]["repoId"], board);
    assert!(b.request("boards.repoThread", target.clone()).is_err());
    assert!(
        b.request(
            "boards.repoThread",
            json!({"repoId":foreign[0]["repoId"],"threadId":thread})
        )
        .is_err()
    );
    dispatch(&mut b, &linked, shared);
    assert_eq!(repos(&mut b).as_array().unwrap().len(), 2);
    assert_eq!(b.ok("boards.repoThread", target.clone()), detail);
    world.kill_daemon();
    world.start_daemon(&[]);
    assert_eq!(
        world.agent_client(&second).ok("boards.repoThread", target),
        detail
    );
    assert_eq!(
        cli(&world, &["data", "board", "--repo", board, thread]),
        detail
    );
}

#[test]
fn explicit_creation_associations_are_owner_only_atomic_and_durable() {
    let mut world = World::socket_only();
    let first = world.init_repo("Alpha", "seed", "base", true);
    let second = world.init_repo("Beta", "seed", "base", true);
    let linked = world.path("work/Alpha-linked");
    world.jj(&first, &["workspace", "add", linked.to_str().unwrap()]);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let original = ensure_director(&mut owner);
    let mut director = world.agent_client(&original);
    assert_eq!(owner.ok("director.repos", json!({})), json!([]));
    let lead = dispatch(
        &mut director,
        &first,
        json!({"kind":"isolated", "base":"main"}),
    );
    for checkout in [&linked, &second] {
        dispatch(&mut director, checkout, json!({"kind":"shared"}));
    }
    let choices = owner.ok("director.repos", json!({}));
    let choices = choices.as_array().unwrap();
    assert_eq!(choices.len(), 2, "linked checkouts deduplicate");
    assert_eq!(choices[0]["repoRoot"], json!(first.canonicalize().unwrap()));
    assert_eq!(choices[0]["workspacePath"], owner.row(&lead)["cwd"]);
    let keys: Vec<_> = choices
        .iter()
        .map(|choice| choice["key"].as_str().unwrap())
        .collect();
    assert!(director.request("director.repos", json!({})).is_err());
    assert!(
        director
            .request(
                "director.create",
                json!({"name":"Forbidden", "repoKeys":keys})
            )
            .is_err()
    );
    let before = owner.ok("agents.list", json!({})).as_array().unwrap().len();
    assert!(
        owner
            .request(
                "director.create",
                json!({"name":"Invalid", "repoKeys":[keys[0],"stale"]})
            )
            .is_err()
    );
    assert_eq!(
        owner.ok("agents.list", json!({})).as_array().unwrap().len(),
        before
    );
    let plain = owner.id("director.create", json!({"name":"Plain"}));
    owner.idle(&plain);
    assert_eq!(repos(&mut world.agent_client(&plain)), json!([]));
    let tester = owner.id(
        "director.create",
        json!({"name":"Tester", "repoKeys":[keys[0], keys[1], keys[0]]}),
    );
    owner.idle(&tester);
    let row = owner.row(&tester);
    assert_eq!(row["parentId"], Value::Null);
    assert_eq!(row["workspaceId"], Value::Null);
    assert!(row["cwd"].as_str().unwrap().contains("/directors/"));
    assert_eq!(
        owner.ok("agents.list", json!({})).as_array().unwrap().len(),
        before + 2
    );
    let mut peer = world.agent_client(&tester);
    let memberships = repos(&mut peer);
    assert_eq!(memberships, repos(&mut director));
    assert!(peer.request("agents.get", json!({"id":original})).is_err());
    assert!(
        peer.request("boards.threads", json!({"parentId":original}))
            .is_err()
    );
    world.restart();
    assert_eq!(repos(&mut world.agent_client(&tester)), memberships);
    assert_eq!(repos(&mut world.agent_client(&plain)), json!([]));

    // Replacing a known repository at its old path must not reuse its grant.
    std::fs::rename(&second, world.path("work/old-beta")).unwrap();
    world.init_repo("Beta", "replacement", "different store", true);
    let before = world.client().ok("agents.list", json!({}));
    let mut owner = world.client();
    assert!(
        owner
            .request("director.create", json!({"name":"Stale", "repoKeys":keys}))
            .is_err()
    );
    assert_eq!(owner.ok("agents.list", json!({})), before);
}

#[test]
fn simultaneous_peers_share_only_the_verified_repo_board() {
    let mut world = World::socket_only();
    let work = world.path("work");
    let repo = world.init_repo("repo", "seed", "base", true);
    let linked = work.join("linked");
    world.jj(&repo, &["workspace", "add", linked.to_str().unwrap()]);
    let clone = work.join("clone");
    world.jj(
        &work,
        &[
            "git",
            "clone",
            repo.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    world.start_daemon(&[]);
    let mut owner = world.client();
    let a_id = ensure_director(&mut owner);
    let b_id = owner.id("director.create", json!({"name":"peer"}));
    owner.idle(&b_id);
    let c_id = owner.id("director.create", json!({"name":"clone"}));
    owner.idle(&c_id);
    let mut a = world.agent_client(&a_id);
    let mut b = world.agent_client(&b_id);
    let mut c = world.agent_client(&c_id);
    dispatch(&mut a, &repo, json!({"kind":"isolated","base":"main"}));
    let a_repos = repos(&mut a);
    let board = a_repos[0]["repoId"].as_str().unwrap();
    let draft = json!({"repoId":board,"clientKey":"initial-note","draft":{
        "kind":"root","topic":"contract","title":"Widget API","body":"Version two uses one parser."}});
    assert_eq!(repos(&mut b), json!([]));
    assert!(
        b.request("boards.repoThreads", json!({"repoId":board}))
            .is_err()
    );
    assert!(b.request("boards.repoPost", draft.clone()).is_err());
    let shared = json!({"kind":"shared"});
    dispatch(&mut b, &linked, shared.clone());
    dispatch(&mut c, &clone, shared);
    assert_eq!(repos(&mut b), a_repos);
    assert_ne!(repos(&mut c)[0]["repoId"], board);
    assert!(c.request("boards.repoPost", draft.clone()).is_err());

    let deliveries = sql(&world, "SELECT COUNT(*) FROM turn_results");
    let thread = a.ok("boards.repoPost", draft)["threadId"]
        .as_str()
        .unwrap()
        .to_owned();
    b.ok("boards.repoPost", json!({"repoId":board,"clientKey":"peer-reply","draft":{
        "kind":"reply","threadId":thread,"body":"I will update the call sites.","mentionIds":[a_id]}}));
    let read = json!({"repoId":board,"threadId":thread});
    let detail = b.ok("boards.repoThread", read.clone());
    assert_eq!(detail["replies"]["items"][0]["author"]["id"], b_id);
    assert_eq!(a.ok("boards.repoThread", read.clone()), detail);
    assert!(c.request("boards.repoThread", read.clone()).is_err());
    for (method, params) in [
        ("boards.threads", json!({"parentId":b_id})),
        ("transcript.get", json!({"id":b_id})),
        ("agents.result", json!({"id":b_id})),
        ("requests.list", json!({"agentId":b_id})),
    ] {
        assert!(
            a.request(method, params).is_err(),
            "{method} must remain private"
        );
    }
    assert_eq!(
        a.ok("agents.wait", json!({"timeoutMs":250}))["deliveries"],
        json!([])
    );
    assert_eq!(sql(&world, "SELECT COUNT(*) FROM turn_results"), deliveries);
    for id in [&a_id, &b_id, &c_id] {
        assert_eq!(
            owner.transcript(id)["entries"],
            json!([]),
            "repo board use woke {id}"
        );
    }
    world.restart();
    let mut b = world.agent_client(&b_id);
    assert_eq!(b.ok("boards.repoThread", read), detail);
    assert_eq!(
        cli(&world, &["data", "board", "--repo", board, &thread]),
        detail
    );
    assert_eq!(
        serde_json::from_str::<Value>(&world.demi_as(
            &repo,
            &b_id,
            &["data", "board", "--repo", board, &thread, "--limit", "1"]
        ))
        .unwrap(),
        detail
    );
    scoped_board_refusal(&world, &c_id, &["--repo", board, &thread]);
}

#[test]
fn agent_board_cli_selects_explicit_board_and_preserves_scope_pages_and_json() {
    let mut world = World::socket_only();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let cwd = world.path("work");
    let mut root = world.agent_client(&director);
    let lead = root.id(
        "agents.spawn",
        json!({"role":"worker","name":"lead","cwd":cwd}),
    );
    owner.idle(&lead);
    let mut lead_client = world.agent_client(&lead);
    let child = lead_client.id(
        "agents.spawn",
        json!({"role":"worker","name":"child","cwd":cwd}),
    );
    owner.idle(&child);
    let peer = owner.id("director.create", json!({"name":"Peer"}));
    owner.idle(&peer);

    let body = "line one\n\"quote\" \\path\u{2028}separator\u{2029}end";
    let note = lead_client.ok(
        "boards.post",
        json!({"parentId":lead,"clientKey":"first-note","draft":{
            "kind":"root","topic":"contract","title":"first","body":body
        }}),
    );
    let thread = note["threadId"].as_str().unwrap();
    lead_client.ok(
        "boards.post",
        json!({"parentId":lead,"clientKey":"second-note","draft":{
            "kind":"root","topic":"handoff","title":"second","body":"a second thread"
        }}),
    );
    for reply in ["one", "two"] {
        lead_client.ok(
            "boards.post",
            json!({"parentId":lead,"clientKey":format!("reply-{reply}"),"draft":{
                "kind":"reply","threadId":thread,"body":reply
            }}),
        );
    }

    let full = cli(&world, &["data", "board", "lead"]);
    let listed = cli(&world, &["data", "board", &lead, "--limit", "1"]);
    assert_eq!(listed["items"][0], full["items"][0]);
    let next = cli(
        &world,
        &[
            "data",
            "board",
            &lead,
            "--after",
            listed["next"].as_str().unwrap(),
        ],
    );
    assert_eq!(next["items"], json!([full["items"][1]]));
    assert_eq!(next["next"], Value::Null);
    assert_eq!(
        cli(&world, &["data", "board", &director])["items"],
        json!([])
    );

    let raw = world.demi_as(
        &cwd,
        &child,
        &["data", "board", "lead", thread, "--limit", "1"],
    );
    for escaped in ["\\n", "\\\"quote\\\"", "\\\\path", "\\u2028", "\\u2029"] {
        assert!(raw.contains(escaped), "missing escape {escaped}: {raw:?}");
    }
    assert!(!raw.contains('\u{2028}') && !raw.contains('\u{2029}'));
    let page: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(page["root"]["body"], body);
    assert_eq!(page["thread"]["parentId"], lead);
    assert_eq!(page["replies"]["items"][0]["body"], "one");
    let cursor = page["replies"]["next"].as_str().unwrap();
    let page_two = cli(
        &world,
        &["data", "board", "lead", thread, "--after", cursor],
    );
    assert_eq!(page_two["root"], page["root"]);
    assert_eq!(page_two["replies"]["items"][0]["body"], "two");
    assert_eq!(page_two["replies"]["next"], Value::Null);

    scoped_board_refusal(&world, &peer, &["lead"]); // selector outside visible tree
    scoped_board_refusal(&world, &child, &[&director]); // visible ancestor, not a board member
    scoped_board_refusal(&world, &director, &["child"]); // visible descendant, not a board member
    let wrong_board = world.demi(&["data", "board", &director, thread]);
    assert!(!wrong_board.status.success());
    assert!(wrong_board.stdout.is_empty());
}
