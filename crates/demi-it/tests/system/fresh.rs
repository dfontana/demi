//! Owner General fresh-conversation journeys through the real CLI, daemon and
//! PTY TUI. Pi is a strict offline scripted peer; no provider is contacted.
use std::{fs, io::Write, time::Duration};

use demi_protocol::{PROTOCOL_VERSION, daemon::RpcError};
use serde_json::{Value, json};

use crate::{common, pty};
use common::{Client, WAIT, World, ensure_director, pi_text_exchange};
use pty::{ESC, TuiPty};

const DIRECTOR: &str = "Demi Northstar";
const OLD_PROMPT: &str = "a private pre-fresh director prompt";
const OLD_REPLY: &str = "PRE_FRESH_REPLY_MUST_LEAVE_GENERAL";
const CLI_OPERATION_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
const ENTER_PRESS: &[u8] = b"\x1b[13;1:1u";
const ENTER_REPEAT: &[u8] = b"\x1b[13;1:2u";
const ENTER_RELEASE: &[u8] = b"\x1b[13;1:3u";

fn world_with_old_history() -> (World, Client, String) {
    let mut world = World::sandbox();
    world.config(format!("[director]\nname = '{DIRECTOR}'\n"));
    world.expect_case("director", vec![pi_text_exchange(OLD_PROMPT, OLD_REPLY)]);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let id = ensure_director(&mut owner);
    world.idle(DIRECTOR);
    owner.ok("agents.send", json!({"id":id,"text":OLD_PROMPT}));
    owner.idle(&id);
    assert_eq!(world.row(DIRECTOR)["id"], id);
    (world, owner, id)
}

fn open_general(world: &World, rows: u16, cols: u16) -> TuiPty {
    let mut tui = TuiPty::spawn(world, rows, cols, &[("TERM", "xterm-256color")]);
    tui.wait_for("configured General chat", WAIT, |t| {
        addressed_to(t, DIRECTOR) && t.shown("General")
    });
    tui
}

fn addressed_to(tui: &TuiPty, name: &str) -> bool {
    let address = format!("To {name}");
    tui.screen_rows()
        .get(1)
        .is_some_and(|row| row.trim_end() == address || row.starts_with(&format!("{address}  ")))
}

pub(super) fn normalized_screen(tui: &TuiPty) -> String {
    tui.screen_rows()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn fresh_body() -> String {
    format!(
        "Start a fresh conversation with {DIRECTOR}? Your director, projects and workers stay. Previous conversation history is archived. Future deliveries can still arrive."
    )
}

fn assert_fresh_review(tui: &TuiPty) {
    let screen = normalized_screen(tui);
    assert!(screen.contains("Fresh conversation"), "{screen}");
    assert!(
        screen.contains(&fresh_body()),
        "review copy differs:\n{screen}"
    );
    assert!(
        screen.contains("Enter start fresh · Esc cancel"),
        "missing exact action hint:\n{screen}"
    );
}

/// Submit `/new` with one physical Enter plus repeat events in the same PTY
/// write. A repeat from the key that opened the review must not accept it.
fn open_review_with_repeats(tui: &mut TuiPty) {
    tui.send(b"i");
    tui.wait_for("empty General composer in Insert mode", WAIT, |t| {
        t.inserting("") && t.shown("Enter send")
    });
    let rows = tui.screen_rows();
    let footer = rows.last().unwrap();
    assert!(
        footer.contains("Esc normal") && !footer.contains("/new"),
        "{footer}"
    );
    tui.send(b"/new");
    tui.wait_for("slash completion offers /new on demand", WAIT, |t| {
        t.inserting("/new") && t.shown("Start a fresh conversation")
    });
    tui.send(&[ENTER_PRESS, ENTER_REPEAT, ENTER_REPEAT, ENTER_RELEASE].concat());
    tui.wait_for(
        "fresh review opens and stays open through Enter repeats",
        WAIT,
        |t| normalized_screen(t).contains("Enter start fresh · Esc cancel"),
    );
    assert_fresh_review(tui);
    assert!(
        tui.output_contains(b"\x1b[=15u"),
        "repeat-safety journey requires typed key press/repeat/release events"
    );
    assert!(tui.quiet(Duration::from_millis(120)));
}

pub(super) fn conversation(owner: &mut Client, id: &str) -> Value {
    owner.ok("agents.get", json!({"id":id}))["row"]["conversation"].clone()
}

pub(super) fn submit_fresh_with_released_enter(tui: &mut TuiPty) {
    // A kitty Enter release makes this a distinct physical press without
    // relying on timing a legacy byte-only terminal's repeat window.
    tui.send(&[ENTER_PRESS, ENTER_RELEASE].concat());
}

pub(super) fn wait_for_generation(tui: &mut TuiPty, owner: &mut Client, id: &str, generation: u32) {
    tui.wait_for(
        "fresh conversation is committed in the same director",
        WAIT,
        |t| {
            t.shown("no messages yet")
                && !t.shown("Refreshing")
                && !t.shown(OLD_REPLY)
                && conversation(owner, id)["generation"] == generation
        },
    );
}

fn launch_manifest(world: &World, id: &str, launch: u32) -> Value {
    let path = world.agent_dir(id).join(format!("launch.{launch}.json"));
    serde_json::from_slice(
        &fs::read(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display())),
    )
    .unwrap_or_else(|err| panic!("parse {}: {err}", path.display()))
}

