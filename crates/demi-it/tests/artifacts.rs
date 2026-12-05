//! Owner artifact review through the built CLI, temp daemon and scripted Pi.
//! The only TCP requests go to the temporary loopback viewer.

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

mod common;
#[allow(dead_code, reason = "this journey uses only the PTY client helper")]
#[path = "common/pty.rs"]
mod pty;
use common::{BIN, WAIT, World};
use pty::TuiPty;

const KEY: &str = "rollout";

/// Record only the stage at Pi's actual launch boundary, then run the usual
/// scripted peer. No environment from the owner is recorded or inherited.
fn record_stage_on_launch(world: &mut World) {
    let script = r#"
set -eu
printf '%s' "${DEMI_ARTIFACT_STAGE:?missing artifact stage}" > "$HOME/stage-$DEMI_AGENT_ID"
exec "$0" scripted-pi "$@"
"#;
    world.extra_env.push((
        "DEMI_PI_COMMAND".into(),
        json!(["sh", "-c", script, BIN]).to_string(),
    ));
}

fn launch(world: &World, name: &str, repo: Option<&Path>) -> (String, PathBuf) {
    world.expect_prompt(name, "Report inputs ready");
    let mut args = vec!["agent", "dispatch", "--name", name];
    if let Some(repo) = repo {
        args.extend([
            "--isolated",
            "--base",
            "main",
            "--cwd",
            repo.to_str().unwrap(),
        ]);
    }
    args.push(name);
    world.ok(&args);
    let row = world.idle(name);
    let id = row["id"].as_str().unwrap().to_owned();
    let stage = PathBuf::from(fs::read_to_string(world.path(&format!("home/stage-{id}"))).unwrap());
    let expected = world.path("home/data/demi/artifacts/v1/stage").join(&id);
    assert!(stage.is_absolute() && stage.is_dir(), "stage: {stage:?}");
    // macOS may spell the same temporary directory with a /private prefix.
    assert_eq!(
        stage.canonicalize().unwrap(),
        expected.canonicalize().unwrap()
    );
    (id, stage)
}

fn publication(key: &str, title: &str, files: &[&str]) -> Value {
    json!({"key":key, "title":title, "entry":files[0], "files":files})
}

fn publish(world: &World, id: &str, key: &str, title: &str, files: &[&str]) -> Value {
    // The fake Pi is offline, so the test supplies its bridge-side RPC.
    world
        .agent_client(id)
        .ok("artifacts.publish", publication(key, title, files))
}

fn unpublish(world: &World, creator: &str, key: &str) {
    let result: Value = serde_json::from_str(&world.ok(&[
        "data",
        "artifacts",
        "remove",
        "--creator",
        creator,
        key,
        "--json",
    ]))
    .unwrap();
    assert_eq!(result["removed"], true);
}

fn list(world: &World, creator: Option<&str>) -> Value {
    let mut args = vec!["data", "artifacts", "ls", "--json"];
    if let Some(id) = creator {
        args.extend(["--creator", id]);
    }
    serde_json::from_str(&world.ok(&args)).unwrap()
}

struct Shelf(SocketAddrV4);

impl Shelf {
    fn config(&self, world: &World) {
        world.config(format!("[artifacts]\nport = {}\n", self.0.port()));
    }

    fn path<'a>(&self, url: &'a str) -> &'a str {
        let path = url.strip_prefix(&format!("http://{}", self.0)).unwrap();
        assert!(
            path.starts_with('/'),
            "expected a loopback viewer URL: {url}"
        );
        path
    }

    fn get(&self, path: &str, status: u16) -> String {
        let deadline = Duration::from_secs(5);
        let mut stream = TcpStream::connect_timeout(&self.0.into(), deadline).unwrap();
        stream.set_read_timeout(Some(deadline)).unwrap();
        stream.set_write_timeout(Some(deadline)).unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.0
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").expect("HTTP response");
        assert_eq!(
            head.split_whitespace()
                .nth(1)
                .unwrap()
                .parse::<u16>()
                .unwrap(),
            status,
            "GET {path}: {head}\n{body}"
        );
        body.to_owned()
    }
}

