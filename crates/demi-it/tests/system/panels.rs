//! Native panel journey through the built owner TUI, real daemon and scripted
//! Pi. The panel bridge below only projects fake data and records decisions.

use std::fs;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use crate::{common, pty};
use common::{Client, World};
use pty::TuiPty;

const INVOCATION: &str = "inventory";
const ROUTE: &str = "synthetic-route";
const INSTANCE: &str = "synthetic-instance";

fn action() -> Value {
    json!({"actionRef":"enable-beta", "label":"Enable beta", "disabledReason":null,"direct":true})
}

fn view(rev: u32, state: &str, job: &Option<Value>) -> Value {
    let mut rows = vec![
        json!({"id":"alpha","group":"Examples","label":"Alpha component","state":"Inactive","details":[],"actions":[]}),
        json!({"id":"beta","group":"Examples","label":"Beta component","state":state,"details":[],"actions":[action(),{"actionRef":"row-refresh","label":"Refresh item","key":"R"},{"actionRef":"row-auth","label":"Authorize","key":"A"}]}),
    ];
    if state == "Enabled" {
        rows.extend((1..=16).map(|i|json!({"id":format!("extra-{i}"),"label":format!("Extra item {i:02}"),"details":[],"actions":[]})));
    }
    if state == "Pruned" {
        rows.truncate(1);
    }
    if state == "Cleared" {
        rows.clear();
    }
    json!({"kind":"view","view":{
        "instance":INSTANCE,"rev":rev,"title":"Synthetic inventory","summary":"Fixture only",
        "rows":rows,"actions":[{"actionRef":"clear","label":"Clear all","key":"C"},{"actionRef":"prune","label":"Remove completed","key":"D"}],"job":job
    }})
}

fn start_bridge(mut bridge: Client, observed: Arc<Mutex<Vec<Value>>>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut job = None;
        let mut rev = 1u32;
        let mut state = "Inactive";
        let mut prepared = None;
        while let Some(message) = bridge.note() {
            assert_eq!(message["method"], "bridge.panel", "{message}");
            let params = &message["params"];
            assert_eq!(params["launch"], 1);
            let op = &params["op"];
            observed.lock().unwrap().push(op.clone());
            let mut settle = None;
            let reply = match op["kind"].as_str().unwrap() {
                "catalog" => {
                    assert!(params.get("grants").is_none());
                    json!({"kind":"catalog","routes":[{
                        "invocation":INVOCATION,"route":ROUTE
                    }]})
                }
                "open" => {
                    assert_eq!(op["route"], ROUTE);
                    view(rev, state, &job)
                }
                "read" => {
                    assert_eq!(op["instance"], INSTANCE);
                    view(rev, state, &job)
                }
                "prepare" => {
                    assert_eq!(op["instance"], INSTANCE);
                    assert_eq!(op["rev"], rev);
                    let action = op["actionRef"].as_str().unwrap();
                    let plan = format!("plan-{rev}-{action}");
                    assert!(
                        prepared
                            .replace((plan.clone(), action.to_owned()))
                            .is_none(),
                        "previous plan was not consumed"
                    );
                    json!({"kind":"prepared","prepared":{
                        "instance":INSTANCE,"rev":rev,"plan":plan,"review":{
                            "change":"Internal fixture plan","location":"Current session"
                        }
                    }})
                }
                "apply" => {
                    let (plan, action) = prepared.take().expect("one Apply per Prepare");
                    assert_eq!(op["instance"], INSTANCE);
                    assert_eq!(op["plan"], plan);
                    state = match action.as_str() {
                        "row-refresh" => "Refreshed",
                        "row-auth" => "Authorized",
                        "enable-beta" => "Enabled",
                        "clear" => "Cleared",
                        "prune" => "Pruned",
                        _ => panic!("unknown action"),
                    };
                    rev += 1;
                    let id = params["job"].as_str().unwrap().to_owned();
                    let running = action == "enable-beta";
                    let phase = if running { "working" } else { "succeeded" };
                    job = Some(json!({"job":id,"phase":phase,"canCancel":running}));
                    if !running {
                        settle = Some((id, "succeeded"));
                    }
                    json!({"kind":"job","job":job})
                }
                "cancelJob" => {
                    let prev = job.as_ref().unwrap();
                    assert_eq!(op["instance"], INSTANCE);
                    assert_eq!(prev["job"], op["job"]);
                    assert_eq!(prev["canCancel"], true);
                    let id = op["job"].as_str().unwrap().to_owned();
                    job = Some(json!({"job":id,"phase":"cancelled","canCancel":false}));
                    settle = Some((id, "cancelled"));
                    json!({"kind":"job","job":job})
                }
                "close" => json!({"kind":"closed"}),
                _ => panic!("unexpected panel operation: {op}"),
            };
            bridge.ok(
                "bridge.panelReply",
                json!({"token":params["token"],"reply":reply}),
            );
            if let Some((job, phase)) = settle {
                bridge.ok("bridge.panelSettle", json!({"job":job,"phase":phase}));
            }
        }
    })
}