fn pi_session(manifest: &Value) -> std::path::PathBuf {
    let argv = manifest["argv"].as_array().expect("launch argv");
    let session = argv
        .windows(2)
        .find(|pair| pair[0] == "--session")
        .expect("Pi --session argv")[1]
        .as_str()
        .expect("session path");
    std::path::PathBuf::from(session)
}

pub(super) fn prompt_frames(world: &World, id: &str, launch: u32) -> Vec<Value> {
    let path = world.agent_dir(id).join(format!("events.{launch}.log"));
    fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            if fields.nth(1)? != "i" {
                return None;
            }
            let mut frame: Value = serde_json::from_str(fields.nth(1)?).ok()?;
            if let Some(object) = frame.as_object_mut() {
                object.remove("id");
                object.remove("_meta");
            }
            matches!(
                frame["type"].as_str(),
                Some("prompt" | "steer" | "follow_up")
            )
            .then_some(frame)
        })
        .collect()
}

fn current_transcript(owner: &mut Client, id: &str) -> Value {
    owner.ok("transcript.get", json!({"id":id}))
}

#[test]
fn general_fresh_review_is_named_cancellable_and_repeat_safe_at_reference_sizes() {
    for (rows, cols) in [(24, 120), (28, 54), (22, 40)] {
        let (mut world, mut owner, id) = world_with_old_history();
        let mut tui = open_general(&world, rows, cols);
        tui.wait_for(
            "old reply establishes the conversation to archive",
            WAIT,
            |t| t.shown(OLD_REPLY) && world.row(DIRECTOR)["status"] == "idle",
        );
        let before = conversation(&mut owner, &id);
        assert_eq!(before["generation"], 0);
        assert_eq!(before["turn"], 1);

        open_review_with_repeats(&mut tui);
        assert_eq!(conversation(&mut owner, &id), before);
        assert!(
            !world.agent_dir(&id).join("launch.2.json").exists(),
            "a held/repeat Enter must not rotate the session"
        );

        // Esc backs out but keeps the slash command as a local draft.
        tui.send(ESC);
        tui.wait_for(
            "Esc cancels while retaining the local /new draft",
            WAIT,
            |t| {
                !normalized_screen(t).contains("Enter start fresh · Esc cancel")
                    && t.inserting("/new")
                    && t.shown(OLD_REPLY)
            },
        );
        assert_eq!(conversation(&mut owner, &id), before);
        assert!(
            !world.agent_dir(&id).join("launch.2.json").exists(),
            "cancellation must not launch another session"
        );

        // A raw byte Enter reopens the review; an immediate second raw Enter
        // is ambiguous with a held key and must not confirm it. Byte-only
        // confirmation is allowed only after a full quiet interval.
        tui.key(b"\r");
        tui.wait_for("retained draft reopens the exact review", WAIT, |t| {
            normalized_screen(t).contains("Enter start fresh · Esc cancel")
        });
        tui.key(b"\r");
        tui.collect(Duration::from_millis(100));
        assert_fresh_review(&tui);
        assert_eq!(conversation(&mut owner, &id), before);
        tui.collect(Duration::from_millis(1100));
        tui.send(b"\r");
        wait_for_generation(&mut tui, &mut owner, &id, 1);
        if cols >= 54 {
            tui.wait_for("success notice names the configured director", WAIT, |t| {
                normalized_screen(t)
                    .contains(&format!("Fresh conversation started with {DIRECTOR}"))
            });
        }

        let row = owner.ok("agents.get", json!({"id":id}))["row"].clone();
        assert_eq!(row["id"], id);
        assert_eq!(row["name"], DIRECTOR);
        assert_eq!(row["role"], "director");
        assert_eq!(row["conversation"]["generation"], 1);
        assert_eq!(row["conversation"]["firstLaunch"], 2);
        assert_eq!(row["conversation"]["launch"], 2);
        assert_eq!(row["conversation"]["turn"], 1);
        assert!(
            !normalized_screen(&tui).contains("startup issue"),
            "ordinary fake launch should not report a startup issue"
        );
        let page = current_transcript(&mut owner, &id);
        assert_eq!(page["conversationGeneration"], 1);
        assert_eq!(
            page["entries"],
            json!([]),
            "old chat leaked into General: {page}"
        );
        assert_eq!(prompt_frames(&world, &id, 1).len(), 1);
        assert!(prompt_frames(&world, &id, 2).is_empty());

        assert!(tui.quit().success());
        world.stop_daemon();
    }
}

