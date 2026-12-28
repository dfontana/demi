//! Owner artifact scopes and unpublish through the shipping CLI, daemon and PTY.
//! Only disposable fake Pi peers and the World's loopback viewer are used.

use std::time::Duration;

use demi_protocol::daemon::{NoEffect, RpcError};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use crate::artifacts::{Shelf, list, open_unrooted_desk_chat, publish, review, stage_file};
use crate::common::{Client, WAIT, World, ensure_director, pi_text_exchange, wait};
use crate::pty::{ESC, TuiPty};

mod opener;

const KEY: &str = "digest";
const ENTRY: &str = "report.md";
const PEER: &str = "Studio";
const PRIMARY: &str = "director";
const PROJECT: &str = "Atlas";
const WORKER: &str = "Elm";
const NESTED: &str = "Twig";
const STANDALONE: &str = "Solo";
const GENERAL_DRAFT: &str = "Unsent General note";
const WORKER_DRAFT: &str = "Unsent worker note";
const TOPIC_DRAFT: &str = "Unsent topic note";
const REVIEW: &str = "Unpublish artifact?";
const PRESS_ENTER: &[u8] = b"\x1b[13;1:1u\x1b[13;1:3u";
const REPEAT_ENTER: &[u8] = b"\x1b[13;1:2u\x1b[13;1:3u";

struct Fixture {
    world: World,
    shelf: Shelf,
    primary: String,
    peer: String,
}

impl Fixture {
    fn new() -> Self {
        let mut world = World::socket_only();
        let shelf = Shelf::ephemeral();
        shelf.config(&world);
        world.start_daemon(&[]);
        let mut owner = world.client();
        let primary = ensure_director(&mut owner);
        let peer = owner.id("director.create", json!({"name": PEER}));
        world.idle(PRIMARY);
        world.idle(PEER);
        Self {
            world,
            shelf,
            primary,
            peer,
        }
    }

    fn worker(&self, name: &str, parent: Option<&str>) -> String {
        let mut caller = parent.map_or_else(|| self.world.client(), |p| self.world.agent_client(p));
        let id = caller.id(
            "agents.spawn",
            json!({"role":"worker", "name": name, "cwd": self.world.path("work")}),
        );
        assert_eq!(self.world.idle(name)["parentId"].as_str(), parent);
        id
    }

    fn stage(&self, creator: &str, title: &str) {
        stage_file(&self.world, creator, KEY, ENTRY, &format!("{title}\n"));
    }

    fn revise(&self, current: &Value, title: &str) -> Value {
        self.stage(current["creator"].as_str().unwrap(), title);
        review::request_and_revise(
            &self.world,
            &self.shelf,
            current,
            current["title"].as_str().unwrap(),
            title,
            &[ENTRY],
        )["receipt"]
            .clone()
    }

    fn release(&self, creator: &str, title: &str) -> Value {
        self.stage(creator, title);
        let receipt = publish(&self.world, creator, KEY, title, &[ENTRY])["receipt"].clone();
        assert_eq!(receipt["creator"], creator);
        assert_eq!(receipt["key"], KEY);
        assert_eq!(receipt["title"], title);
        receipt
    }

    // Only the lead receives the comments. The director gets the lead's
    // normal settled result, which can arrive before the test tears down.
    fn expect_lead_feedback(&self, lead: &str, turn: usize, input: &str, reply: &str) {
        self.world
            .expect_case("worker", vec![review::exchange(input, reply, "followUp")]);
        self.expect_lead_result(lead, turn, reply);
    }

    fn expect_lead_result(&self, lead: &str, turn: usize, reply: &str) {
        let result = format!(
            "<agent-result id=\"{lead}\" name=\"{PROJECT}\" turn=\"{turn}\" status=\"done\">\n{reply}\n</agent-result>"
        );
        self.world.expect_case(
            "director",
            vec![review::exchange(
                &result,
                "Result acknowledged.",
                "followUp",
            )],
        );
    }

    fn tty(&self, rows: u16, cols: u16) -> TuiPty {
        let mut tui = TuiPty::spawn(&self.world, rows, cols, &[("TERM", "xterm-256color")]);
        chat(&mut tui, PRIMARY);
        tui
    }

    fn receipts(&self, creator: &str) -> Value {
        let answer = list(&self.world, Some(creator));
        assert_eq!(answer["status"], "ready", "loopback viewer is not ready");
        answer["receipts"].clone()
    }

    fn assert_current(&self, expected: &Value) {
        let creator = expected["creator"].as_str().expect("receipt creator");
        assert!(
            self.receipts(creator) == json!([expected]),
            "{} should remain the exact current receipt for its creator",
            expected["title"]
        );
    }

    fn link_and_asset(&self, receipt: &Value, status: u16) {
        let review = self.shelf.path(receipt["url"].as_str().unwrap());
        self.shelf.get(review, status);
        let asset = format!("{}{ENTRY}", review.replacen("/r/", "/b/", 1));
        let body = self.shelf.get(&asset, status);
        if status == 200 {
            assert!(
                body.contains(receipt["title"].as_str().unwrap()),
                "live bundle should contain its fixture text"
            );
        }
    }
}

fn show(tui: &mut TuiPty, text: &str) {
    tui.wait_for(text, WAIT, |t| t.shown(text));
}

fn chat(tui: &mut TuiPty, name: &str) {
    let address = format!("To {name}");
    tui.wait_for(&address, WAIT, |t| {
        let rows = t.screen_rows();
        (rows[1].trim_end() == address || rows[1].starts_with(&format!("{address}  ")))
            && t.current_chat_telemetry().is_some()
    });
}

