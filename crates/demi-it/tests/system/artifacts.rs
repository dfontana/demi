//! Owner artifact review through the built CLI, temp daemon and scripted Pi.
//! The only TCP requests go to the temporary loopback viewer.

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[path = "../artifact-browser/mod.rs"]
mod artifact_browser;

mod policy;
pub(crate) mod review;

use serde_json::{Value, json};

use crate::daemon::push_cases;
use crate::{common, pty};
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

pub(super) fn publish(world: &World, id: &str, key: &str, title: &str, files: &[&str]) -> Value {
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

pub(super) fn list(world: &World, creator: Option<&str>) -> Value {
    let mut args = vec!["data", "artifacts", "ls", "--json"];
    if let Some(id) = creator {
        args.extend(["--creator", id]);
    }
    serde_json::from_str(&world.ok(&args)).unwrap()
}

pub(super) struct Shelf(SocketAddrV4);

impl Shelf {
    pub(super) fn ephemeral() -> Self {
        // Config requires a nonzero port. Release the OS reservation before
        // daemon startup; callers also assert viewer readiness after bind.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        match listener.local_addr().unwrap() {
            std::net::SocketAddr::V4(addr) => Self(addr),
            std::net::SocketAddr::V6(_) => unreachable!("IPv4 bind"),
        }
    }

    pub(super) fn config(&self, world: &World) {
        world.config(format!("[artifacts]\nport = {}\n", self.0.port()));
    }

    pub(super) fn path<'a>(&self, url: &'a str) -> &'a str {
        let path = url.strip_prefix(&format!("http://{}", self.0)).unwrap();
        assert!(path.starts_with('/'), "expected a loopback viewer URL");
        path
    }

    pub(super) fn get(&self, path: &str, status: u16) -> String {
        let (_, body) = self.request("GET", path, status);
        String::from_utf8(body).unwrap_or_else(|_| panic!("invalid UTF-8 from loopback viewer"))
    }

    pub(super) fn post_json(&self, path: &str, status: u16, body: &Value) -> Vec<u8> {
        self.exchange("POST", path, status, Some(&body.to_string()), None)
            .1
    }

    pub(super) fn post_feedback(
        &self,
        path: &str,
        status: u16,
        body: &Value,
        header: (&str, &str),
    ) -> Vec<u8> {
        self.exchange("POST", path, status, Some(&body.to_string()), Some(header))
            .1
    }

    fn request(&self, method: &str, path: &str, status: u16) -> (String, Vec<u8>) {
        self.exchange(method, path, status, None, None)
    }

    fn exchange(
        &self,
        method: &str,
        path: &str,
        status: u16,
        json_body: Option<&str>,
        extra_header: Option<(&str, &str)>,
    ) -> (String, Vec<u8>) {
        let deadline = Duration::from_secs(5);
        let mut stream = TcpStream::connect_timeout(&self.0.into(), deadline).unwrap();
        stream.set_read_timeout(Some(deadline)).unwrap();
        stream.set_write_timeout(Some(deadline)).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
            self.0
        )
        .unwrap();
        if let Some((name, value)) = extra_header {
            write!(stream, "{name}: {value}\r\n").unwrap();
        }
        if let Some(body) = json_body {
            write!(
                stream,
                "Origin: http://{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                self.0,
                body.len()
            )
            .unwrap();
        } else {
            stream.write_all(b"\r\n").unwrap();
        }
        let mut response = Vec::new();
        stream.read_to_end(&mut response).unwrap();
        let boundary = response
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .expect("HTTP response");
        let body = response.split_off(boundary + 4);
        response.truncate(boundary);
        let head = String::from_utf8(response)
            .unwrap_or_else(|_| panic!("invalid UTF-8 in loopback viewer headers"));
        // Paths, Location headers, and page bodies may contain live review URLs.
        let route = match path.split('/').nth(1) {
            Some("r") => "review",
            Some("b") => "asset",
            Some("a") => "annotation alias",
            Some("v") => "annotation content",
            Some("feedback") => "feedback",
            _ => "other",
        };
        assert_eq!(
            head.split_whitespace()
                .nth(1)
                .expect("HTTP status")
                .parse::<u16>()
                .expect("numeric HTTP status"),
            status,
            "{method} {route} in loopback viewer"
        );
        (head, body)
    }
}

fn write_markdown(stage: &Path, key: &str, body: &str) {
    let inputs = stage.join(key);
    fs::create_dir(&inputs).unwrap();
    fs::write(inputs.join("notes.md"), body).unwrap();
}