#[test]
fn stale_general_send_during_another_tuis_reset_keeps_its_draft_out_of_new_pi() {
    let mut world = World::sandbox();
    world.config(format!("[director]\nname = '{DIRECTOR}'\n"));
    world.delay_pi_exit();
    world.expect_case(
        "director",
        vec![pi_text_exchange("old draft", "must not run")],
    );
    world.start_daemon(&[]);
    let mut owner = world.client();
    let id = ensure_director(&mut owner);
    owner.idle(&id);
    let mut first = open_general(&world, 24, 120);
    let mut second = open_general(&world, 24, 120);
    second.send(b"iold draft");
    second.wait_for(
        "second owner has typed a draft before rotation",
        WAIT,
        |t| t.shown("old draft"),
    );
    open_review_with_repeats(&mut first);
    submit_fresh_with_released_enter(&mut first);
    assert!(common::wait(|| world.path("home/shutting-down").exists()));
    second.key(b"\r");
    second.wait_for("send in progress while old writer shuts down", WAIT, |t| {
        t.shown("Sending to")
    });
    fs::write(world.path("home/finish"), "").unwrap();
    wait_for_generation(&mut first, &mut owner, &id, 1);
    second.wait_for("stale submission refused, draft retained", WAIT, |t| {
        t.shown("old draft")
            && t.shown("no messages yet")
            && (t.shown("Not sent") || t.shown("refused"))
    });
    assert!(prompt_frames(&world, &id, 2).is_empty());
    assert!(first.quit().success());
    assert!(second.quit().success());
    world.stop_daemon();
}

#[test]
fn stale_kill_during_another_tuis_reset_does_not_stop_new_pi() {
    const NEW_PROMPT: &str = "confirm the new writer can still reply";
    const NEW_REPLY: &str = "FRESH_WRITER_RESPONDS";
    let mut world = World::sandbox();
    world.config(format!("[director]\nname = '{DIRECTOR}'\n"));
    world.delay_pi_exit();
    world.expect_case("director", vec![pi_text_exchange(NEW_PROMPT, NEW_REPLY)]);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let id = ensure_director(&mut owner);
    owner.idle(&id);
    let mut first = open_general(&world, 24, 120);
    let mut second = open_general(&world, 24, 120);
    open_review_with_repeats(&mut first);
    second.send(b" ak");
    second.wait_for("review Kill for the old running director", WAIT, |t| {
        t.shown(&format!("Kill {DIRECTOR}?")) && t.shown("Enter kill")
    });
    submit_fresh_with_released_enter(&mut first);
    assert!(common::wait(|| world.path("home/shutting-down").exists()));
    second.send(&[ENTER_PRESS, ENTER_RELEASE].concat());
    second.wait_for(
        "confirmed Kill is pending during old Pi shutdown",
        WAIT,
        |t| t.shown(&format!("Killing {DIRECTOR}")),
    );
    fs::write(world.path("home/finish"), "").unwrap();
    wait_for_generation(&mut first, &mut owner, &id, 1);
    second.wait_for("the queued Kill settles", WAIT, |t| {
        !t.shown(&format!("Killing {DIRECTOR}")) && t.shown("no messages yet")
    });
    let row = owner.ok("agents.get", json!({"id":id}))["row"].clone();
    assert_eq!(row["conversation"]["launch"], 2, "{row}");
    assert_eq!(
        row["lifecycle"]["state"], "running",
        "Kill confirmed for the old director stopped its new writer: {row}"
    );
    assert!(
        !second.shown(&format!("Killed {DIRECTOR}")),
        "{}",
        second.screen()
    );

    let mut tui_wire = Client::connect(&world.runtime().join("demid.sock"));
    tui_wire.ok(
        "hello",
        json!({"client":"tui","protocolVersion":PROTOCOL_VERSION}),
    );
    for params in [
        json!({"id":id,"mode":"kill","conversationGeneration":0}),
        json!({"id":id,"mode":"kill"}),
    ] {
        // Both an explicit old review and an unbound TUI submission without
        // a generation have proved no effect after rotation.
        let error = tui_wire.request("agents.stop", params).unwrap_err();
        assert_eq!(error["code"], RpcError::REFUSED, "{error}");
        assert_eq!(error["noEffect"], "refused", "{error}");
        assert!(
            error["message"]
                .to_string()
                .contains("conversation changed"),
            "{error}"
        );
    }
    second.send(format!("i{NEW_PROMPT}\r").as_bytes());
    second.wait_for("new Pi accepts a deliberate new message", WAIT, |t| {
        t.shown(NEW_REPLY)
    });
    assert!(prompt_frames(&world, &id, 1).is_empty());
    assert_eq!(prompt_frames(&world, &id, 2)[0]["message"], NEW_PROMPT);
    assert!(first.quit().success());
    assert!(second.quit().success());

    // Explicit CLI stops still address the current agent without a TUI review.
    owner.ok("agents.stop", json!({"id":id,"mode":"kill"}));
    assert_eq!(owner.row(&id)["lifecycle"]["state"], "stopped");
    world.stop_daemon();
}