fn draft(tui: &mut TuiPty, text: &str) {
    tui.key(b"i");
    tui.paste(text.as_bytes());
    tui.wait_for("exact text in the unsent composer", WAIT, |t| {
        t.inserting(text)
    });
    tui.key(ESC);
}

fn selected_row(tui: &TuiPty) -> Option<String> {
    tui.screen_rows()
        .into_iter()
        .find(|row| row.trim_start_matches([' ', '│']).starts_with("› "))
}

fn highlighted(tui: &TuiPty, name: &str) -> bool {
    selected_row(tui).is_some_and(|row| row.contains(name))
}

fn step_to(tui: &mut TuiPty, direction: &[u8], name: &str) {
    // Fixture panes contain at most five rows. Witness a painted selection
    // after each move, rather than matching an unselected row or pipelining
    // Enter with navigation.
    for _ in 0..5 {
        if highlighted(tui, name) {
            return;
        }
        let previous = selected_row(tui);
        tui.send(direction);
        tui.wait_for("painted picker selection moves", WAIT, |t| {
            selected_row(t) != previous
        });
    }
    panic!("no highlighted {name}:\n{}", tui.screen());
}

fn project_menu(tui: &mut TuiPty, chooser_target: Option<&str>) {
    tui.send(b" p");
    if let Some(target) = chooser_target {
        show(tui, "Choose target for commands");
        step_to(tui, if target == "General" { b"k" } else { b"j" }, target);
        tui.send(PRESS_ENTER);
    }
    let menu = if chooser_target == Some("General") {
        "Space p · General"
    } else {
        "Space p · Project"
    };
    show(tui, menu);
}

fn open_shelf(tui: &mut TuiPty, chooser_target: Option<&str>) {
    project_menu(tui, chooser_target);
    show(tui, "a  Artifacts");
    tui.send(b"a");
}

/// Exact membership, not just a count. All creators deliberately use the
/// same key. An incorrect root or cross-director leak cannot pass this check.
fn scope(tui: &mut TuiPty, root: &str, rows: &[(&str, &str)]) {
    let root_line = format!("Root ID: {root}");
    tui.wait_for("exact artifact scope and ready receipts", WAIT, |t| {
        t.shown(&root_line)
            && t.shown(&format!("/{} · URL ready", rows.len()))
            && rows
                .iter()
                .all(|(creator, title)| t.shown(&format!("{creator} · {title}  [{KEY}]")))
    });
    let visible: Vec<String> = tui
        .screen_rows()
        .iter()
        .filter(|row| row.trim_end().ends_with(&format!("[{KEY}]")))
        .map(|row| row.trim_start_matches(['>', ' ']).trim_end().to_owned())
        .collect();
    assert_eq!(visible.len(), rows.len(), "scope:\n{}", tui.screen());
    for (creator, title) in rows {
        assert!(
            visible.contains(&format!("{creator} · {title}  [{KEY}]")),
            "missing {creator}'s {title}:\n{}",
            tui.screen()
        );
    }
}

fn general_scope(tui: &mut TuiPty, director: &str, name: &str, title: &str) {
    scope(tui, director, &[(name, title)]);
    // At narrower widths, the independent /new success notice may briefly
    // overlap the title. The scope line stays available during the notice.
    assert!(tui.shown("director only"), "{}", tui.screen());
    show(tui, "General · Artifacts");
}

/// Optional local review captures; not screenshots and no host clipboard.
/// Redact the throwaway registry IDs to keep comparisons readable.
fn frame(tui: &TuiPty, state: &str, ids: &[(&str, &str)]) {
    if std::env::var_os("DEMI_TEST_ARTIFACT_FRAMES").is_none() {
        return;
    }
    let mut body = tui.screen();
    for (id, name) in ids {
        body = body.replace(id, &format!("<{name} id>"));
    }
    eprintln!("\n--- {state} ---\n{body}");
}

fn assert_one_clipboard_write(tui: &TuiPty, receipt: &Value) {
    assert!(!tui.output_contains(b"\x1b]5522;"));
    // Include teardown in the count: no OSC 52 probe, read, or retry.
    assert_eq!(
        tui.output()
            .windows(5)
            .filter(|s| *s == b"\x1b]52;")
            .count(),
        1
    );
    let url = receipt["url"].as_str().unwrap();
    let mut payload = crate::terminal_imports::base64(url.as_bytes());
    while !payload.len().is_multiple_of(4) {
        payload.push('=');
    }
    assert!(tui.output_contains(format!("\x1b]52;c;{payload}\x07").as_bytes()));
}