fn shown(tui: &mut TuiPty, text: &str) {
    tui.wait_for(text, Duration::from_secs(8), |tui| tui.shown(text));
}

fn director_general(tui: &mut TuiPty) {
    tui.wait_for("director General", Duration::from_secs(8), |t| {
        t.shown("General") && t.shown("To director  ")
    });
}

fn world_with_stock_command(source: &str) -> (World, Client, String) {
    let mut world = World::sandbox();
    let entry = world.path("synthetic.ts");
    let mut telemetry = common::pi_telemetry();
    let command = telemetry
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|step| step["expect"]["type"] == "get_commands")
        .unwrap();
    command["emit"][0]["reply"]["data"]["commands"] = json!([{
        "name":INVOCATION, "description":"Inventory fixture", "source":source,
        "sourceInfo":{"path":entry,"scope":"user","origin":"top-level","source":"fixture"}
    }]);
    world.scripted_role("director", json!({"reusable":telemetry, "cases":[[common::pi_text_exchange("/inventory","Stock command was sent")]]}));
    world.start_daemon(&[]);

    let mut cli = world.client();
    let director = common::ensure_director(&mut cli);
    cli.idle(&director);
    assert!(
        cli.request(
            "panel.call",
            json!({"agentId":director,"op":{"kind":"catalog"}})
        )
        .is_err()
    );
    (world, cli, director)
}

fn same_history_row(current: &str, prior: &str) -> bool {
    // Connection feedback may cover the right edge before the panel opens.
    fn history_without_toast(row: &str) -> &str {
        let row = row.trim_end();
        row.strip_suffix("Connected").unwrap_or(row).trim_end()
    }
    current.contains("visible history row")
        && history_without_toast(current) == history_without_toast(prior)
}