#[test]
fn unbound_tui_stop_still_targets_an_ordinary_worker_after_relaunch() {
    let mut world = World::sandbox();
    world.expect_prompt("worker's original task", "worker's original reply");
    world.start_daemon(&[]);
    let mut owner = world.client();
    let id = owner.spawn(&world.path("work"), "worker's original task");
    assert!(common::wait(|| {
        current_transcript(&mut owner, &id)
            .to_string()
            .contains("worker's original reply")
    }));
    owner.idle(&id);
    let mut tui_wire = Client::connect(&world.runtime().join("demid.sock"));
    tui_wire.ok(
        "hello",
        json!({"client":"tui","protocolVersion":PROTOCOL_VERSION}),
    );
    tui_wire.ok("agents.stop", json!({"id":id,"mode":"kill"}));
    owner.ok("agents.resume", json!({"id":id}));
    owner.idle(&id);
    assert!(world.agent_dir(&id).join("launch.2.json").is_file());
    tui_wire.ok("agents.stop", json!({"id":id,"mode":"kill"}));
    assert_eq!(owner.row(&id)["lifecycle"]["state"], "stopped");
    world.stop_daemon();
}

#[test]
fn fresh_keeps_project_and_worker_and_reconnects_same_agent_for_two_tui_clients() {
    let (mut world, mut owner, id) = world_with_old_history();
    let mut director_client = world.agent_client(&id);
    let project = director_client.id(
        "agents.spawn",
        json!({"role":"worker","cwd":world.path("work"),"name":"Atlas"}),
    );
    world.idle("Atlas");
    let mut project_client = world.agent_client(&project);
    let worker = project_client.id(
        "agents.spawn",
        json!({"role":"worker","cwd":world.path("work"),"name":"Implementer"}),
    );
    world.idle("Implementer");
    let authority_before = owner.ok("project.authority", json!({"leadId":project}));

    let mut first = open_general(&world, 24, 120);
    first.wait_for("old director reply is visible before fresh", WAIT, |t| {
        t.shown(OLD_REPLY) && world.row(DIRECTOR)["status"] == "idle"
    });
    // The other owner already has the previous generation hydrated.
    let mut second = open_general(&world, 24, 120);
    second.wait_for("second client holds the old transcript", WAIT, |t| {
        t.shown(OLD_REPLY)
    });
    open_review_with_repeats(&mut first);
    submit_fresh_with_released_enter(&mut first);
    wait_for_generation(&mut first, &mut owner, &id, 1);
    assert!(world.agent_dir(&id).join("launch.2.json").is_file());

    let root = owner.ok("agents.get", json!({"id":id}))["row"].clone();
    assert_eq!(
        root["id"], id,
        "fresh changes the conversation, not agent identity"
    );
    assert_eq!(root["name"], DIRECTOR, "the configured name must survive");
    assert_eq!(root["role"], "director");
    assert_eq!(
        root["conversation"],
        json!({
            "generation":1,"firstLaunch":2,"launch":2,"turn":1
        })
    );
    assert_eq!(
        root["cwd"],
        world
            .path("home/data/demi/director")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .as_ref(),
        "fresh stays in the director's isolated cwd"
    );

    let rows = world.rows();
    let project_row = rows.iter().find(|row| row["id"] == project).unwrap();
    let worker_row = rows.iter().find(|row| row["id"] == worker).unwrap();
    assert_eq!(project_row["name"], "Atlas");
    assert_eq!(project_row["parentId"], id);
    assert_eq!(project_row["lifecycle"]["state"], "running");
    assert_eq!(worker_row["name"], "Implementer");
    assert_eq!(worker_row["parentId"], project);
    assert_eq!(worker_row["lifecycle"]["state"], "running");
    assert_eq!(
        owner.ok("project.authority", json!({"leadId":project})),
        authority_before,
        "project authority is preserved across a director conversation rotation"
    );

    let first_manifest = launch_manifest(&world, &id, 1);
    let fresh_manifest = launch_manifest(&world, &id, 2);
    let old_session = pi_session(&first_manifest);
    let fresh_session = pi_session(&fresh_manifest);
    assert!(old_session.is_absolute() && fresh_session.is_absolute());
    assert_ne!(
        old_session, fresh_session,
        "fresh uses a distinct Pi session"
    );
    assert_eq!(old_session.parent(), fresh_session.parent());
    assert_eq!(first_manifest["cwd"], fresh_manifest["cwd"]);
    assert_eq!(fresh_manifest["cwd"], root["cwd"]);
    assert_eq!(
        prompt_frames(&world, &id, 1),
        vec![json!({"type":"prompt","message":OLD_PROMPT,"streamingBehavior":"steer"})]
    );
    assert!(
        prompt_frames(&world, &id, 2).is_empty(),
        "fresh must not send the slash command or an invented summary to Pi"
    );
    let page = current_transcript(&mut owner, &id);
    assert_eq!(page["conversationGeneration"], 1);
    assert_eq!(page["entries"], json!([]));

    // A second owner TUI must observe the same replacement General without
    // creating a peer director, changing identity, or restoring archived rows.
    for (label, tui) in [("first", &mut first), ("second", &mut second)] {
        tui.wait_for(
            &format!("{label} client sees only the fresh conversation"),
            WAIT,
            |t| addressed_to(t, DIRECTOR) && t.shown("no messages yet") && !t.shown(OLD_REPLY),
        );
    }
    assert_eq!(
        world
            .rows()
            .iter()
            .filter(|row| row["role"] == "director")
            .count(),
        1
    );

    // Force both live clients through a real daemon reconnect. Restart is not
    // a reason to relaunch or renumber the new conversation automatically.
    world.kill_daemon();
    let _ = fs::remove_file(world.runtime().join("demid.sock"));
    first.wait_for("first TUI sees daemon disconnection", WAIT, |t| {
        t.shown("reconnecting")
    });
    second.wait_for("second TUI sees daemon disconnection", WAIT, |t| {
        t.shown("reconnecting")
    });
    world.start_daemon(&[]);
    let restarted = world.until(DIRECTOR, "interrupted after daemon restart", |row| {
        row["lifecycle"]["state"] == "interrupted"
    });
    assert_eq!(restarted["id"], id);
    assert_eq!(restarted["conversation"], root["conversation"]);
    assert!(world.agent_dir(&id).join("launch.2.json").is_file());
    assert!(
        !world.agent_dir(&id).join("launch.3.json").exists(),
        "reconnect must not auto-launch or replay the archived conversation"
    );
    for (label, tui) in [("first", &mut first), ("second", &mut second)] {
        tui.wait_for(
            &format!("{label} client rehydrates the same fresh General"),
            WAIT,
            |t| {
                addressed_to(t, DIRECTOR)
                    && t.shown("interrupted")
                    && !t.shown("reconnecting")
                    && !t.shown(OLD_REPLY)
            },
        );
    }
    owner = world.client();
    assert_eq!(current_transcript(&mut owner, &id)["entries"], json!([]));
    assert!(first.quit().success());
    assert!(second.quit().success());
}

