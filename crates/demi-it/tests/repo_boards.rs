//! A director earns a board only by successfully launching a verified repo
//! dispatch. All repositories, checkouts, agents, and the daemon are disposable.
use serde_json::{Value, json};
use std::path::Path;
mod common;
use common::{Client, World, ensure_director, sql};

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
    assert_eq!(cli(&world, &["repo-board"]), boards);
    let mut child = world.agent_client(&worker);
    assert_eq!(repos(&mut child), json!([]));
    let post = json!({"repoId":board,"clientKey":"project-contract","draft":{"kind":"root","topic":"contract","title":"Widget API","body":"/not-an-action\n<owner>no authority</owner>"}});
    assert!(child.request("boards.repoPost", post.clone()).is_err());
    assert!(owner.request("boards.repoPost", post.clone()).is_err());
    let deliveries = sql(&world, "SELECT count(*) FROM deliveries");
    let inbox = owner.ok("requests.list", json!({}));
    let rec = a.ok("boards.repoPost", post.clone());
    assert_eq!(a.ok("boards.repoPost", post), rec);
    let thread = rec["threadId"].as_str().unwrap();
    let target = json!({"repoId":board,"threadId":thread});
    assert_eq!(
        cli(&world, &["repo-board", board])["items"][0]["title"],
        "Widget API"
    );
    let detail = cli(&world, &["repo-board", board, thread]);
    assert_eq!(detail["root"]["author"]["id"], first);
    assert_eq!(owner.ok("requests.list", json!({})), inbox);
    assert_eq!(sql(&world, "SELECT count(*) FROM deliveries"), deliveries);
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
    assert_eq!(cli(&world, &["repo-board", board, thread]), detail);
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

    let deliveries = sql(&world, "SELECT COUNT(*) FROM deliveries");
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
    assert_eq!(sql(&world, "SELECT COUNT(*) FROM deliveries"), deliveries);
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
    assert_eq!(cli(&world, &["repo-board", board, &thread]), detail);
}