#[test]
fn artifact_url_copy_over_ssh_without_5522_is_one_unconfirmed_write() {
    let f = Fixture::new();
    let project = f.worker(PROJECT, Some(&f.primary));
    f.release(&project, "Atlas review");
    let receipt = f.release(&f.primary, "General review");
    for (rows, cols, reply) in [
        (28, 54, ""),
        (24, 120, "\x1b[?5522;0$y"),
        (22, 40, "\x1b[?5522;4$y"),
    ] {
        let mut tui = TuiPty::spawn(
            &f.world,
            rows,
            cols,
            &[
                ("TERM", "xterm-256color"),
                ("SSH_CONNECTION", "192.0.2.9 49152 192.0.2.10 22"),
            ],
        );
        chat(&mut tui, PRIMARY);
        assert!(tui.output_contains(b"\x1b[?5522$p"));
        if !reply.is_empty() {
            tui.send(reply.as_bytes());
        }
        draft(&mut tui, GENERAL_DRAFT);
        open_shelf(&mut tui, Some("General"));
        general_scope(&mut tui, &f.primary, PRIMARY, "General review");
        let ids = [(f.primary.as_str(), PRIMARY)];
        frame(&tui, &format!("{cols}×{rows} · ready"), &ids);
        assert!(!tui.output_contains(b"\x1b]52;"));
        tui.send(b"y");
        if reply.is_empty() {
            show(&mut tui, "Copying…");
            assert!(!tui.output_contains(b"\x1b]52;"));
        }
        show(&mut tui, "Copy sent · unconfirmed");
        assert!(!tui.shown("Copied artifact URL"));
        frame(&tui, &format!("{cols}×{rows} · y"), &ids);
        tui.key(ESC);
        chat(&mut tui, PRIMARY);
        show(&mut tui, GENERAL_DRAFT);
        frame(&tui, &format!("{cols}×{rows} · Esc"), &ids);
        assert!(tui.quit().success());
        assert_one_clipboard_write(&tui, &receipt);
        f.assert_current(&receipt);
    }
}

#[test]
fn artifact_scope_follows_general_chooser_desk_overview_topic_and_chat_routes() {
    let f = Fixture::new();
    let lead = f.worker(PROJECT, Some(&f.primary));
    let worker = f.worker(WORKER, Some(&lead));
    let nested = f.worker(NESTED, Some(&worker));
    let solo = f.worker(STANDALONE, None);
    let ids = [
        (f.primary.as_str(), PRIMARY),
        (f.peer.as_str(), PEER),
        (lead.as_str(), PROJECT),
        (worker.as_str(), WORKER),
        (nested.as_str(), NESTED),
        (solo.as_str(), STANDALONE),
    ];
    for (id, name) in ids {
        f.release(id, &format!("{name} review"));
    }
    let project = [
        (PROJECT, "Atlas review"),
        (WORKER, "Elm review"),
        (NESTED, "Twig review"),
    ];
    let mut tui = f.tty(24, 120);
    draft(&mut tui, GENERAL_DRAFT);
    open_shelf(&mut tui, Some(PROJECT));
    scope(&mut tui, &lead, &project);
    frame(
        &tui,
        "120×24 · Atlas via command chooser (3 creators / one key)",
        &ids,
    );
    tui.key(ESC);
    chat(&mut tui, PRIMARY);
    show(&mut tui, GENERAL_DRAFT);

    tui.send(b" w");
    show(&mut tui, "› General");
    step_to(&mut tui, b"j", PROJECT);
    open_shelf(&mut tui, None);
    scope(&mut tui, &lead, &project);
    tui.key(ESC);
    assert!(highlighted(&tui, PROJECT), "{}", tui.screen());
    tui.send(b"\r");
    show(&mut tui, "Atlas / Overview");
    open_shelf(&mut tui, None);
    scope(&mut tui, &lead, &project);
    tui.key(ESC);
    show(&mut tui, "Atlas / Overview");

    // A project discussion has the director as recipient but must not read
    // General's artifacts. Visiting the shelf is not submitting the topic.
    project_menu(&mut tui, None);
    show(&mut tui, "n  Discuss with director");
    tui.send(b"n");
    show(&mut tui, "Topic · Untitled discussion");
    tui.paste(TOPIC_DRAFT.as_bytes());
    tui.wait_for("project topic draft", WAIT, |t| t.inserting(TOPIC_DRAFT));
    tui.key(ESC);
    open_shelf(&mut tui, None);
    scope(&mut tui, &lead, &project);
    tui.key(ESC);
    show(&mut tui, "Topic · Untitled discussion");
    show(&mut tui, TOPIC_DRAFT);
    tui.key(&[ESC, ESC].concat());
    show(&mut tui, "Atlas / Overview");
    tui.key(ESC);
    chat(&mut tui, PRIMARY);
    tui.send(b" w");
    show(&mut tui, "› General");
    step_to(&mut tui, b"j", PROJECT);
    tui.send(b"\x1b[C");
    show(&mut tui, "▾ Atlas");
    show(&mut tui, WORKER);
    step_to(&mut tui, b"j", WORKER);
    open_shelf(&mut tui, None);
    scope(&mut tui, &lead, &project);
    tui.key(ESC);
    assert!(highlighted(&tui, WORKER), "{}", tui.screen());
    tui.send(b"\r");
    chat(&mut tui, WORKER);
    draft(&mut tui, WORKER_DRAFT);
    open_shelf(&mut tui, None);
    scope(&mut tui, &worker, &project[1..]);
    frame(&tui, "120×24 · addressed worker's branch", &ids);
    tui.key(ESC);
    chat(&mut tui, WORKER);
    show(&mut tui, WORKER_DRAFT);
    assert!(!tui.shown(GENERAL_DRAFT));

    tui.send(b" g");
    show(&mut tui, "Directors · n new");
    step_to(&mut tui, b"k", PEER);
    tui.send(b"\r");
    chat(&mut tui, PEER);
    assert!(!tui.shown(GENERAL_DRAFT) && !tui.shown(WORKER_DRAFT));
    open_shelf(&mut tui, Some("General"));
    general_scope(&mut tui, &f.peer, PEER, "Studio review");
    frame(&tui, "120×24 · Studio General with no projects", &ids);
    tui.key(ESC);
    chat(&mut tui, PEER);
    tui.send(b" g");
    show(&mut tui, "Directors · n new");
    step_to(&mut tui, b"j", PRIMARY);
    tui.send(b"\r");
    chat(&mut tui, PRIMARY);
    show(&mut tui, GENERAL_DRAFT);
    open_shelf(&mut tui, Some("General"));
    general_scope(&mut tui, &f.primary, PRIMARY, "director review");
    frame(&tui, "120×24 · General via command chooser", &ids);
    tui.key(ESC);
    chat(&mut tui, PRIMARY);
    show(&mut tui, GENERAL_DRAFT);
    open_unrooted_desk_chat(&mut tui, STANDALONE);
    open_shelf(&mut tui, None);
    scope(&mut tui, &solo, &[(STANDALONE, "Solo review")]);
    tui.key(ESC);
    chat(&mut tui, STANDALONE);
    assert!(!tui.shown(GENERAL_DRAFT) && !tui.shown(WORKER_DRAFT));
    assert!(tui.quit().success());
}