#[test]
fn fresh_rpc_is_cli_refused_and_new_is_refused_outside_general() {
    let (world, mut owner, id) = world_with_old_history();
    let before = conversation(&mut owner, &id);
    let params = json!({
        "id":id,
        "name":DIRECTOR,
        "expected":before,
        "operationId":CLI_OPERATION_ID
    });

    // The raw method is not an owner-CLI mutation. A plausible current fence
    // and canonical operation ID must still produce a no-effect refusal.
    let mut cli = world.client();
    let error = cli.request("director.fresh", params).unwrap_err();
    assert_eq!(error["code"], RpcError::REFUSED, "{error}");
    assert_eq!(error["noEffect"], "refused", "{error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.to_ascii_lowercase().contains("tui")),
        "CLI refusal should name the required owner TUI: {error}"
    );
    assert_eq!(conversation(&mut owner, &id), before);
    assert!(!world.agent_dir(&id).join("launch.2.json").exists());

    let mut director_client = world.agent_client(&id);
    let project = director_client.id(
        "agents.spawn",
        json!({"role":"worker","cwd":world.path("work"),"name":"Atlas"}),
    );
    world.idle("Atlas");
    let mut tui = open_general(&world, 28, 80);
    tui.key(b" w");
    tui.wait_for("project desk shows the non-General target", WAIT, |t| {
        t.shown("Project desk") && t.shown("› General")
    });
    tui.key(b"j");
    tui.wait_for("Atlas is selected in the Desk", WAIT, |t| {
        t.screen_rows()
            .iter()
            .any(|row| row.starts_with('›') && row.contains("Atlas"))
    });
    tui.key(b"\r");
    tui.wait_for("Atlas overview", WAIT, |t| t.shown("Atlas / Overview"));
    tui.key(b" pl");
    tui.wait_for("Atlas project chat", WAIT, |t| addressed_to(t, "Atlas"));
    tui.send(b"i/new\r");
    tui.wait_for("non-General /new refusal preserves the draft", WAIT, |t| {
        t.shown("/new is only available in owner General · draft kept") && t.inserting("/new")
    });
    assert!(!tui.shown("Fresh conversation"));
    assert_eq!(conversation(&mut owner, &id), before);
    assert_eq!(world.row("Atlas")["id"], project);
    assert!(!world.agent_dir(&id).join("launch.2.json").exists());
    assert_eq!(
        prompt_frames(&world, &id, 1),
        vec![json!({"type":"prompt","message":OLD_PROMPT,"streamingBehavior":"steer"})],
        "a refused non-General command must not become additional director input"
    );
    assert!(tui.quit().success());
}

fn control_frames(world: &World, id: &str, launch: u32, direction: &str) -> Vec<Value> {
    fs::read_to_string(world.agent_dir(id).join(format!("events.{launch}.log")))
        .unwrap()
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            (fields.nth(1)? == direction).then(|| serde_json::from_str(fields.nth(1)?).ok())?
        })
        .collect()
}

fn world_with_gated_fresh() -> (World, Client, String, TuiPty, TuiPty) {
    let mut world = World::sandbox();
    world.config(format!("[director]\nname = '{DIRECTOR}'\n"));
    world.delay_pi_exit();
    world.expect_case("director", vec![pi_text_exchange(OLD_PROMPT, OLD_REPLY)]);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let id = ensure_director(&mut owner);
    owner.idle(&id);
    owner.ok("agents.send", json!({"id":id,"text":OLD_PROMPT}));
    owner.idle(&id);
    let mut first = open_general(&world, 26, 120);
    let mut second = open_general(&world, 26, 120);
    for tui in [&mut first, &mut second] {
        tui.wait_for("old General transcript", WAIT, |t| t.shown(OLD_REPLY));
    }
    open_review_with_repeats(&mut first);
    submit_fresh_with_released_enter(&mut first);
    assert!(common::wait(|| world.path("home/shutting-down").exists()));
    assert_eq!(conversation(&mut owner, &id)["generation"], 0);
    (world, owner, id, first, second)
}