fn owner_journey(narrow: bool, toggle: bool) {
    let (mut world, mut cli, director) = world_with_stock_command("extension");
    let mut bridge = Client::connect(&world.runtime().join("demid.sock"));
    bridge.ok(
        "hello",
        json!({"client":"bridge", "protocolVersion":demi_protocol::PROTOCOL_VERSION,
        "agentId":director, "panelLaunch":1}),
    );
    let observed = Arc::new(Mutex::new(Vec::<Value>::new()));
    let peer = start_bridge(bridge, observed.clone());
    // Fill the real transcript with distinguishable rows. Opening a popup
    // must cover its own cells, not replace or reflow the transcript.
    let transcript = (1..=32)
        .map(|n| format!("visible history row {n:02}"))
        .collect::<Vec<_>>()
        .join("  \n"); // Markdown hard breaks: every history row is identifiable.
    world.expect_case(
        "director",
        vec![common::pi_text_exchange("seed popup history", &transcript)],
    );
    cli.ok(
        "agents.send",
        json!({"id":director,"text":"seed popup history"}),
    );
    let (rows, columns) = if narrow { (14, 58) } else { (28, 100) };
    let mut tui = TuiPty::spawn(&world, rows, columns, &[("TERM", "xterm-256color")]);
    director_general(&mut tui);
    tui.send(b"i");
    tui.wait_for(
        "active composer below latest history",
        Duration::from_secs(8),
        |t| t.cursor_cell().is_some() && t.shown("visible history row 32"),
    );
    let before = tui.screen_rows();
    tui.send(b"/inventory");
    shown(&mut tui, "Open native panel");
    let picker = tui.screen_rows();
    let picker_border = picker
        .iter()
        .position(|l| l.contains("└") && l.contains("┘") && l.contains("──"))
        .expect("slash picker bottom");
    tui.send(b"\r");
    shown(&mut tui, "Synthetic inventory");
    shown(&mut tui, "Alpha component");
    let lines = tui.screen_rows();
    let top = lines
        .iter()
        .position(|l| l.contains("Synthetic inventory"))
        .unwrap();
    let bottom = lines
        .iter()
        .position(|l| l.contains("/inventory") && !l.contains("Synthetic inventory"))
        .unwrap();
    assert!(
        top > 0 && bottom > top && bottom < lines.len() - 1,
        "{}",
        tui.screen()
    );
    assert!(lines[top].starts_with("Synthetic inventory · ↓/Enter browse"));
    assert!(
        lines[top].ends_with('─'),
        "panel has a labelled rule: {}",
        tui.screen()
    );
    assert!(
        lines[..top]
            .iter()
            .zip(&before)
            .any(|(l, b)| same_history_row(l, b)),
        "history above popup: {}",
        tui.screen()
    );
    assert_eq!(
        picker_border,
        top + 3,
        "same bottom anchor; rule + filter + two rows: {}",
        tui.screen()
    );
    assert!(lines[picker_border].starts_with("Beta component"));
    let composer_rule = picker[picker_border + 1].clone();
    assert!(
        !composer_rule.contains("director")
            && !composer_rule.contains("idle")
            && composer_rule.ends_with('─'),
        "composer rule repeats the current recipient/state: {composer_rule:?}"
    );
    assert_eq!(
        lines[picker_border + 1],
        composer_rule,
        "panel moved the composer"
    );
    assert!(tui.shown("Esc panel close"));
    assert!(
        lines[..top]
            .iter()
            .any(|line| line.starts_with("To director  "))
    );
    assert!(lines[..top].iter().any(|line| line.contains("General")));
    assert!(!tui.shown("Project desk") && !tui.shown("Space · Leader"));
    assert!(tui.cursor_cell().is_some(), "filter is immediately active");
    if toggle {
        tui.key(b"RA ");
        shown(&mut tui, "Filter: RA ");
        tui.send(b"\x7f\x7f\x7fbeta ");
        shown(&mut tui, "Filter: beta ");
        let (row, _) = tui.cursor_cell().expect("filter has a terminal cursor");
        assert!(usize::from(row) > top && usize::from(row) < bottom);
        assert!(
            observed
                .lock()
                .unwrap()
                .iter()
                .all(|op| op["kind"] != "prepare")
        );
        tui.send(b"\x7f\x1b[B");
        shown(&mut tui, "Space: Enable beta");
        assert!(tui.cursor_cell().is_none());
        shown(&mut tui, "R: Refresh item");
        shown(&mut tui, "A: Authorize");
        for (key, result) in [(b"R", "Refreshed"), (b"A", "Authorized"), (b" ", "Enabled")] {
            tui.key(key);
            shown(&mut tui, &format!("Beta component · {result}"));
            assert!(tui.shown("Filter: beta") && !tui.shown("Alpha component"));
            assert!(
                !tui.shown("[Cancel]")
                    && !tui.shown("[Apply]")
                    && !tui.shown("Internal fixture plan")
            );
        }
        shown(&mut tui, "Cancel operation");
        tui.key(b"c");
        assert!(common::wait(|| observed
            .lock()
            .unwrap()
            .iter()
            .any(|op| op["kind"] == "cancelJob")));
        // The reply returns the panel to List. Wait for the owner-visible
        // cancellation before starting a new filter edit.
        shown(&mut tui, "Operation cancelled");
        // The enabled inventory now exceeds a viewport. Navigate to the
        // bottom without typing an action or losing the popup's anchor.
        tui.key(b"/\x7f\x7f\x7f\x7f\r");
        tui.key(b"jjjjjjjjjjjjjjjjjj");
        shown(&mut tui, "Extra item 16");
        assert!(!tui.shown("Extra item 01") && !tui.shown("Beta component"));
        let window = tui.screen_rows();
        if narrow {
            let panel_top = window
                .iter()
                .position(|line| line.contains("Synthetic inventory"))
                .unwrap();
            assert!(
                window[..panel_top]
                    .iter()
                    .zip(&before)
                    .any(|(now, prior)| same_history_row(now, prior)),
                "long popup covered the transcript: {}",
                tui.screen()
            );
        }
        assert_eq!(
            window[picker_border + 1],
            composer_rule,
            "long panel moved the composer"
        );
        assert!(!window[picker_border].trim().is_empty());
        assert!(window.iter().filter(|l| l.contains("Extra item")).count() <= 8);
    } else {
        tui.key(b"CD"); // both are literal while filtering
        shown(&mut tui, "Filter: CD");
        tui.key(b"\x7f\x7f\r"); // Enter only leaves filter edit
        shown(&mut tui, "C: Clear all");
        shown(&mut tui, "D: Remove completed");
        assert!(!tui.shown("Tab: action") && !tui.shown("Enter: Clear all"));
        tui.key(b" \t\x1b[Z\x1b[D\x1b[C\r"); // no action selection, Enter dispatch or row toggle
        assert!(
            observed
                .lock()
                .unwrap()
                .iter()
                .all(|op| op["kind"] != "prepare" && op["kind"] != "apply")
        );
        tui.key(b"D");
        tui.wait_for("only unfinished row remains", Duration::from_secs(8), |t| {
            t.shown("Alpha component")
                && !t.shown("Beta component")
                && t.shown("Operation succeeded")
        });
        shown(&mut tui, "C: Clear all");
        tui.key(b"C");
        shown(&mut tui, "No matching rows");
        assert!(
            !tui.shown("[Cancel]") && !tui.shown("[Apply]") && !tui.shown("Internal fixture plan")
        );
    }
    let expected = if toggle {
        vec!["row-refresh", "row-auth", "enable-beta"]
    } else {
        vec!["prune", "clear"]
    };
    {
        let calls = observed.lock().unwrap();
        let effects: Vec<_> = calls
            .iter()
            .filter(|op| matches!(op["kind"].as_str(), Some("prepare" | "apply")))
            .collect();
        assert_eq!(effects.len(), expected.len() * 2);
        let (pairs, _) = effects.as_chunks::<2>();
        for ([prepare, apply], action) in pairs.iter().zip(expected) {
            assert_eq!(prepare["kind"], "prepare");
            assert_eq!(prepare["actionRef"], action);
            assert_eq!(apply["kind"], "apply");
        }
    }
    tui.key(pty::ESC);
    tui.wait_for("composer and draft restored", Duration::from_secs(8), |t| {
        !t.shown("Synthetic inventory") && t.shown("/inventory") && t.cursor_cell().is_some()
    });
    // The retained /inventory draft restores the ordinary slash picker.
    // Its smaller footprint must reveal the old transcript cells unaltered.
    assert!(
        (top..picker_border).any(|y| same_history_row(&tui.screen_rows()[y], &before[y])),
        "popup cleanup: {}",
        tui.screen()
    );
    tui.expect_signal_exit(nix::sys::signal::Signal::SIGTERM);
    assert_eq!(cli.idle(&director)["lifecycle"]["state"], "running");
    let journal = fs::read_to_string(world.agent_dir(&director).join("events.1.log")).unwrap();
    assert!(!journal.contains("Synthetic inventory"));
    assert!(!journal.contains("/inventory"));
    assert!(!journal.contains("enable-beta"));
    world.stop_daemon();
    peer.join().unwrap();
}