pub(super) fn open_unrooted_desk_chat(terminal: &mut TuiPty, name: &str) {
    terminal.wait_for("director General with current idle telemetry", WAIT, |t| {
        t.shown("General")
            && t.shown("To director  ")
            && t.current_chat_telemetry()
                .is_some_and(|row| row.contains("· idle"))
    });
    terminal.send(b" ");
    terminal.wait_for("leader advertises Project Desk", WAIT, |t| {
        t.shown("Space · Leader") && t.shown("w  Project desk")
    });
    terminal.send(b"w");
    terminal.wait_for("Project Desk queues its initial reads", WAIT, |t| {
        t.shown("Project desk") && t.shown("Esc back") && t.shown("› General")
    });
    // The first topics and Updates replies invalidate painted Desk hits even
    // when both lists are empty. Topics run before Updates on the same lane.
    // Witness a completed Updates read before trying a single real click.
    terminal.send(pty::ESC);
    terminal.wait_for("back at director General", WAIT, |t| {
        !t.shown("Project desk") && t.shown("To director  ")
    });
    terminal.send(b" u");
    terminal.wait_for("empty Updates read completed in this TUI", WAIT, |t| {
        t.screen_rows().iter().any(|row| {
            row.trim()
                .split_once("  ")
                .is_some_and(|(title, action)| title == "Updates" && action.trim() == "Esc back")
        }) && t.shown("No new reports.")
    });
    terminal.send(pty::ESC);
    terminal.wait_for("Updates closed without changing recipient", WAIT, |t| {
        !t.shown("No new reports.") && t.shown("To director  ")
    });
    terminal.send(b" w");
    let desk_row = |t: &TuiPty, marker: char| {
        let prefix = format!("{marker} {name}  ");
        t.screen_rows()
            .iter()
            .position(|row| row.starts_with(&prefix))
    };
    terminal.wait_for("named unrooted chat on Project Desk", WAIT, |t| {
        t.shown("Project desk") && t.shown("› General") && desk_row(t, ' ').is_some()
    });
    let row = desk_row(terminal, ' ').expect("painted unrooted Desk row") + 1;
    // The name starts after the selection marker and its spacer.
    terminal.send(format!("\x1b[<0;3;{row}M\x1b[<0;3;{row}m").as_bytes());
    terminal.wait_for(
        "clicked row highlighted without changing recipient",
        WAIT,
        |t| desk_row(t, '›').is_some() && t.shown("director ▾   Project desk ▾"),
    );
    terminal.send(b"\r");
    terminal.wait_for("exact addressed chat after Desk selection", WAIT, |t| {
        t.shown(&format!("To {name}  "))
    });
}

pub(super) fn selected_receipt_shown(terminal: &TuiPty, receipt: &Value) -> bool {
    terminal.shown(&format!(
        "Selected · {}",
        receipt["title"].as_str().unwrap()
    )) && terminal.shown(&format!(
        "Creator ID: {}",
        receipt["creator"].as_str().unwrap()
    )) && terminal.shown(&format!("Key: {}", receipt["key"].as_str().unwrap()))
        && terminal.shown(&format!(
            "Revision time (Unix ms): {}",
            receipt["updated_at_ms"]
        ))
}

fn review_in_terminal(world: &World, receipt: &Value) {
    let mut terminal = TuiPty::spawn(world, 28, 120, &[("TERM", "xterm-256color")]);
    open_unrooted_desk_chat(&mut terminal, "reporter");
    terminal.send(b" pa");
    terminal.wait_for("selected creator's current receipt", WAIT, |t| {
        t.shown("Artifacts · reporter")
            && t.shown(&format!(
                "Root ID: {}",
                receipt["creator"].as_str().unwrap()
            ))
            && t.shown("Rollout reviewed  [rollout]")
            && selected_receipt_shown(t, receipt)
    });
    // Prove the exact rendered receipt and fetch its URL separately without
    // opening a desktop application or changing the clipboard.
    assert!(terminal.shown("1/1 · URL ready"));
    assert!(terminal.shown("Enter open on host") && terminal.shown("y copy URL"));
    terminal.quit();
}