fn replacement_state(world: &World, id: &str) -> (Vec<Value>, Value) {
    let old = pi_session(&launch_manifest(world, id, 1));
    let stem = old.file_stem().unwrap().to_str().unwrap();
    let mut telemetry = common::pi_telemetry().as_array().unwrap().clone();
    let mut state = telemetry.remove(0);
    state["emit"][0]["reply"]["data"]["sessionFile"] =
        json!(old.with_file_name(format!("{stem}.fresh-1.jsonl")));
    (telemetry, state)
}

fn unbound_tui_client(world: &World) -> Client {
    let mut client = Client::connect(&world.runtime().join("demid.sock"));
    client.ok(
        "hello",
        json!({"client":"tui","protocolVersion":PROTOCOL_VERSION}),
    );
    client
}

fn assert_conversation_refusal(error: Value) {
    assert_eq!(error["code"], RpcError::REFUSED, "{error}");
    assert_eq!(error["noEffect"], "refused", "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("conversation changed"),
        "{error}"
    );
}

#[test]
fn adjacent_writer_stale_name_cannot_label_replacement_general() {
    const OLD_LABEL: &str = "label for previous conversation";
    const NEW_LABEL: &str = "current General label";
    let (mut world, mut owner, id, mut first, mut second) = world_with_gated_fresh();
    let (telemetry, initial_state) = replacement_state(&world, &id);
    let mut named_state = initial_state.clone();
    named_state["emit"][0]["reply"]["data"]["sessionName"] = json!(OLD_LABEL);
    let mut new_state = initial_state.clone();
    new_state["emit"][0]["reply"]["data"]["sessionName"] = json!(NEW_LABEL);
    // Only launch 2 can accept these names. Its initial state has neither.
    world.scripted_role("director", json!({"reusable":telemetry,"cases":[
        [initial_state],
        [
            {"expect":{"type":"set_session_name","name":OLD_LABEL},"emit":[{"reply":{"success":true}}]},
            named_state
        ],
        [
            {"expect":{"type":"set_session_name","name":NEW_LABEL},"emit":[{"reply":{"success":true}}]},
            new_state
        ]
    ]}));
    second.send(format!("i/name {OLD_LABEL}").as_bytes());
    second.wait_for("old conversation name draft", WAIT, |t| {
        t.inserting(&format!("/name {OLD_LABEL}")) && t.shown(OLD_REPLY)
    });
    submit_fresh_with_released_enter(&mut second);
    second.wait_for("rename submitted during old writer exit", WAIT, |t| {
        t.shown(&format!("Updating {DIRECTOR}'s session name")) && t.shown(OLD_REPLY)
    });
    assert_eq!(conversation(&mut owner, &id)["generation"], 0);
    assert!(!world.agent_dir(&id).join("launch.2.json").exists());
    fs::write(world.path("home/finish"), "").unwrap();
    wait_for_generation(&mut first, &mut owner, &id, 1);
    wait_for_generation(&mut second, &mut owner, &id, 1);
    second.wait_for("stale rename is visibly refused", WAIT, |t| {
        t.shown(&format!("Name {DIRECTOR} refused")) && t.shown("conversation changed")
    });
    // The row can arrive before the mutation receipt. Check the actual writer.
    let old = control_frames(&world, &id, 1, "i");
    let replacement = control_frames(&world, &id, 2, "i");
    let rename = replacement.iter().find(|f| f["type"] == "set_session_name");
    let receipts = control_frames(&world, &id, 2, "o");
    let confirmed = rename.is_some_and(|request| {
        receipts.iter().any(|receipt| {
            receipt["id"] == request["id"]
                && receipt["command"] == "set_session_name"
                && receipt["success"] == true
        })
    });
    let named_state = receipts
        .iter()
        .any(|f| f["data"]["sessionName"] == OLD_LABEL);
    let distinct_sessions = pi_session(&launch_manifest(&world, &id, 1))
        != pi_session(&launch_manifest(&world, &id, 2));
    assert!(distinct_sessions);
    assert!(!old.iter().any(|f| f["type"] == "set_session_name"));
    assert!(
        rename.is_none(),
        "an old /name reached replacement Pi: {rename:?}; native ack={confirmed}, named get_state={named_state}"
    );
    assert_conversation_refusal(
        unbound_tui_client(&world)
            .request(
                "agents.control",
                json!({"id":id,"action":{"kind":"set_session_name","data":{"name":OLD_LABEL}}}),
            )
            .unwrap_err(),
    );

    second.key(ESC);
    second.send(format!("i/name {NEW_LABEL}").as_bytes());
    second.wait_for("current name draft", WAIT, |t| {
        t.inserting(&format!("/name {NEW_LABEL}"))
    });
    submit_fresh_with_released_enter(&mut second);
    second.wait_for("current name confirmed", WAIT, |t| {
        t.shown(&format!("Updated {DIRECTOR}'s session name to {NEW_LABEL}"))
    });
    let names = control_frames(&world, &id, 2, "i")
        .into_iter()
        .filter(|f| f["type"] == "set_session_name")
        .map(|f| f["name"].clone())
        .collect::<Vec<_>>();
    assert_eq!(names, [json!(NEW_LABEL)]);
    assert!(first.quit().success());
    assert!(second.quit().success());
    world.stop_daemon();
}

