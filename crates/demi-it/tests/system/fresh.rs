//! Owner General fresh-conversation journeys through the real CLI, daemon and
//! PTY TUI. Pi is a strict offline scripted peer; no provider is contacted.
use std::{fs, time::Duration};

use demi_protocol::daemon::RpcError;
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

fn normalized_screen(tui: &TuiPty) -> String {
    tui.screen_rows()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn fresh_body() -> String {
    format!(
        "Start a fresh conversation with {DIRECTOR}? Your director, projects and workers stay. Previous conversation history is archived. Shared discussion context starts fresh too. Future deliveries can still arrive."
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

fn conversation(owner: &mut Client, id: &str) -> Value {
    owner.ok("agents.get", json!({"id":id}))["row"]["conversation"].clone()
}

fn submit_fresh_with_released_enter(tui: &mut TuiPty) {
    // A kitty Enter release makes this a distinct physical press without
    // relying on timing a legacy byte-only terminal's repeat window.
    tui.send(&[ENTER_PRESS, ENTER_RELEASE].concat());
}

fn wait_for_generation(tui: &mut TuiPty, owner: &mut Client, id: &str, generation: u32) {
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

fn prompt_frames(world: &World, id: &str, launch: u32) -> Vec<Value> {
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
    tui_wire.ok("hello", json!({"client":"tui","protocolVersion":9}));
    for params in [
        json!({"id":id,"mode":"kill","conversationGeneration":0}),
        json!({"id":id,"mode":"kill"}),
    ] {
        // The explicit old review and a legacy v9 TUI submission without
        // an expectation both have proved no effect after rotation.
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
fn legacy_tui_stop_still_targets_an_ordinary_worker_after_relaunch() {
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
    tui_wire.ok("hello", json!({"client":"tui","protocolVersion":9}));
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