#[test]
fn owner_panel_toggles_with_one_space_and_preserves_wide_chat_layout() {
    owner_journey(false, true);
}
#[test]
fn owner_panel_toggles_with_one_space_and_preserves_narrow_chat_layout() {
    owner_journey(true, true);
}
#[test]
fn panel_wide_todo_keys_dispatch_once_and_navigation_never_applies() {
    owner_journey(false, false);
}

#[test]
fn a_panel_action_finishes_during_an_active_turn_without_disturbing_its_queued_follow_up() {
    const FIRST: &str = "hold this turn";
    const LATER: &str = "ordinary queued follow-up";
    let (mut world, mut cli, director) = world_with_stock_command("extension");
    let gate = world.pi_gate("keep chat active through panel Apply");
    let mut turn = common::pi_text_exchange(FIRST, "first turn finished");
    let output = turn["emit"].as_array_mut().unwrap();
    // Pi has acknowledged and started the turn. Keep the assistant reply
    // gated while the scripted peer continues handling owner requests.
    output.insert(3, json!({"wait":gate.path()}));
    output.push(json!({"record":{"type":"queue_update","steering":[],"followUp":[]}}));
    output.extend(
        common::pi_text_exchange(LATER, "follow-up completed")["emit"]
            .as_array()
            .unwrap()
            .iter()
            .skip(1)
            .cloned(),
    );
    world.expect_case("director",vec![turn,json!({
        "expect":{"type":"prompt","message":LATER,"streamingBehavior":"followUp"},
        "emit":[{"record":{"type":"queue_update","steering":[],"followUp":[LATER]}},{"reply":{"success":true,"data":{"disposition":"queued"}}}]
    })]);
    cli.ok("agents.send", json!({"id":director,"text":FIRST}));
    let release = gate.wait_for_peer();
    cli.until(&director, "first turn started", |r| {
        r["status"] == "thinking"
    });
    cli.ok(
        "agents.send",
        json!({"id":director,"text":LATER,"mode":"follow_up"}),
    );
    let before = cli.until(&director, "active chat with acknowledged follow-up", |r| {
        r["status"] == "thinking"
            && r["queued"][0]["text"] == LATER
            && r["queued"][0]["followUp"] == true
    });

    let mut bridge = Client::connect(&world.runtime().join("demid.sock"));
    bridge.ok("hello",json!({"client":"bridge","protocolVersion":demi_protocol::PROTOCOL_VERSION,"agentId":director,"panelLaunch":1}));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let peer = start_bridge(bridge, observed.clone());
    let mut tui = TuiPty::spawn(&world, 28, 100, &[("TERM", "xterm-256color")]);
    director_general(&mut tui);
    tui.send(b"i/inventory\r");
    shown(&mut tui, "Synthetic inventory");
    tui.send(b"beta\x1b[B");
    shown(&mut tui, "R: Refresh item");
    tui.key(b"R");
    shown(&mut tui, "Beta component · Refreshed");
    let during = cli.row(&director);
    assert_eq!(during["status"], "thinking");
    assert_eq!(during["queued"], before["queued"]);
    {
        let ops = observed.lock().unwrap();
        let effects: Vec<_> = ops
            .iter()
            .filter(|op| matches!(op["kind"].as_str(), Some("prepare" | "apply")))
            .collect();
        assert_eq!(effects.len(), 2);
        assert_eq!(effects[0]["actionRef"], "row-refresh");
        assert_eq!(effects[1]["kind"], "apply");
    }
    release.release();
    tui.key(pty::ESC);
    shown(&mut tui, "follow-up completed");
    cli.idle(&director);
    assert!(cli.row(&director)["queued"].is_null());
    tui.expect_signal_exit(nix::sys::signal::Signal::SIGTERM);
    world.stop_daemon();
    peer.join().unwrap();
}