fn write_markdown(stage: &Path, key: &str, body: &str) {
    let inputs = stage.join(key);
    fs::create_dir(&inputs).unwrap();
    fs::write(inputs.join("notes.md"), body).unwrap();
}

fn review_in_terminal(world: &World) {
    let mut terminal = TuiPty::spawn(world, 28, 120, &[("TERM", "xterm-256color")]);
    terminal.wait_for("director chat", WAIT, |t| t.shown("to director ·"));
    terminal.send(b" w");
    let reporter = "· reporter ·";
    terminal.wait_for("reporter in project chooser", WAIT, |t| {
        t.shown("Projects") && t.shown(reporter)
    });
    let (row, col) = terminal
        .screen_rows()
        .iter()
        .enumerate()
        .find_map(|(y, row)| {
            row.find(reporter)
                .map(|at| (y + 1, row[..at].chars().count() + 1))
        })
        .unwrap();
    terminal.send(format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").as_bytes());
    terminal.wait_for("reporter chat", WAIT, |t| t.shown("to reporter ·"));
    terminal.send(b" a");
    terminal.wait_for("selected creator's current receipt", WAIT, |t| {
        t.shown("Artifacts · reporter") && t.shown("Rollout reviewed  [rollout]")
    });
    // The production Copy action also writes the local desktop clipboard
    // (including on macOS); don't touch it in this isolated PTY journey.
    assert!(terminal.shown("Enter copy URL"));
    terminal.quit();
}

#[test]
fn owner_reviews_the_current_artifact_until_its_creator_is_removed() {
    let mut world = World::socket_only();
    record_stage_on_launch(&mut world);
    // Config uses a nonzero port. Ask the OS for a free candidate and drop
    // the reservation before startup; readiness below also checks the bind.
    let shelf = Shelf(
        match TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .local_addr()
            .unwrap()
        {
            std::net::SocketAddr::V4(addr) => addr,
            std::net::SocketAddr::V6(_) => unreachable!("IPv4 bind"),
        },
    );
    shelf.config(&world);
    world.start_daemon(&[]);
    assert_eq!(
        list(&world, None)["status"],
        "ready",
        "{}",
        world.daemon_logs()
    );

    let repo = world.init_repo("review-project", "keep.txt", "workspace data\n", true);
    let (id, stage) = launch(&world, "reporter", Some(&repo));
    let workspace = PathBuf::from(world.row("reporter")["cwd"].as_str().unwrap());
    assert_ne!(workspace, repo);
    let inputs = stage.join(KEY);
    fs::create_dir(&inputs).unwrap();
    fs::write(
        inputs.join("index.html"),
        r#"<link rel="stylesheet" href="old.css"><h1>First rollout</h1>"#,
    )
    .unwrap();
    fs::write(inputs.join("old.css"), "h1 { color: green; }").unwrap();
    fs::write(inputs.join("private.html"), "Unlisted scratch notes").unwrap();
    assert!(
        world
            .client()
            .request(
                "artifacts.publish",
                publication(KEY, "Rollout draft", &["index.html", "old.css"]),
            )
            .is_err(),
        "owner cannot publish as an agent"
    );
    let first = publish(
        &world,
        &id,
        KEY,
        "Rollout draft",
        &["index.html", "old.css"],
    );
    assert_eq!(first["created"], true);
    assert_eq!(first["receipt"]["creator"], id);
    let review = shelf.path(first["receipt"]["url"].as_str().unwrap());
    let payload = review.replacen("/r/", "/b/", 1);
    assert_ne!(payload, review, "expected a review route");

    let owner = list(&world, None);
    assert_eq!(owner["receipts"], json!([first["receipt"]]));
    let catalog = shelf.path(owner["catalog_url"].as_str().unwrap());
    let catalog_page = shelf.get(catalog, 200);
    assert!(catalog_page.contains("Rollout draft") && catalog_page.contains(review));
    shelf.get("/", 404);
    let page = shelf.get(review, 200);
    assert!(page.contains(&format!("{payload}index.html")), "{page}");
    assert!(
        shelf
            .get(&format!("{payload}index.html"), 200)
            .contains("First rollout")
    );
    assert!(
        shelf
            .get(&format!("{payload}old.css"), 200)
            .contains("green")
    );
    shelf.get(&format!("{payload}private.html"), 404);

    // Same logical key, different entry and explicit file set. The old CSS
    // remains in the stage but is no longer part of the served revision.
    fs::write(inputs.join("final.html"), "<h1>Reviewed rollout</h1>").unwrap();
    let updated = publish(&world, &id, KEY, "Rollout reviewed", &["final.html"]);
    assert_eq!(updated["created"], false);
    assert_eq!(updated["receipt"]["url"], first["receipt"]["url"]);
    assert_eq!(updated["receipt"]["entry"], "final.html");
    assert!(
        shelf
            .get(review, 200)
            .contains(&format!("{payload}final.html"))
    );
    assert!(
        shelf
            .get(&format!("{payload}final.html"), 200)
            .contains("Reviewed rollout")
    );
    shelf.get(&format!("{payload}old.css"), 404);

    // A missing declared input is an ordinary publish error. Even with a
    // changed staged entry, it can't replace the last successful revision.
    fs::write(inputs.join("final.html"), "<h1>Uncommitted edit</h1>").unwrap();
    assert!(
        world
            .agent_client(&id)
            .request(
                "artifacts.publish",
                publication(KEY, "Uncommitted title", &["final.html", "missing.css"]),
            )
            .is_err(),
        "publish with a missing declared file succeeded"
    );
    assert_eq!(
        list(&world, Some(&id))["receipts"],
        json!([updated["receipt"]])
    );
    assert!(
        shelf
            .get(&format!("{payload}final.html"), 200)
            .contains("Reviewed rollout")
    );
    assert!(shelf.get(catalog, 200).contains("Rollout reviewed"));
    review_in_terminal(&world);

    // The primary director cannot be reaped, but the owner can revoke its link.
    let director = world.row("director");
    let director_id = director["id"].as_str().unwrap();
    let director_stage = world
        .path("home/data/demi/artifacts/v1/stage")
        .join(director_id);
    write_markdown(&director_stage, KEY, "# Director notes\n");
    let first_director = publish(&world, director_id, KEY, "Director notes", &["notes.md"]);
    let first_director_url = shelf.path(first_director["receipt"]["url"].as_str().unwrap());
    unpublish(&world, director_id, KEY);
    shelf.get(first_director_url, 404);
    let second_director = publish(&world, director_id, KEY, "Director notes", &["notes.md"]);
    assert_eq!(second_director["created"], true);
    assert_ne!(
        second_director["receipt"]["url"],
        first_director["receipt"]["url"]
    );
    unpublish(&world, director_id, KEY);

    // A second creator can use the same key without seeing the first
    // creator's receipt or the private owner catalog.
    let (other_id, other_stage) = launch(&world, "other-reporter", None);
    write_markdown(&other_stage, KEY, "# Other rollout\n");
    let other = publish(&world, &other_id, KEY, "Other rollout", &["notes.md"]);
    let other_review = shelf.path(other["receipt"]["url"].as_str().unwrap());
    assert_ne!(other_review, review);
    let other_list = world
        .agent_client(&other_id)
        .ok("artifacts.list", json!({}));
    assert!(other_list["catalog_url"].is_null());
    assert_eq!(other_list["receipts"], json!([other["receipt"]]));
    let mut foreign = world.agent_client(&other_id);
    assert!(
        foreign
            .request("artifacts.list", json!({"creator": id}))
            .is_err()
    );
    assert!(
        foreign
            .request("artifacts.remove", json!({"creator": id, "key": KEY}))
            .is_err()
    );
    drop(foreign);
    shelf.get(review, 200);

    assert!(
        !world
            .demi(&["agent", "remove", "reporter"])
            .status
            .success(),
        "reap must refuse a live writer"
    );
    shelf.get(review, 200);
    world.check_script_exit("reporter");
    assert_eq!(world.row("reporter")["lifecycle"]["state"], "parked");
    shelf.get(review, 200);
    world.ok(&["agent", "remove", "reporter", "--keep-workspace"]);
    assert_eq!(
        fs::read_to_string(workspace.join("keep.txt")).unwrap(),
        "workspace data\n"
    );
    shelf.get(review, 404);
    shelf.get(&format!("{payload}final.html"), 404);
    shelf.get(other_review, 200);
    assert!(!stage.exists(), "reap must reclaim the creator's stage");
    assert_eq!(list(&world, None)["receipts"], json!([other["receipt"]]));

    // Both explicit removal and creator reaping must work with no HTTP
    // viewer. Use two keys so each cleanup path has a live row to delete.
    let cleanup_key = "delete-on-reap";
    write_markdown(&other_stage, cleanup_key, "# Reap me\n");
    let cleanup = publish(&world, &other_id, cleanup_key, "Reap me", &["notes.md"]);
    let cleanup_review = shelf.path(cleanup["receipt"]["url"].as_str().unwrap());
    world.check_script_exit("other-reporter");

    // An invalid explicit host doesn't fall back to the otherwise free
    // loopback port, and existing receipts remain visible without URLs.
    world.config(format!(
        "[artifacts]\nport = {}\nhost = \"http://workbox.home\"\n",
        shelf.0.port()
    ));
    world.restart();
    let unavailable = list(&world, None);
    assert_eq!(unavailable["status"], "unavailable");
    assert!(unavailable["catalog_url"].is_null());
    let receipts = unavailable["receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 2);
    assert!(receipts.iter().all(|receipt| receipt["url"].is_null()));
    assert!(TcpStream::connect_timeout(&shelf.0.into(), Duration::from_secs(1)).is_err());

    world.config("");
    world.restart();
    let disabled = list(&world, None);
    assert_eq!(disabled["status"], "off");
    assert!(disabled["catalog_url"].is_null());
    assert!(
        disabled["receipts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|receipt| receipt["url"].is_null())
    );
    assert!(
        TcpStream::connect_timeout(&shelf.0.into(), Duration::from_secs(1)).is_err(),
        "disabled viewer is still listening"
    );
    unpublish(&world, &other_id, KEY);
    world.ok(&["agent", "remove", "other-reporter"]);
    assert!(
        !other_stage.exists(),
        "disabled reap must reclaim the creator's stage"
    );

    shelf.config(&world);
    world.restart();
    let reopened = list(&world, None);
    assert_eq!(reopened["status"], "ready", "{}", world.daemon_logs());
    assert_eq!(reopened["receipts"], json!([]));
    shelf.get(other_review, 404);
    shelf.get(cleanup_review, 404);
    world.stop_daemon();
}

#[test]
fn a_busy_viewer_port_does_not_block_demi() {
    let mut world = World::socket_only();
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = occupied.local_addr().unwrap().port();
    world.config(format!("[artifacts]\nport = {port}\n"));
    world.start_daemon(&[]);
    let result = list(&world, None);
    assert_eq!(result["status"], "unavailable");
    assert!(result["catalog_url"].is_null());
    world.expect_prompt("Keep dispatching", "Done");
    world.ok(&[
        "agent",
        "dispatch",
        "--name",
        "still-works",
        "Keep dispatching",
    ]);
    world.idle("still-works");
    world.check_script_exit("still-works");
    world.stop_daemon();
    drop(occupied);
}