fn open_unpublish(tui: &mut TuiPty, creator: &str, title: &str, edition: u32) {
    tui.send(b"u");
    tui.wait_for(
        "unpublish review identifies exact receipt and both choices",
        WAIT,
        |t| {
            t.shown(REVIEW)
                && t.shown("Enter unpublish")
                && t.shown("Esc Cancel")
                && t.shown(&format!("Creator ID: {creator}"))
                && t.shown(&format!("Artifact: {title}"))
                && t.shown(&format!("Key: {KEY}"))
                && t.shown(&format!("Edition: {edition}"))
        },
    );
}

fn saved_feedback(world: &World, receipt: &str) -> bool {
    // The old endpoint rejects new submissions after removal regardless of
    // whether its saved row was reclaimed. Witness the row independently.
    Connection::open_with_flags(
        world.path("home/data/demi/artifacts/v1/artifacts.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap()
    .query_row(
        "SELECT EXISTS(SELECT 1 FROM feedback WHERE receipt = ?1)",
        [receipt],
        |row| row.get(0),
    )
    .unwrap()
}

fn received_feedback(owner: &mut Client, creator: &str, input: &str) -> bool {
    owner.transcript(creator)["entries"]
        .as_array()
        .expect("creator transcript entries")
        .iter()
        .any(|entry| {
            entry["update"]["sessionUpdate"] == "user_message_chunk"
                && entry["update"]["content"]["text"] == input
        })
}

#[test]
fn delegated_publisher_can_receive_feedback_and_revise_the_same_link_twice() {
    let f = Fixture::new();
    let lead = f.worker(PROJECT, Some(&f.primary));
    let mut owner = f.world.client();
    let authority = owner.ok("project.authority", json!({"leadId":lead}));
    assert_eq!(authority["authority"]["handler"], "director");

    let editions = [
        "Atlas edition one",
        "Atlas edition two",
        "Atlas edition three",
    ];
    let mut current = f.release(&lead, editions[0]);
    f.assert_current(&current);
    f.link_and_asset(&current, 200);
    let mut feedback_receipts = Vec::new();
    for edition in 1..editions.len() {
        let title = editions[edition - 1];
        let payload = json!({"notes":[{
            "number":1, "request":format!("Clarify the milestone for edition {edition}."),
            "anchor":{"page":ENTRY,"edition":edition.to_string(),"node":1,
                "kind":"paragraph","label":"Paragraph 1","quote":title,"source":"outline"}
        }]});
        let input = review::browser_input(KEY, edition as u64, &payload);
        let mut payload = payload;
        payload["revision"] = json!(true);
        let result_text = format!("Feedback for edition {edition} received.");
        f.expect_lead_result(&lead, edition, &result_text);
        let scripted = review::ScriptedRevision::expect(&f.world, "worker", &input, &result_text);

        let endpoint = format!(
            "{}{edition}",
            f.shelf
                .path(current["url"].as_str().expect("loopback review URL"))
                .replacen("/r/", "/feedback/", 1)
        );
        let submit = || -> Value {
            serde_json::from_slice(&f.shelf.post_json(&endpoint, 200, &payload)).unwrap()
        };
        let (response, replay) = std::thread::scope(|scope| {
            let concurrent = scope.spawn(submit);
            (submit(), concurrent.join().unwrap())
        });
        assert_eq!(
            response["receipt"], replay["receipt"],
            "identical simultaneous submissions share one receipt"
        );
        assert!(
            [&response, &replay]
                .iter()
                .any(|r| r["status"] == "accepted")
        );
        assert!(
            [&response, &replay]
                .iter()
                .all(|r| r["status"] == "accepted" || r["status"] == "received")
        );
        let receipt = response["receipt"]
            .as_str()
            .expect("explicit feedback receipt")
            .to_owned();
        assert!(saved_feedback(&f.world, &receipt));
        scripted.start(&f.world, &mut owner, &lead);
        f.stage(&lead, editions[edition]);
        let revised = f.world.agent_client(&lead).ok(
            "artifacts.publish",
            scripted.params(KEY, editions[edition], &[ENTRY]),
        )["receipt"]
            .clone();
        scripted.finish();
        assert!(wait(|| {
            owner
                .request("agents.result", json!({"id":f.primary}))
                .is_ok_and(|result| {
                    result["turn"] == edition && result["text"] == "Result acknowledged."
                })
        }));
        assert!(!received_feedback(&mut owner, &f.primary, &input));
        feedback_receipts.push(receipt);
        assert_eq!(
            revised["url"], current["url"],
            "revision reuses the same link"
        );
        f.assert_current(&revised);
        f.link_and_asset(&revised, 200);
        current = revised;
    }
    assert_ne!(feedback_receipts[0], feedback_receipts[1]);
    assert_eq!(current["title"], editions[2]);
    assert_eq!(
        owner.ok("project.authority", json!({"leadId":lead})),
        authority,
        "explicit comments do not change project authority"
    );

    owner.ok("agents.stop", json!({"id":lead,"mode":"park"}));
    f.world.assert_script_exit(&lead, 1);
}

#[test]
fn browser_revision_still_reaches_the_publisher_after_handoff_but_old_tui_rpc_is_gone() {
    let f = Fixture::new();
    let lead = f.worker(PROJECT, Some(&f.primary));
    let first = f.release(&lead, "Atlas review");
    f.link_and_asset(&first, 200);
    let mut owner = f.world.client();
    let authority = owner.ok("project.authority", json!({"leadId":lead}));
    assert_eq!(authority["authority"]["handler"], "director");
    let take = owner.ok("project.takeQuiet", json!({"leadId":lead,"directorId":f.primary,
        "expectedRevision":authority["authority"]["revision"],"operationId":"01M9TH7A28JVDZ30P89K9R8002","expectedOpenRequestId":null}));
    assert_eq!(take["disposition"]["status"], "applied");
    let after = owner.ok("project.authority", json!({"leadId":lead}));
    assert_eq!(after["authority"]["handler"], "owner");
    f.assert_current(&first);

    // Probe the old spelling with a well-formed, current target on a TUI
    // connection. It must be gone, not merely unadvertised or stale.
    let (mut tui_owner, hello) = review::tui_client(&f.world);
    assert!(
        !hello["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("artifacts.revision.v1"))
    );
    let current = review::edition_receipt(&mut tui_owner, &first);
    let row = owner.row(&lead);
    let error = tui_owner
        .request(
            "artifacts.requestRevision",
            json!({
                "target":{"creator":lead,"key":KEY,"publication":current["publication"],
                    "scope":lead,"scope_kind":"subtree","lineage":[lead,f.primary]},
                "request":"Do not send this legacy request.",
                "conversation_generation":row["conversation"]["generation"].as_u64().unwrap_or(0),
                "authority":{"leadId":lead,"revision":after["authority"]["revision"]}
            }),
        )
        .unwrap_err();
    let error: RpcError = serde_json::from_value(error).unwrap();
    assert_eq!(error.code, RpcError::METHOD_NOT_FOUND);
    assert_eq!(error.no_effect(), Some(NoEffect::NotAttempted));

    let request = review::RevisionRequest::on_first_node(&current, "Atlas review", "Add the date.");
    let input = request.input();
    let scripted =
        review::ScriptedRevision::expect(&f.world, "worker", &input, "The date is visible.");
    request.submit(&f.shelf);
    scripted.start(&f.world, &mut owner, &lead);
    f.stage(&lead, "Atlas dated");
    let revised = f.world.agent_client(&lead).ok(
        "artifacts.publish",
        scripted.params(KEY, "Atlas dated", &[ENTRY]),
    );
    scripted.finish();
    owner.idle(&lead);
    let receipt = &revised["receipt"];
    assert_eq!(receipt["url"], first["url"]);
    f.assert_current(receipt);
    f.link_and_asset(receipt, 200);
    assert!(!received_feedback(&mut owner, &f.primary, &input));
    assert_eq!(owner.ok("project.authority", json!({"leadId":lead})), after);
    f.world.check_script_exit(PROJECT);
}

#[test]
fn held_feedback_retries_once_to_the_exact_director_handled_publisher() {
    let f = Fixture::new();
    let lead = f.worker(PROJECT, Some(&f.primary));
    let sibling = f.worker(WORKER, Some(&lead));
    let mut owner = f.world.client();
    let authority = owner.ok("project.authority", json!({"leadId":lead}));
    assert_eq!(authority["authority"]["handler"], "director");
    let publication = f.release(&lead, "Synthetic launch brief");
    let path = f.shelf.path(publication["url"].as_str().unwrap());
    let endpoint = format!("{}1", path.replacen("/r/", "/feedback/", 1));
    let payload = json!({"notes":[{
        "number":1, "request":"List the synthetic checkpoints.",
        "anchor":{"page":ENTRY,"edition":"1","node":1,"kind":"paragraph",
            "label":"Paragraph 1","quote":"Synthetic launch brief","source":"outline"}
    }]});
    let input = format!("Review comments for {KEY}, edition 1.\n{payload}");

    owner.ok("agents.stop", json!({"id":lead,"mode":"kill"}));
    owner.until(&lead, "stopped", |row| {
        row["lifecycle"]["state"] == "stopped"
    });
    let receipt: Value =
        serde_json::from_slice(&f.shelf.post_json(&endpoint, 200, &payload)).unwrap();
    assert_eq!(receipt["status"], "held");
    let receipt_id = receipt["receipt"].as_str().unwrap();
    assert!(saved_feedback(&f.world, receipt_id));
    let retry_path = format!("{endpoint}/retry");
    let receipt_path = format!("{endpoint}/receipt");
    let retry = |generation: u32, status| {
        f.shelf.post_feedback(
            &retry_path,
            status,
            &payload,
            (
                "X-Demi-Feedback-Retry",
                &format!("{receipt_id}:{generation}"),
            ),
        )
    };
    let held: Value = serde_json::from_slice(&retry(0, 200)).unwrap();
    assert_eq!(
        held,
        json!({"receipt":receipt_id,"status":"held","attempt":1})
    );
    owner.ok("agents.resume", json!({"id":lead}));
    owner.idle(&lead);

    // Retrying the spent attempt when the lead is now available cannot send.
    retry(0, 409);
    let mut edited = payload.clone();
    edited["notes"][0]["request"] = json!("A different request.");
    f.shelf.post_feedback(
        &receipt_path,
        409,
        &edited,
        ("X-Demi-Feedback-Receipt", receipt_id),
    );
    let checked: Value = serde_json::from_slice(&f.shelf.post_feedback(
        &receipt_path,
        200,
        &payload,
        ("X-Demi-Feedback-Receipt", receipt_id),
    ))
    .unwrap();
    assert_eq!(checked, held);
    let ordinary_replay: Value =
        serde_json::from_slice(&f.shelf.post_json(&endpoint, 200, &payload)).unwrap();
    assert_eq!(ordinary_replay, held);
    assert!(!received_feedback(&mut owner, &lead, &input));

    f.expect_lead_feedback(&lead, 1, &input, "Synthetic feedback received.");
    let accepted: Value = serde_json::from_slice(&retry(1, 200)).unwrap();
    assert_eq!(accepted, json!({"receipt":receipt_id,"status":"accepted"}));
    retry(1, 409);
    assert!(wait(|| received_feedback(&mut owner, &lead, &input)));
    assert!(!received_feedback(&mut owner, &f.primary, &input));
    assert!(!received_feedback(&mut owner, &sibling, &input));
    let mut result = Value::Null;
    assert!(wait(|| {
        result = owner
            .request("agents.result", json!({"id":lead}))
            .unwrap_or(Value::Null);
        result["text"] == "Synthetic feedback received."
    }));
    assert!(
        result.get("ownerPrompt").is_none(),
        "artifact feedback is not an owner-prompted result"
    );
    assert_eq!(
        owner.ok("project.authority", json!({"leadId":lead})),
        authority
    );
    owner.ok("agents.stop", json!({"id":lead,"mode":"park"}));
    f.world.assert_script_exit(&lead, 2);
}

#[test]
fn project_unpublish_revokes_nested_artifact_and_saved_feedback_not_received_input() {
    let f = Fixture::new();
    let lead = f.worker(PROJECT, Some(&f.primary));
    let worker = f.worker(WORKER, Some(&lead));
    let nested = f.worker(NESTED, Some(&worker));
    let sibling = f.worker("Bud", Some(&worker));
    let mut owner = f.world.client();
    // Keep this journey in an owner-handled branch to cover that case alongside
    // the separate director-handled feedback journey.
    let take = owner.ok(
        "project.takeQuiet",
        json!({"leadId":lead, "directorId":f.primary, "expectedRevision":0,
            "operationId":"01M9TH7A28JVDZ30P89K9R8001", "expectedOpenRequestId":null}),
    );
    assert_eq!(take["disposition"]["status"], "applied");
    let ids = [
        (lead.as_str(), PROJECT),
        (nested.as_str(), NESTED),
        (sibling.as_str(), "Bud"),
    ];
    let gone = f.release(&nested, "Twig review");
    let keep = f.release(&sibling, "Bud review");
    f.link_and_asset(&gone, 200);
    f.link_and_asset(&keep, 200);

    let path = f
        .shelf
        .path(gone["url"].as_str().expect("loopback review URL"));
    let endpoint = format!("{}1", path.replacen("/r/", "/feedback/", 1));
    let payload = json!({"notes":[{
        "number":1, "request":"Add a short summary.",
        "anchor":{"page":ENTRY, "edition":"1", "node":1, "kind":"paragraph",
            "label":"Paragraph 1", "quote":"Twig review", "source":"outline"}
    }]});
    let input = format!("Review comments for {KEY}, edition 1.\n{payload}");
    let mut exchange = pi_text_exchange(&input, "Unused settlement");
    exchange["expect"]["streamingBehavior"] = json!("followUp");
    // Keep the real turn open after the native user event. This journey is
    // about already-delivered input, not settlement or delivery to parents.
    exchange["emit"].as_array_mut().unwrap().truncate(3);
    f.world.expect_case("worker", vec![exchange]);
    let response: Value = serde_json::from_slice(&f.shelf.post_json(&endpoint, 200, &payload))
        .unwrap_or_else(|_| panic!("expected a feedback receipt"));
    assert_eq!(response["status"].as_str(), Some("accepted"));
    let receipt = response["receipt"]
        .as_str()
        .expect("synthetic feedback receipt");
    assert!(saved_feedback(&f.world, receipt));
    assert!(wait(|| received_feedback(&mut owner, &nested, &input)));

    let mut tui = f.tty(24, 120);
    open_shelf(&mut tui, Some(PROJECT));
    scope(
        &mut tui,
        &lead,
        &[(NESTED, "Twig review"), ("Bud", "Bud review")],
    );
    let target = "> Twig · Twig review  [digest]";
    if !tui.shown(target) {
        assert!(
            tui.shown("> Bud · Bud review  [digest]"),
            "{}",
            tui.screen()
        );
        tui.send(b"j");
    }
    show(&mut tui, target);
    frame(
        &tui,
        "120×24 · selected nested Twig in Atlas's shelf, sibling Bud visible",
        &ids,
    );
    open_unpublish(&mut tui, &nested, "Twig review", 1);
    tui.send(PRESS_ENTER);
    show(&mut tui, "Artifact unpublished");
    scope(&mut tui, &lead, &[("Bud", "Bud review")]);
    frame(
        &tui,
        "120×24 · nested unpublish confirmed; sibling Bud still available",
        &ids,
    );

    assert!(
        f.receipts(&nested) == json!([]),
        "Twig's publication should be absent"
    );
    f.link_and_asset(&gone, 404);
    f.shelf.post_json(&endpoint, 409, &payload);
    assert!(
        !saved_feedback(&f.world, receipt),
        "stored Twig feedback receipt survives unpublish"
    );
    assert!(
        received_feedback(&mut owner, &nested, &input),
        "already received creator input was lost"
    );
    f.assert_current(&keep);
    f.link_and_asset(&keep, 200);
    assert!(!tui.output_contains(b"\x1b]52;c;"), "confirm is not Copy");
    assert!(tui.quit().success());
}

#[test]
fn general_shelf_r_is_inert_and_y_copies_the_stable_link_after_browser_revision() {
    for (rows, cols) in [(24, 120), (28, 54), (22, 40)] {
        let f = Fixture::new();
        let first = f.release(&f.primary, "General review");
        let peer = f.release(&f.peer, "Studio review");
        let ids = [(f.primary.as_str(), PRIMARY), (f.peer.as_str(), PEER)];
        let mut owner = f.world.client();
        let mut tui = TuiPty::spawn(
            &f.world,
            rows,
            cols,
            &[
                ("TERM", "xterm-256color"),
                ("SSH_CONNECTION", "192.0.2.9 49152 192.0.2.10 22"),
            ],
        );
        chat(&mut tui, PRIMARY);
        tui.send(b"\x1b[?5522;0$y");
        draft(&mut tui, GENERAL_DRAFT);
        open_shelf(&mut tui, Some("General"));
        general_scope(&mut tui, &f.primary, PRIMARY, "General review");
        assert!(
            !tui.shown("r Revise") && !tui.shown("Request revision"),
            "{}",
            tui.screen()
        );
        tui.key(b"r");
        assert!(
            tui.shown("General · Artifacts") && tui.shown("Edition: 1"),
            "{}",
            tui.screen()
        );
        assert!(!tui.shown("Request revision") && !tui.shown("Revision requests unavailable"));
        assert!(!tui.output_contains(b"\x1b]52;"));
        frame(
            &tui,
            &format!("{cols}×{rows} · r leaves the shelf unchanged"),
            &ids,
        );

        let current = review::edition_receipt(&mut review::tui_client(&f.world).0, &first);
        let request =
            review::RevisionRequest::on_first_node(&current, "General review", "Add the date.");
        let input = request.input();
        let scripted = review::ScriptedRevision::expect(
            &f.world,
            "director",
            &input,
            "The date is now visible.",
        );
        let receipt = request.submit(&f.shelf);
        assert_eq!(request.submit(&f.shelf), receipt);
        f.assert_current(&first);
        f.link_and_asset(&first, 200);
        scripted.start(&f.world, &mut owner, &f.primary);
        f.stage(&f.primary, "General dated");
        let revised = f.world.agent_client(&f.primary).ok(
            "artifacts.publish",
            scripted.params(KEY, "General dated", &[ENTRY]),
        );
        scripted.finish();
        owner.idle(&f.primary);
        let latest = &revised["receipt"];
        assert_eq!(latest["url"], first["url"]);
        f.assert_current(latest);
        f.link_and_asset(latest, 200);

        // The receipt painted before replacement still has the right link.
        // Copy is neither a mutation nor a refresh to the latest edition.
        assert!(
            tui.shown("General review") && tui.shown("Edition: 1"),
            "{}",
            tui.screen()
        );
        tui.send(b"y");
        show(&mut tui, "Copy sent · unconfirmed");
        assert!(
            tui.shown("General review") && tui.shown("Edition: 1"),
            "{}",
            tui.screen()
        );
        frame(
            &tui,
            &format!("{cols}×{rows} · y copies the stable link from edition 1"),
            &ids,
        );
        tui.key(b"\x12");
        general_scope(&mut tui, &f.primary, PRIMARY, "General dated");
        show(&mut tui, "Edition: 2");
        frame(
            &tui,
            &format!("{cols}×{rows} · latest edition after Ctrl+r"),
            &ids,
        );
        f.assert_current(&peer);
        tui.key(ESC);
        chat(&mut tui, PRIMARY);
        show(&mut tui, GENERAL_DRAFT);
        assert!(tui.quit().success());
        assert_one_clipboard_write(&tui, latest);
        let transcript = owner.transcript(&f.primary);
        let prompts: Vec<_> = transcript["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["update"]["sessionUpdate"] == "user_message_chunk")
            .map(|entry| entry["update"]["content"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(
            prompts,
            [input.as_str()],
            "only the browser request reached Pi"
        );
    }
}

#[test]
fn general_keeps_artifacts_across_new_then_unpublishes_only_the_confirmed_edition() {
    for (rows, cols) in [(24, 120), (28, 54), (22, 40)] {
        let f = Fixture::new();
        let project = f.worker(PROJECT, Some(&f.primary));
        let initial = f.release(&f.primary, "General review");
        let peer = f.release(&f.peer, "Studio review");
        let child = f.release(&project, "Atlas review");
        let old_reply = "Reply before /new";
        let old_prompt = "Seed General history";
        f.world
            .expect_case("director", vec![pi_text_exchange(old_prompt, old_reply)]);
        let mut owner = f.world.client();
        owner.ok("agents.send", json!({"id": f.primary, "text": old_prompt}));
        owner.idle(&f.primary);
        let fake = opener::FakeOpener::new(&f.world);
        let mut tui = TuiPty::spawn(
            &f.world,
            rows,
            cols,
            &[("TERM", "xterm-256color"), fake.env()],
        );
        chat(&mut tui, PRIMARY);
        show(&mut tui, old_reply);
        let ids = [
            (f.primary.as_str(), PRIMARY),
            (f.peer.as_str(), PEER),
            (project.as_str(), PROJECT),
        ];
        open_shelf(&mut tui, Some("General"));
        general_scope(&mut tui, &f.primary, PRIMARY, "General review");
        tui.key(ESC);
        chat(&mut tui, PRIMARY);
        tui.send(b"i/new");
        tui.wait_for("owner entered /new", WAIT, |t| t.inserting("/new"));
        tui.send(PRESS_ENTER);
        show(&mut tui, "Enter start fresh · Esc cancel");
        tui.send(PRESS_ENTER);
        tui.wait_for("same director's fresh General after /new", WAIT, |t| {
            t.shown("no messages yet")
                && !t.shown(old_reply)
                && !t.shown("Refreshing")
                && owner.row(&f.primary)["conversation"]["generation"] == 1
        });
        chat(&mut tui, PRIMARY);
        assert_eq!(f.world.row(PRIMARY)["id"], f.primary);
        f.assert_current(&initial);
        tui.key(ESC);
        draft(&mut tui, GENERAL_DRAFT);
        open_shelf(&mut tui, Some("General"));
        general_scope(&mut tui, &f.primary, PRIMARY, "General review");
        // Check that Open and Copy remain separate, including on a phone.
        // The SSH case above captures a deliberate yank on the PTY.
        assert!(
            (tui.shown("Enter open") || tui.shown("↵ open"))
                && tui.shown("y copy")
                && (tui.shown("Esc close") || tui.shown("Esc back")),
            "{}",
            tui.screen()
        );
        f.link_and_asset(&initial, 200);
        frame(
            &tui,
            &format!("{cols}×{rows} · same General shelf after /new"),
            &ids,
        );

        open_unpublish(&mut tui, &f.primary, "General review", 1);
        let review_lines = tui.screen_rows().join(" ");
        assert!(review_lines.contains("feedback"), "{}", tui.screen());
        frame(
            &tui,
            &format!("{cols}×{rows} · exact review with cancel and effect"),
            &ids,
        );
        tui.key(ESC);
        tui.wait_for("Esc cancels, leaving selection in shelf", WAIT, |t| {
            !t.shown(REVIEW) && t.shown("1/1 · URL ready")
        });
        f.assert_current(&initial);
        f.link_and_asset(&initial, 200);

        open_unpublish(&mut tui, &f.primary, "General review", 1);
        tui.key(REPEAT_ENTER);
        assert!(tui.shown(REVIEW), "repeat must not accept the review");
        f.assert_current(&initial);
        let replacement = f.revise(&initial, "General v2");
        assert!(
            replacement["url"] == initial["url"],
            "republish reuses the link"
        );
        tui.collect(Duration::from_millis(50)); // Recheck that the review still owns Enter.
        assert!(tui.shown(REVIEW) && tui.shown("Enter unpublish"));
        tui.send(PRESS_ENTER);
        tui.wait_for("daemon reports the stale publication", WAIT, |t| {
            t.shown("changed or gone") || t.shown("changed or is gone")
        });
        f.assert_current(&replacement);
        f.link_and_asset(&replacement, 200);
        frame(
            &tui,
            &format!("{cols}×{rows} · stale confirmation did not revoke latest"),
            &ids,
        );
        scope(&mut tui, &f.primary, &[(PRIMARY, "General v2")]);
        // The stale result refreshes on its own. Publish again after that
        // refresh so the explicit key must perform a separate read.
        let latest = f.revise(&replacement, "General v3");
        tui.send(b"\x12"); // Ctrl+r: refresh; never a retry of the mutation.
        scope(&mut tui, &f.primary, &[(PRIMARY, "General v3")]);

        open_unpublish(&mut tui, &f.primary, "General v3", 3);
        tui.send(PRESS_ENTER);
        show(&mut tui, "Artifact unpublished");
        show(&mut tui, "No published artifacts in General");
        assert!(!tui.shown("u Unpublish"), "{}", tui.screen());
        frame(
            &tui,
            &format!("{cols}×{rows} · daemon confirmed unpublish"),
            &ids,
        );
        assert!(
            f.receipts(&f.primary) == json!([]),
            "General must be empty now"
        );
        f.link_and_asset(&latest, 404);
        for receipt in [&peer, &child] {
            f.assert_current(receipt);
            f.link_and_asset(receipt, 200);
        }
        assert!(!tui.output_contains(b"\x1b]52;c;"), "confirm is not Copy");
        tui.key(ESC);
        chat(&mut tui, PRIMARY);
        show(&mut tui, GENERAL_DRAFT);
        assert!(tui.quit().success());
        fake.assert_not_called(); // Neither stale nor successful Unpublish is Open.
    }
}