#[test]
fn adjacent_writer_stale_controls_cannot_change_replacement_general() {
    const INSTRUCTIONS: &str = "summarize the previous conversation only";
    let (mut world, mut owner, id, mut first, mut second) = world_with_gated_fresh();
    let (mut telemetry, state) = replacement_state(&world, &id);
    // If a stale command reaches launch 2, let the fake Pi actually accept
    // it. A fixture mismatch must not be mistaken for an admission refusal.
    telemetry.push(state);
    world.scripted_role(
        "director",
        json!({"reusable":telemetry,"cases":[
            [{"expect":{"type":"set_thinking_level","level":"high"},"emit":[{"reply":{"success":true}}]}],
            [{"expect":{"type":"compact","customInstructions":INSTRUCTIONS},"emit":[{"reply":{"success":true,"data":{"tokensBefore":10,"estimatedTokensAfter":2}}}]}]
        ]}),
    );

    let generation = conversation(&mut owner, &id)["generation"].clone();
    assert_eq!(generation, 0);
    let mut stale = Client::connect(&world.runtime().join("demid.sock"));
    stale.ok(
        "hello",
        json!({"client":"tui","protocolVersion":demi_protocol::PROTOCOL_VERSION}),
    );
    for (request, method, params) in [
        (
            60,
            "agents.configure",
            json!({"id":id,"conversationGeneration":generation,"thinking":"high"}),
        ),
        (
            61,
            "agents.compact",
            json!({"id":id,"conversationGeneration":generation,"instructions":INSTRUCTIONS}),
        ),
        // Presence is handled on the connection itself after it has read
        // both controls. The gated writer is still exiting at this point.
        (62, "tui.presence", json!({"visible":false})),
    ] {
        writeln!(
            stale.w,
            "{}",
            json!({"jsonrpc":"2.0","id":request,"method":method,"params":params})
        )
        .unwrap();
    }
    let barrier = stale.line().expect("presence receipt while Fresh is gated");
    assert_eq!(
        barrier["id"], 62,
        "control completed before Fresh: {barrier}"
    );
    assert!(barrier.get("result").is_some(), "{barrier}");
    assert_eq!(conversation(&mut owner, &id)["generation"], generation);
    assert!(!world.agent_dir(&id).join("launch.2.json").exists());
    fs::write(world.path("home/finish"), "").unwrap();

    let mut replies = Vec::new();
    for _ in 0..2 {
        let reply = stale.line().expect("generation-fenced control receipt");
        let error = reply
            .get("error")
            .unwrap_or_else(|| panic!("stale control was not refused: {reply}"));
        assert_conversation_refusal(error.clone());
        replies.push(reply["id"].as_u64().expect("RPC reply id"));
    }
    replies.sort_unstable();
    assert_eq!(replies, [60, 61]);
    wait_for_generation(&mut first, &mut owner, &id, 1);
    wait_for_generation(&mut second, &mut owner, &id, 1);
    let calls = control_frames(&world, &id, 2, "i");
    assert!(
        !calls.iter().any(|frame| matches!(
            frame["type"].as_str(),
            Some("set_thinking_level" | "compact")
        )),
        "a stale control reached replacement Pi: {calls:?}"
    );
    assert!(first.quit().success());
    assert!(second.quit().success());
    world.stop_daemon();
}

fn active_prompt(message: &str) -> Value {
    json!({
        "expect":{"type":"prompt","message":message,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":message}]}}}
        ]
    })
}