#[test]
fn never_offered_extension_keeps_stock_pi_route_on_an_old_bridge() {
    let (world, mut cli, director) = world_with_stock_command("extension");
    // This is a legacy bridge hello, even though stock get_commands lists
    // the matching extension. The slash route cannot be promoted by name.
    let _legacy = world.agent_client(&director);
    let mut tui = TuiPty::spawn(&world, 28, 100, &[("TERM", "xterm-256color")]);
    director_general(&mut tui);
    tui.send(b"i/inventory\r");
    shown(&mut tui, "Stock command was sent");
    assert_eq!(cli.idle(&director)["lifecycle"]["state"], "running");
    assert!(!world.agent_dir(&director).join("events.2.log").exists());
    tui.expect_signal_exit(nix::sys::signal::Signal::SIGTERM);
}

#[test]
fn discovered_native_selection_after_bridge_loss_is_not_sent_as_a_prompt() {
    let (mut world, _, director) = world_with_stock_command("extension");
    let mut bridge = Client::connect(&world.runtime().join("demid.sock"));
    bridge.ok("hello",json!({"client":"bridge", "protocolVersion":demi_protocol::PROTOCOL_VERSION,"agentId":director,"panelLaunch":1}));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let peer = start_bridge(bridge, observed.clone());
    let mut tui = TuiPty::spawn(&world, 28, 100, &[("TERM", "xterm-256color")]);
    director_general(&mut tui);
    tui.send(b"i/invent");
    shown(&mut tui, "Open native panel");
    let _replacement = world.agent_client(&director);
    tui.send(b"ory\r");
    tui.wait_for("stale panel remains native", Duration::from_secs(8), |t| {
        t.shown("Native panel unavailable") || t.shown("Stale panel")
    });
    tui.expect_signal_exit(nix::sys::signal::Signal::SIGTERM);
    assert!(
        !fs::read_to_string(world.agent_dir(&director).join("events.1.log"))
            .unwrap()
            .contains("Stock command was sent")
    );
    assert!(!world.agent_dir(&director).join("events.2.log").exists());
    world.stop_daemon();
    peer.join().unwrap();
}

#[test]
fn unmatched_bridge_claim_does_not_reserve_an_ordinary_prompt_template() {
    let (mut world, _, director) = world_with_stock_command("prompt");
    let mut bridge = Client::connect(&world.runtime().join("demid.sock"));
    bridge.ok("hello",json!({"client":"bridge", "protocolVersion":demi_protocol::PROTOCOL_VERSION,"agentId":director,"panelLaunch":1}));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let peer = start_bridge(bridge, observed.clone());
    let mut tui = TuiPty::spawn(&world, 28, 100, &[("TERM", "xterm-256color")]);
    director_general(&mut tui);
    tui.send(b"i/inventory\r");
    shown(&mut tui, "Stock command was sent");
    tui.expect_signal_exit(nix::sys::signal::Signal::SIGTERM);
    assert!(
        observed
            .lock()
            .unwrap()
            .iter()
            .all(|op| op["kind"] == "catalog")
    );
    world.stop_daemon();
    peer.join().unwrap();
}