#[test]
fn submitted_review_reaches_the_creator_once_as_a_follow_up() {
    let mut world = World::socket_only();
    record_stage_on_launch(&mut world);
    let shelf = Shelf::ephemeral();
    shelf.config(&world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let id = common::ensure_director(&mut owner);
    let stage = PathBuf::from(fs::read_to_string(world.path(&format!("home/stage-{id}"))).unwrap());
    write_markdown(&stage, KEY, "Ship today.\n");
    let first = publish(&world, &id, KEY, "Rollout draft", &["notes.md"]);
    let link = shelf.path(first["receipt"]["url"].as_str().unwrap());
    let endpoint = format!("{}1", link.replacen("/r/", "/feedback/", 1));
    let payload = json!({"notes":[{
        "number":1, "request":"Name the approver.",
        "anchor":{"page":"notes.md","edition":"1","node":1,"kind":"paragraph",
            "label":"Paragraph 1","quote":"Ship today.","source":"outline"}
    }]});
    let input = format!("Review comments for rollout, edition 1.\n{payload}");
    let scripted =
        review::ScriptedRevision::expect(&world, "director", &input, "Read the comments.");
    let submit = |batch: &Value, status| shelf.post_json(&endpoint, status, batch);
    let receipt: Value = serde_json::from_slice(&submit(&payload, 200)).unwrap();
    assert_eq!(receipt["status"], "accepted");
    assert!(receipt["receipt"].as_str().is_some_and(|s| !s.is_empty()));
    scripted.start(&world, &mut owner, &id);
    // The scripted peer has no second prompt. Retrying a lost response
    // must return the original receipt without starting another turn.
    let retry: Value = serde_json::from_slice(&submit(&payload, 200)).unwrap();
    assert_eq!(retry, receipt);
    fs::write(stage.join(KEY).join("notes.md"), "Revised.\n").unwrap();
    assert!(
        world
            .agent_client(&id)
            .request(
                "artifacts.publish",
                scripted.params(KEY, "Rollout draft", &["notes.md"])
            )
            .is_err(),
        "comments-only input never authorizes a changed publication, even inside a marked execution"
    );
    assert!(shelf.get(link, 200).contains("Ship today."));
    scripted.finish();
    owner.idle(&id);
    review::request_and_revise(
        &world,
        &shelf,
        &first["receipt"],
        "Ship today.",
        "Rollout draft",
        &["notes.md"],
    );
    let mut stale = payload;
    stale["notes"][0]["request"] = json!("Another change.");
    submit(&stale, 409);
    let log = fs::read_to_string(world.agent_dir(&id).join("events.1.log")).unwrap();
    let reviews = log.lines().filter(|line| {
        let mut fields = line.splitn(4, '\t');
        fields.nth(1) == Some("i")
            && fields.nth(1).is_some_and(|frame| {
                let value: Value = serde_json::from_str(frame).unwrap();
                value["type"] == "prompt" && value["message"] == input
            })
    });
    assert_eq!(reviews.count(), 1);
}

#[test]
fn owner_reviews_the_current_artifact_until_its_creator_is_removed() {
    let mut world = World::socket_only();
    record_stage_on_launch(&mut world);
    let shelf = Shelf::ephemeral();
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
        r#"<link rel="stylesheet" href="old.css"><h1>First rollout</h1><p><a href="siblings.html">Sibling</a></p><script>alert('author JS')</script>"#,
    )
    .unwrap();
    fs::write(inputs.join("old.css"), "h1 { color: green; }").unwrap();
    fs::write(inputs.join("private.html"), "Unlisted scratch notes").unwrap();
    fs::write(inputs.join("siblings.html"), "<h1>Passive sibling</h1>").unwrap();
    let first_files = ["index.html", "old.css", "siblings.html"];
    assert!(
        world
            .client()
            .request(
                "artifacts.publish",
                publication(KEY, "Rollout draft", &first_files),
            )
            .is_err(),
        "owner cannot publish as an agent"
    );
    let first = publish(&world, &id, KEY, "Rollout draft", &first_files);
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
    let (shell_headers, shell_bytes) = shelf.request("GET", review, 200);
    let shell = String::from_utf8(shell_bytes).unwrap();
    assert!(shell.contains(&format!("{payload}index.html")), "{shell}");
    assert!(shell.contains("review-data") && shell.contains("First rollout"));
    assert!(shell.contains("id=\"read-frame\""));
    assert!(shell_headers.contains("content-security-policy:"));
    assert!(shell_headers.contains("frame-ancestors 'none'"));
    assert!(
        shell_headers.contains("connect-src 'none'")
            || shell_headers.contains("default-src 'none'")
    );
    assert!(shell_headers.contains("cache-control: no-store"));

    let annotation = review.replacen("/r/", "/a/", 1);
    let rendition = review.replacen("/r/", "/v/", 1);
    for method in ["GET", "HEAD"] {
        let (head, body) = shelf.request(method, &annotation, 307);
        assert!(
            head.lines()
                .any(|line| line == format!("location: {review}"))
        );
        assert!(
            body.is_empty(),
            "compatibility alias must not serve a shell"
        );
    }
    shelf.get("/a/not-a-capability/", 404);
    let passive = shelf.get(&format!("{payload}index.html"), 200);
    assert!(passive.contains("First rollout"));
    assert!(passive.contains(r#"href="siblings.html""#));
    assert!(!passive.contains("<script"));
    assert!(
        shelf
            .get(&format!("{payload}old.css"), 200)
            .contains("green")
    );
    shelf.get(&format!("{payload}private.html"), 404);
    shelf.get(&format!("{payload}siblings.html"), 200);

    let frame_path = format!("{rendition}1/index.html");
    let (headers, body) = shelf.request("GET", &frame_path, 200);
    assert!(headers.contains("content-security-policy:"));
    assert!(headers.contains("sandbox allow-scripts"));
    assert!(!headers.contains("allow-same-origin"));
    assert!(headers.contains("script-src 'sha256-"));
    let (head, empty) = shelf.request("HEAD", &frame_path, 200);
    assert!(empty.is_empty());
    assert!(
        head.lines()
            .any(|line| line == format!("content-length: {}", body.len()))
    );
    let frame = String::from_utf8(body).unwrap();
    assert!(frame.contains("First rollout") && frame.contains("data-demi-node="));
    assert!(!frame.contains("author JS") && !frame.contains(r#"href="siblings.html""#));
    assert!(
        shelf
            .get(&format!("{rendition}1/old.css"), 200)
            .contains("green")
    );
    for path in [
        "1/siblings.html",
        "1/private.html",
        "0/index.html",
        "01/index.html",
        "2/index.html",
    ] {
        shelf.get(&format!("{rendition}{path}"), 404);
    }
    shelf.request("POST", review, 405);
    shelf.request("POST", &annotation, 405);
    shelf.request("POST", &frame_path, 405);

    // Same logical key, different entry and explicit file set. The old CSS
    // remains in the stage but is no longer part of the served revision.
    fs::write(inputs.join("final.html"), "<h1>Reviewed rollout</h1>").unwrap();
    let updated = review::request_and_revise(
        &world,
        &shelf,
        &first["receipt"],
        "First rollout",
        "Rollout reviewed",
        &["final.html"],
    );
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
    shelf.get(&frame_path, 404);
    shelf.get(&format!("{rendition}1/old.css"), 404);
    assert!(shelf.get(review, 200).contains("Reviewed rollout"));
    shelf.get(&annotation, 307);
    let current_frame = format!("{rendition}2/final.html");
    assert!(shelf.get(&current_frame, 200).contains("Reviewed rollout"));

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
    review_in_terminal(&world, &updated["receipt"]);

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
    shelf.get(&annotation, 404);
    shelf.get(&current_frame, 404);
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

fn artifact_ntfy_config(shelf: &Shelf, server_url: &str, artifact_links: Option<bool>) -> String {
    let opt_in = artifact_links
        .map(|enabled| format!("artifact_links = {enabled}\n"))
        .unwrap_or_default();
    format!(
        "[artifacts]\nport = {}\n\n[notify.ntfy]\nserver_url = '{server_url}'\ntopic = 'artifact-review'\n{opt_in}",
        shelf.0.port()
    )
}

pub(super) fn stage_file(
    world: &World,
    id: &str,
    key: &str,
    name: &str,
    contents: &str,
) -> PathBuf {
    let stage = world
        .path("home/data/demi/artifacts/v1/stage")
        .join(id)
        .join(key);
    fs::create_dir_all(&stage).unwrap();
    fs::write(stage.join(name), contents).unwrap();
    stage.join(name)
}

fn quiet_artifact_pushes(world: &World, ntfy: &push_cases::LoopbackNtfy) {
    push_cases::through_settle(world);
    ntfy.assert_quiet();
}

fn assert_click_post(post: &push_cases::HttpAlert, url: &str) {
    assert_eq!(post.method, "POST");
    assert_eq!(post.path, "/prefix/artifact-review");
    assert_eq!(post.body, "Tap to open the review in your browser.");
    for (header, expected) in [
        ("Click", url),
        ("Title", "Artifact published"),
        ("Tags", "page_facing_up"),
        ("Priority", "3"),
        ("Content-Type", "text/plain; charset=utf-8"),
    ] {
        let values: Vec<_> = post.values(header).collect();
        assert_eq!(values, [expected], "{header} headers: {:?}", post.headers);
    }
    assert_eq!(
        post.values("Actions").count(),
        0,
        "ntfy actions are unsupported"
    );
}

fn publish_in_background(
    world: &World,
    id: &str,
    params: Value,
) -> (
    std::sync::mpsc::Receiver<Result<Value, Value>>,
    std::thread::JoinHandle<()>,
) {
    let mut bridge = world.agent_client(id);
    let (sent, received) = std::sync::mpsc::channel();
    let task = std::thread::spawn(move || {
        sent.send(bridge.request("artifacts.publish", params))
            .unwrap();
    });
    (received, task)
}

#[test]
fn artifact_click_notice_is_opt_in_when_ntfy_is_configured() {
    let mut world = push_cases::ntfy_world();
    let shelf = Shelf::ephemeral();
    world.config(artifact_ntfy_config(
        &shelf,
        "http://127.0.0.1:1/prefix/",
        None,
    ));
    world.start_daemon_with_entry("__daemon-checks", &[]);
    let mut owner = world.client();
    let id = common::ensure_director(&mut owner);
    stage_file(
        &world,
        &id,
        KEY,
        "index.html",
        "<h1>private default-off artifact</h1>",
    );

    let published = publish(&world, &id, KEY, "Default-off review", &["index.html"]);
    assert_eq!(published["created"], true);
    push_cases::through_settle(&world);
    assert_eq!(
        fs::read_to_string(world.path("curl.log")).unwrap_or_default(),
        "",
        "artifact links default off even when ordinary ntfy is configured"
    );
    world.stop_daemon();
}

#[test]
fn artifact_click_notices_follow_only_committed_bridge_publications_without_waiting() {
    let ntfy = push_cases::LoopbackNtfy::bind();
    let mut world = push_cases::ntfy_world();
    if !push_cases::use_real_curl_for_loopback(&world) {
        eprintln!("skipping: needs curl on PATH");
        return;
    }
    let shelf = Shelf::ephemeral();
    let ntfy_url = format!("http://{}/prefix/", ntfy.address);
    world.config(artifact_ntfy_config(&shelf, &ntfy_url, Some(true)));
    world.start_daemon_with_entry("__daemon-checks", &[]);
    let mut owner = world.client();
    let id = common::ensure_director(&mut owner);
    let stage_file = stage_file(
        &world,
        &id,
        KEY,
        "index.html",
        "<h1>private artifact marker one</h1>",
    );
    let mut bridge = world.agent_client(&id);

    // Only an authenticated creator bridge can publish. Unsupported action
    // input and a failed stage validation must not produce phone notices.
    assert!(
        owner
            .request(
                "artifacts.publish",
                publication(KEY, "Denied", &["index.html"])
            )
            .is_err(),
        "owner client published in place of the authenticated bridge"
    );
    let mut unsupported = publication(KEY, "Unsupported action", &["index.html"]);
    unsupported["actions"] = json!(["open", "share"]);
    assert!(
        bridge.request("artifacts.publish", unsupported).is_err(),
        "unsupported action input was accepted"
    );
    assert!(
        bridge
            .request(
                "artifacts.publish",
                publication(KEY, "Missing stage input", &["missing.html"]),
            )
            .is_err(),
        "publish with a missing staged input succeeded"
    );

    // The valid staged file reaches the store, where an invalid title is
    // rejected. The explicit valid retry below is the only publication to notify.
    assert!(
        bridge
            .request("artifacts.publish", publication(KEY, "", &["index.html"]))
            .is_err(),
        "store accepted an empty publication title"
    );
    quiet_artifact_pushes(&world, &ntfy);

    let private_draft = "private owner draft marker";
    let mut terminal = TuiPty::spawn(&world, 28, 110, &[("TERM", "xterm-256color")]);
    terminal.wait_for("primary director General", WAIT, |t| {
        t.shown("General") && t.shown("To director  ")
    });
    terminal.key(format!("i{private_draft}").as_bytes());
    terminal.wait_for("live owner draft before artifact publication", WAIT, |t| {
        t.inserting(private_draft)
    });

    // The server holds the first response open until after the bridge RPC has
    // returned, proving notification delivery does not gate publication.
    let (result_rx, task) = publish_in_background(
        &world,
        &id,
        publication(KEY, "Private publication title", &["index.html"]),
    );
    let first_post = ntfy.next_held();
    let first_url = first_post.values("Click").next().unwrap().to_owned();
    assert_click_post(&first_post, &first_url);
    let first = result_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("artifact.publish waited for the ntfy endpoint")
        .unwrap();
    task.join().unwrap();
    assert_eq!(first["created"], true);
    assert_eq!(first["receipt"]["url"], first_url);
    first_post.respond(200);
    quiet_artifact_pushes(&world, &ntfy);

    let shell = shelf.get(shelf.path(&first_url), 200);
    assert!(shell.contains("private artifact marker one"), "{shell}");
    let private_values = [
        "Private publication title",
        "private artifact marker one",
        "private owner draft marker",
        KEY,
        id.as_str(),
        stage_file.parent().unwrap().to_str().unwrap(),
    ];
    let wire = format!(
        "{:?}\n{}\n{}",
        first_post.headers, first_post.path, first_post.body
    );
    for value in private_values {
        assert!(
            !wire.contains(value),
            "private artifact data leaked: {value}"
        );
    }

    // An unchanged call is a no-op, and an unrequested changed call is refused.
    let duplicate = publish(
        &world,
        &id,
        KEY,
        "Private publication title",
        &["index.html"],
    );
    assert_eq!(duplicate["unchanged"], true);
    assert_eq!(duplicate["receipt"], first["receipt"]);
    fs::write(&stage_file, "<h1>private artifact marker two</h1>").unwrap();
    let params = publication(KEY, "Private replacement title", &["index.html"]);
    assert!(
        world
            .agent_client(&id)
            .request("artifacts.publish", params)
            .is_err()
    );
    quiet_artifact_pushes(&world, &ntfy);

    // A requested replacement keeps the same URL and sends exactly one notice.
    let mut revision_owner = world.client();
    let current = review::edition_receipt(&mut review::tui_client(&world).0, &first["receipt"]);
    let request = review::RevisionRequest::on_first_node(
        &current,
        "private artifact marker one",
        "Revise the synthetic review.",
    );
    let scripted =
        review::ScriptedRevision::expect(&world, "director", &request.input(), "Revision ready.");
    request.submit(&shelf);
    scripted.start(&world, &mut revision_owner, &id);
    let (result_rx, task) = publish_in_background(
        &world,
        &id,
        scripted.params(KEY, "Private replacement title", &["index.html"]),
    );
    let replacement_post = ntfy.next_held();
    let replacement_url = replacement_post.values("Click").next().unwrap().to_owned();
    assert_click_post(&replacement_post, &replacement_url);
    let replacement = result_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("replacement publication waited for the ntfy endpoint")
        .unwrap();
    task.join().unwrap();
    assert_eq!(replacement["created"], false);
    assert_eq!(replacement["receipt"]["url"], first_url);
    assert_eq!(replacement_url, first_url);
    // A failing, held HTTP endpoint remains best effort and cannot undo the
    // committed replacement or trigger a replay.
    replacement_post.respond(503);
    quiet_artifact_pushes(&world, &ntfy);
    let log = world.daemon_logs();
    assert!(log.contains("ntfy push failed") && !log.contains(&first_url));
    assert_eq!(
        list(&world, Some(&id))["receipts"],
        json!([replacement["receipt"]])
    );
    assert!(
        shelf
            .get(shelf.path(&first_url), 200)
            .contains("private artifact marker two")
    );
    assert!(terminal.inserting(private_draft));
    scripted.finish();
    revision_owner.idle(&id);
    terminal.quit();
    world.stop_daemon();
}

#[test]
#[ignore = "requires an explicit path to a locally cached headless Chromium"]
fn annotation_browser_journey() {
    artifact_browser::journey();
}

#[test]
#[ignore = "requires an explicit path to a locally cached headless Chromium"]
fn annotation_markdown_large_manifest_browser_journey() {
    artifact_browser::markdown_journey();
}

#[test]
#[ignore = "requires an explicit path to a locally cached headless Chromium"]
fn annotation_reload_browser_journey() {
    artifact_browser::reload_journey();
}

#[test]
#[ignore = "requires an explicit path to a locally cached headless Chromium"]
fn annotation_feedback_browser_journey() {
    artifact_browser::feedback_journey();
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