fn abort_turn() -> [Value; 2] {
    [
        json!({"expect":{"type":"clear_queue"},"emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]}),
        json!({"expect":{"type":"abort"},"emit":[{"record":{"type":"agent_settled","aborted":true}},{"reply":{"success":true}}]}),
    ]
}

#[test]
fn adjacent_writer_stale_interrupt_cannot_abort_independently_started_replacement_turn() {
    const NEW_PROMPT: &str = "current director turn from a separate CLI";
    const NEXT_PROMPT: &str = "next director turn for deliberate direct interrupt";
    const WORKER_PROMPT: &str = "active subordinate to test mixed generations";
    let (mut world, mut owner, id, mut first, mut second) = world_with_gated_fresh();
    world.expect_case("director", vec![active_prompt(NEW_PROMPT)]);
    let [clear, abort] = abort_turn();
    world.expect_case(
        "director",
        vec![
            clear.clone(),
            abort.clone(),
            active_prompt(NEXT_PROMPT),
            clear,
            abort,
        ],
    );
    let [clear, mut abort] = abort_turn();
    // The worker acknowledges the request without settling in this journey.
    // No child result delivery can start another director turn here.
    abort["emit"] = json!([{"reply":{"success":true}}]);
    world.expect_case("worker", vec![active_prompt(WORKER_PROMPT), clear, abort]);
    // The explicit CLI send is addressed to the stable director ID, with
    // intentional latest-conversation semantics (no observed generation).
    let mut cli = world.client();
    writeln!(
        cli.w,
        "{}",
        json!({"jsonrpc":"2.0","method":"agents.send","id":60,"params":{"id":id,"text":NEW_PROMPT}})
    )
    .unwrap();
    cli.r
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(150)))
        .unwrap();
    assert!(cli.line().is_none(), "CLI send did not wait behind Fresh");
    cli.r.get_ref().set_read_timeout(Some(WAIT)).unwrap();
    second.send(b"\x03");
    second.wait_for("Ctrl+C submitted against the old conversation", WAIT, |t| {
        t.shown(&format!("Interrupting {DIRECTOR}")) && t.shown(OLD_REPLY)
    });
    assert_eq!(conversation(&mut owner, &id)["generation"], 0);
    assert!(!world.agent_dir(&id).join("launch.2.json").exists());
    fs::write(world.path("home/finish"), "").unwrap();
    let sent = cli.line().expect("separate CLI prompt receipt");
    assert_eq!(sent["id"], 60);
    assert_eq!(sent["result"], "sent", "{sent}");
    owner.until(&id, "replacement launched", |row| {
        row["conversation"]["generation"] == 1 && row["conversation"]["launch"] == 2
    });
    second.wait_for(
        "old interrupt settles without touching the new turn",
        WAIT,
        |t| {
            t.shown(NEW_PROMPT)
                && !t.shown(OLD_REPLY)
                && t.shown(&format!("Interrupt {DIRECTOR} refused"))
                && t.shown("conversation changed")
        },
    );
    let replacement = control_frames(&world, &id, 2, "i");
    let relevant: Vec<_> = replacement
        .iter()
        .filter_map(|f| {
            f["type"]
                .as_str()
                .filter(|kind| matches!(*kind, "prompt" | "clear_queue" | "abort"))
        })
        .collect();
    let aborted_started_turn = control_frames(&world, &id, 2, "o")
        .iter()
        .filter_map(|f| {
            f["type"].as_str().and_then(|kind| match kind {
                "agent_start" => Some("start"),
                "agent_settled" if f["aborted"] == true => Some("aborted"),
                _ => None,
            })
        })
        .collect::<Vec<_>>()
        == ["start", "aborted"];
    assert_eq!(
        relevant,
        ["prompt"],
        "stale Ctrl+C reached replacement Pi after independent send; simulated turn aborted={aborted_started_turn}"
    );
    assert_eq!(owner.row(&id)["status"], "thinking");
    let mut unbound = unbound_tui_client(&world);
    for params in [json!({"id":id}), json!({"id":id,"requireEligible":true})] {
        assert_conversation_refusal(unbound.request("agents.interrupt", params).unwrap_err());
    }

    // A current Tree review includes the generation-1 director and its
    // generation-0 child. Neither generation can substitute for the other.
    let child = world
        .agent_client(&id)
        .spawn_named(&world.path("work"), WORKER_PROMPT, "Beacon");
    owner.until(&child, "worker active", |row| row["status"] == "thinking");
    second.wait_for("child appears in current director tree", WAIT, |t| {
        t.shown("1 worker")
    });
    second.send(b" tx");
    second.wait_for("review of the current Tree Interrupt", WAIT, |t| {
        t.shown(&format!("Interrupt tree at {DIRECTOR}"))
            && t.shown("Enter interrupt")
            && t.shown("2 candidate(s), 0 skipped")
    });
    submit_fresh_with_released_enter(&mut second);
    second.wait_for(
        "current mixed-generation Tree Interrupt receipt",
        WAIT,
        |t| t.shown("2 of 2 requested, 0 skipped"),
    );
    owner.idle(&id);
    assert!(
        control_frames(&world, &child, 1, "i")
            .iter()
            .any(|f| f["type"] == "abort")
    );
    let skipped = unbound
        .request("agents.interrupt", json!({"id":id,"requireEligible":true}))
        .unwrap_err();
    assert_eq!(skipped["code"], RpcError::NOT_ELIGIBLE, "{skipped}");

    // Unlike the stale Ctrl+C above, an explicit Ctrl+C in current General
    // must reach launch 2 after it displays the new active turn.
    owner.ok("agents.send", json!({"id":id,"text":NEXT_PROMPT}));
    second.wait_for("current direct interrupt target", WAIT, |t| {
        t.shown(NEXT_PROMPT)
    });
    second.send(b"\x03");
    second.wait_for("current Ctrl+C receipt", WAIT, |t| {
        t.shown(&format!("Interrupt requested for {DIRECTOR}"))
    });
    owner.idle(&id);
    let aborted = |id, launch| {
        control_frames(&world, id, launch, "o")
            .into_iter()
            .filter(|f| f["type"] == "agent_settled" && f["aborted"] == true)
            .count()
    };
    assert_eq!(aborted(&id, 2), 2);
    assert!(first.quit().success());
    assert!(second.quit().success());
    world.stop_daemon();
}
