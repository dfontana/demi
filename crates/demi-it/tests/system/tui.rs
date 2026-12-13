//! End-to-end TUI tests over portable Unix PTYs and a maintained VT100 parser.
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::Signal;
use serde_json::{Value, json};

use crate::{common, pty};
use common::{Client, WAIT, World};
use common::{pi_pid, process_alive};
use pty::{ScriptedPeer, TuiPty, kill_pid, terminal_mode, wait_for_world};

impl World {
    fn for_tui() -> Self {
        let mut world = Self::sandbox();
        fs::write(
            world.path("jj.toml"),
            "[user]\nname = \"TUI test\"\nemail = \"tui@example.invalid\"\n\n[snapshot]\nauto-update-stale = false\n",
        )
        .unwrap();
        world
            .extra_env
            .push(("TERM".into(), "xterm-256color".into()));
        world
    }
}

fn adversarial_world(mode: &str, rows: u16, cols: u16) -> (World, ScriptedPeer, TuiPty) {
    let world = World::socket_only();
    fs::write(
        world.path("jj.toml"),
        "[user]\nname = \"TUI fake test\"\nemail = \"tui@example.invalid\"\n\n[snapshot]\nauto-update-stale = false\n",
    )
    .unwrap();
    let peer = ScriptedPeer::start(&world, mode);
    let term = if mode.starts_with("graphics") {
        "xterm-kitty"
    } else {
        "xterm-256color"
    };
    let editor_state = world.path("rt/editor-state.txt");
    let editor = "sh -c 'stty -a > \"$PTY_EDITOR_STATE\"'";
    let mut env = vec![("EDITOR", "true"), ("TERM", term)];
    if mode == "backspace" {
        env.push(("EDITOR", editor));
        env.push(("PTY_EDITOR_STATE", editor_state.to_str().unwrap()));
    }
    let mut terminal = TuiPty::spawn_with_pixels(
        &world,
        rows,
        cols,
        if mode.starts_with("graphics") {
            1100
        } else {
            0
        },
        if mode.starts_with("graphics") { 560 } else { 0 },
        &env,
    );
    terminal.wait_for("TUI startup", Duration::from_secs(8), |t| {
        t.output_contains(b"\x1b[?2004h")
    });
    if mode == "feedback-panel-late" {
        // This catalog intentionally blocks the worker before transcript hydration.
        terminal.wait_for("initial row and gated catalog", WAIT, |t| {
            t.shown("to w1 ·") && peer.call_count("agents.commands") == 1
        });
    } else if !mode.starts_with("graphics") && mode != "hung" {
        terminal.wait_for("initial row and transcript fetch", WAIT, |t| {
            t.shown("w1") && peer.call_count("transcript.get") >= 1
        });
        assert!(
            !terminal.output_contains(b"\x1b_G"),
            "graphics probe on a non-kitty terminal"
        );
    }
    (world, peer, terminal)
}

fn pi_reply(expect: Value, data: Value) -> Value {
    json!({"expect":expect,"emit":[{"reply":{"success":true,"data":data}}]})
}

fn telemetry_except(excluded: &[&str]) -> Vec<Value> {
    common::pi_telemetry()
        .as_array()
        .unwrap()
        .iter()
        .filter(|exchange| !excluded.contains(&exchange["expect"]["type"].as_str().unwrap()))
        .cloned()
        .collect()
}

fn strict_pi_script(excluded: &[&str], cases: Vec<Vec<Value>>) -> Value {
    json!({"reusable":telemetry_except(excluded),"cases":cases})
}

fn state_case(model: &str) -> Vec<Value> {
    let (provider, id) = model.split_once('/').unwrap();
    vec![pi_reply(
        json!({"type":"get_state"}),
        json!({
            "model":{"provider":provider,"id":id},
            "thinkingLevel":"minimal",
            "isStreaming":false,
            "isCompacting":false,
            "pendingMessageCount":0
        }),
    )]
}

fn wait_shown(terminal: &mut TuiPty, text: &str) {
    terminal.wait_for(text, Duration::from_secs(8), |t| t.shown(text));
}

fn title_marker(count: usize) -> Vec<u8> {
    format!("\x1b]2;demi ({count})\x1b\\").into_bytes()
}

fn title_occurrences(terminal: &TuiPty, count: usize) -> usize {
    count_bytes(terminal.output(), &title_marker(count))
}

fn wait_for_title_update(terminal: &mut TuiPty, count: usize, previous: usize) {
    let marker = title_marker(count);
    terminal.wait_for(&format!("title reports inbox {count}"), WAIT, |t| {
        count_bytes(t.output(), &marker) > previous
    });
}

fn assert_terminal_restored(world: &World, terminal: &TuiPty) {
    assert!(
        terminal.output_contains(b"\x1b[?2004l"),
        "bracketed paste was not disabled"
    );
    assert!(
        terminal.output_contains(b"\x1b[?1049l"),
        "alternate screen was not restored"
    );
    assert!(
        terminal.output_contains(b"\x1b]2;\x1b\\"),
        "terminal title was not restored"
    );
    assert!(
        !terminal.output_contains(b"\x1b[?1049l\x1b[2J"),
        "normal screen was erased"
    );
    let mode = terminal_mode(world, &terminal.tty_name());
    let flags: Vec<_> = mode.split_whitespace().collect();
    assert!(
        flags.contains(&"icanon") && !flags.contains(&"-icanon"),
        "canonical mode not restored: {mode}"
    );
    assert!(
        flags.contains(&"echo") && !flags.contains(&"-echo"),
        "echo not restored: {mode}"
    );
}

fn quit_case(world: &World, terminal: &mut TuiPty) {
    let status = terminal.quit();
    assert!(status.success(), "TUI exited unsuccessfully: {status}");
    assert_terminal_restored(world, terminal);
}

fn count_bytes(bytes: &[u8], needle: &[u8]) -> usize {
    bytes
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

#[test]
fn closing_the_autostarting_tui_pty_mid_turn_keeps_the_same_daemon_and_pi_launch() {
    let world = World::for_tui();
    let prompt = "finish after my terminal disconnects";
    let reply = "turn finished after PTY disconnect";
    let gate = world.pi_gate("the TUI has disconnected before Pi can reply");
    let mut exchange = common::pi_text_exchange(prompt, reply);
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":gate.path()}));
    world.expect_case("director", vec![exchange]);
    let mut first = TuiPty::spawn(&world, 28, 110, &[]);
    first.wait_for("TUI autostarted daemon and director", WAIT, |t| {
        world.runtime().join("demid.sock").exists() && t.shown("to director ·")
    });
    let row = world.idle("director");
    let id = row["id"].as_str().unwrap();
    let daemon = world.daemon_pid().expect("autostarted daemon PID");
    let pi = pi_pid(&world, id, 1);
    assert!(world.agent_dir(id).join("launch.1.json").is_file());
    first.send(format!("i{prompt}\r").as_bytes());
    let hold = gate.wait_for_peer();
    first.wait_for("director thinking", WAIT, |t| t.shown("thinking"));
    first.hangup();

    let mut second = TuiPty::spawn(&world, 28, 110, &[]);
    second.wait_for("reconnected to in-flight turn", WAIT, |t| {
        t.shown("to director ·") && t.shown("thinking")
    });
    let assert_same = || {
        assert_eq!(world.row("director")["id"], id);
        assert_eq!(world.daemon_pid(), Some(daemon));
        assert!(process_alive(pi));
        assert!(!world.agent_dir(id).join("launch.2.json").exists());
    };
    assert_same();
    hold.release();
    wait_shown(&mut second, reply);
    world.idle("director");
    assert_same();
    quit_case(&world, &mut second);
}

#[test]
fn a_new_question_rings_the_bell_once_and_help_is_an_overlay() {
    let (world, peer, mut terminal) = adversarial_world("bell", 28, 110);
    terminal.wait_for("tree and transcript", Duration::from_secs(8), |t| {
        t.shown("w1") && peer.call_count("transcript.get") >= 1
    });
    assert!(terminal.shown("? help · q quit"), "{}", terminal.screen());
    peer.open_request(ScriptedPeer::text_request("A", "w1"));
    terminal.collect(Duration::from_millis(300));
    assert_eq!(count_bytes(terminal.output(), b"\x07"), 0);
    peer.open_request(ScriptedPeer::text_request("B", "w2"));
    terminal.wait_for("first question bell", Duration::from_secs(8), |t| {
        count_bytes(t.output(), b"\x07") == 1
    });
    terminal.collect(Duration::from_millis(800));
    assert_eq!(peer.call_count("requests.list"), 1);
    assert_eq!(count_bytes(terminal.output(), b"\x07"), 1);
    peer.open_request(ScriptedPeer::text_request("C", "w2"));
    terminal.wait_for("second question bell", Duration::from_secs(8), |t| {
        count_bytes(t.output(), b"\x07") == 2
    });
    terminal.key(b"r");
    assert!(
        !terminal.shown("Compose reply"),
        "bare r opened the Inbox:\n{}",
        terminal.screen()
    );
    terminal.key(b" ");
    wait_shown(&mut terminal, "Leader");
    for action in [
        "o Operations",
        "b Boards",
        "e external review",
        "n new root",
        "i inbox",
        "r resume",
        "t Tree",
        "l Issue details",
        "g Directors",
        "w Projects",
    ] {
        assert!(
            terminal.shown(action),
            "missing {action:?}:\n{}",
            terminal.screen()
        );
    }
    for removed in [
        "a attach",
        "p park",
        "k kill",
        "d remove",
        "b Agent board",
        "B Repo boards",
        "a Agent boards",
        "r Repo boards",
    ] {
        assert!(
            !terminal.shown(removed),
            "operation or board action leaked into the root menu {removed:?}:\n{}",
            terminal.screen()
        );
    }
    terminal.key(b"o");
    terminal.wait_for("Operations submenu", Duration::from_secs(8), |t| {
        t.shown("Space o · Operations")
    });
    for action in ["a Attach", "p Park", "P Wake", "k Kill", "d Delete"] {
        assert!(
            terminal.shown(action),
            "missing {action:?}:\n{}",
            terminal.screen()
        );
    }
    terminal.key(pty::ESC);
    terminal.wait_for("Esc closes Operations", Duration::from_secs(8), |t| {
        !t.shown("Leader") && t.shown("to w1 ·")
    });
    terminal.key(b" b");
    terminal.wait_for("Boards submenu", Duration::from_secs(8), |t| {
        t.shown("Space b · Boards")
    });
    for action in ["a Agent boards", "r Repo boards"] {
        assert!(
            terminal.shown(action),
            "missing {action:?}:\n{}",
            terminal.screen()
        );
    }
    terminal.key(pty::ESC);
    terminal.wait_for("Esc closes Boards", Duration::from_secs(8), |t| {
        !t.shown("Leader") && t.shown("to w1 ·")
    });
    terminal.key(b" ");
    terminal.key(b"?");
    wait_shown(&mut terminal, "Unknown leader key");
    terminal.key(b"?");
    wait_shown(&mut terminal, "Keys");
    assert!(terminal.shown("leader key"));
    assert!(terminal.shown("select request or choice"));
    for removed in [
        "needing input",
        "focus inbox pane",
        "create a named peer director",
        "space o a",
        "pgup",
        "alt+enter",
        "decline",
        "return to previous pane",
    ] {
        assert!(
            !terminal.shown(removed),
            "stale help hint {removed:?}:\n{}",
            terminal.screen()
        );
    }
    terminal.key(b"\x1b[27u");
    terminal.wait_for("help closed", Duration::from_secs(8), |t| !t.shown("Keys"));
    quit_case(&world, &mut terminal);
}

#[test]
fn nested_leader_popups_escape_and_reject_old_destructive_keys() {
    let (world, peer, mut terminal) = adversarial_world("leader", 28, 110);
    terminal.send(b"ichord draft\x1b[27u");
    wait_shown(&mut terminal, "chord draft");

    terminal.send(b" ");
    terminal.wait_for("root leader popup", WAIT, |t| t.shown("o Operations"));
    terminal.send(b"o");
    terminal.wait_for("Operations submenu", Duration::from_secs(8), |t| {
        t.shown("Space o · Operations")
    });
    terminal.send(pty::ESC);
    terminal.wait_for("Esc closes nested menu", Duration::from_secs(8), |t| {
        !t.shown("Space o · Operations")
            && !t.shown("o Operations")
            && t.shown("to w1 ·")
            && t.shown("chord draft")
    });
    assert!(!terminal.shown("Kill w1 now?") && !terminal.shown("Delete agent"));

    // Old root-level park, kill, delete, repo board and uppercase artifact
    // shortcuts close the root popup as unknown keys, without action.
    for old_key in *b"pkdBA" {
        terminal.send(b" ");
        terminal.wait_for("root leader popup", WAIT, |t| t.shown("o Operations"));
        terminal.send(&[old_key]);
        terminal.wait_for(
            "old leader shortcut closes popup",
            Duration::from_secs(8),
            |t| {
                !t.shown("o Operations")
                    && !t.shown("Space o · Operations")
                    && !t.shown("Space b · Boards")
            },
        );
        assert!(terminal.shown("chord draft"));
        assert!(!terminal.shown("Kill w1 now?") && !terminal.shown("Delete agent"));
        assert!(!terminal.shown("Agent Board") && !terminal.shown("Repository Boards"));
        assert!(peer.interrupts().is_empty() && peer.begins().is_empty());
        assert!(
            !peer
                .calls()
                .iter()
                .any(|call| matches!(call.as_str(), "agents.stop" | "agents.remove"))
        );
    }

    quit_case(&world, &mut terminal);
    // Include requests sent during the final redraw and before clean exit.
    assert!(peer.interrupts().is_empty() && peer.begins().is_empty());
    assert!(
        !peer
            .calls()
            .iter()
            .any(|call| matches!(call.as_str(), "agents.stop" | "agents.remove"))
    );
}

#[test]
fn narrow_terminal_keeps_inbox_and_transcript_keyboard_accessible() {
    let (world, peer, mut terminal) = adversarial_world("narrow", 20, 40);
    terminal.wait_for(
        "director transcript and agent snapshot",
        Duration::from_secs(8),
        |t| {
            t.shown("to w1 ·")
                && peer.call_count("agents.list") > 0
                && peer.call_count("transcript.get") > 0
        },
    );
    assert!(
        !terminal.shown("Agents") && !terminal.shown("Threads"),
        "the narrow TUI has no persistent sidebar:\n{}",
        terminal.screen()
    );
    terminal.key(b"\t\t\rj\x1b[Cj\r");
    terminal.wait_for("deep agent selected through Projects", WAIT, |t| {
        t.shown("to w3 ·") && !t.shown("Agents") && !t.shown("Threads")
    });

    let mut long = ScriptedPeer::text_request("S", "w2");
    long["body"]["request"]["message"] = json!(format!(
        "A deliberately long question that wraps across the narrow pane and remains readable.\n{}",
        (0..12)
            .map(|i| format!("Prompt row {i:02}"))
            .collect::<Vec<_>>()
            .join("\n")
    ));
    long["body"]["request"]["requestedSchema"]["properties"]["answer"] = json!({
        "type":"string",
        "enum":["Alpha has a long explanatory description that stays readable", "Beta"]
    });
    let inbox_two_before = title_occurrences(&terminal, 2);
    peer.open_request(long);
    peer.open_request(json!({
        "id":"P","agentId":"w3","createdAt":2,"nativeId":"P",
        "body":{"kind":"permission","request":{
            "sessionId":"s","toolCall":{"toolCallId":"t","title":"bash"},
            "options":[{"optionId":"allow","name":"Allow this operation after reviewing its long explanation","kind":"allow_once"}]
        }}
    }));
    wait_for_title_update(&mut terminal, 2, inbox_two_before);
    terminal.key(b"\t\t\t");
    terminal.wait_for(
        "Tab reaches Inbox after Directors and Projects",
        Duration::from_secs(8),
        |t| t.shown("Inbox") && !t.shown("to w3 ·"),
    );
    terminal.key(b"\r");
    for text in [
        "From w2",
        "deliberately long question",
        "remains readable",
        "stays readable",
    ] {
        wait_shown(&mut terminal, text);
    }
    terminal.key(b"\x1b[<65;5;3M");
    terminal.wait_for("Inbox prompt moves without moving the choices", WAIT, |t| {
        t.shown("Prompt row 03") && t.shown("stays readable") && !t.shown("From w2")
    });
    terminal.key(b"\x1b[<64;5;3M");
    wait_shown(&mut terminal, "From w2");
    terminal.key(b"\x1b[27u");
    terminal.key(b"j\r");
    for text in ["From w3", "long explanation", "allow once"] {
        wait_shown(&mut terminal, text);
    }
    terminal.key(b"\x1b[27u");
    terminal.wait_for("inbox list", Duration::from_secs(8), |t| {
        !t.shown("From w3") && t.shown("Inbox")
    });
    terminal.key(b"\x1b[27u");
    terminal.wait_for("transcript and inbox hidden", Duration::from_secs(8), |t| {
        t.shown("to w3 ·") && !t.shown("Inbox")
    });
    // Open requests remain: Transcript → Directors → Projects → Inbox → Input.
    terminal.key(b"\t\t\t\t");
    terminal.send(b"typed");
    terminal.wait_for("input pane", Duration::from_secs(8), |t| {
        t.shown("typed") && t.shown("to w3 ·")
    });
    terminal.key(pty::ESC);
    terminal.key(pty::ESC);
    terminal.wait_for(
        "Escape returns to the transcript",
        Duration::from_secs(8),
        |t| t.shown("to w3 ·") && !t.shown("Inbox"),
    );
    assert!(
        !terminal.shown("Agents") && !terminal.shown("Threads"),
        "the composer returns to the same deep transcript:\n{}",
        terminal.screen()
    );
    terminal.send(b" ok");
    wait_shown(&mut terminal, "Kill w3 now?");
    assert!(terminal.shown("Ends its process."));
    assert!(terminal.shown("Esc Cancel"));
    for gesture in [
        b"\x03".as_slice(),
        b"\x1b[<65;5;5M",
        b"\x1b[200~y\x1b[201~",
        b"\x1b[121;1:2u",
        b"\r",
    ] {
        terminal.key(gesture);
        assert!(terminal.shown("Kill w3 now?"));
    }
    terminal.send(pty::ESC);
    wait_shown(&mut terminal, "Kill w3 cancelled");
    assert!(peer.calls().iter().all(|call| call != "agents.stop"));
    assert!(peer.interrupts().is_empty());
    terminal.key(b"?");
    terminal.wait_for("help first column", Duration::from_secs(8), |t| {
        t.shown("Keys") && t.shown("leader key") && !t.shown("decline")
    });
    terminal.send(&[b'j'; 60]);
    terminal.wait_for("help last column", Duration::from_secs(8), |t| {
        t.shown("select request or choice")
            && !t.shown("decline")
            && !t.shown("return to previous pane")
            && !t.shown("focus pane")
    });
    terminal.key(b"\x1b[27u");
    terminal.wait_for("help closed", Duration::from_secs(8), |t| !t.shown("Keys"));
    terminal.send(&[b"i", pty::ESC, b"%vdi/not-a-command"].concat());
    terminal.wait_for("slash popup", Duration::from_secs(8), |t| {
        t.shown("Commands") && t.shown("No matching command") && t.shown("to w3 ·")
    });
    quit_case(&world, &mut terminal);
}

#[test]
fn kitty_title_tracks_open_requests_and_is_cleared_on_exit() {
    let (world, peer, mut terminal) = adversarial_world("kitty", 28, 110);
    terminal.wait_for("initial title", Duration::from_secs(8), |t| {
        t.output_contains(b"\x1b]2;demi (0)\x1b\\")
    });
    peer.open_request(ScriptedPeer::text_request("K", "w2"));
    terminal.wait_for("question title", Duration::from_secs(8), |t| {
        t.output_contains(b"\x1b]2;demi (1)\x1b\\")
    });
    peer.close_request("K");
    terminal.wait_for("restored title", Duration::from_secs(8), |t| {
        count_bytes(t.output(), b"\x1b]2;demi (0)\x1b\\") >= 2
    });
    quit_case(&world, &mut terminal);
}

#[test]
fn snapshot_race_keeps_rows_and_inbox_pushes_that_arrive_during_the_list_fetch() {
    let (world, peer, mut terminal) = adversarial_world("snapshot-race", 28, 110);
    terminal.wait_for(
        "racing question reaches the title",
        Duration::from_secs(8),
        |t| {
            t.shown("to w1 ·")
                && t.output_contains(&title_marker(1))
                && peer.call_count("agents.list") == 1
                && peer.call_count("requests.list") == 1
        },
    );
    assert_eq!(peer.call_count("agents.list"), 1);
    assert_eq!(peer.call_count("requests.list"), 1);
    terminal.key(b" i");
    wait_shown(&mut terminal, "Inbox");
    terminal.key(b"\r");
    terminal.wait_for("snapshot question", Duration::from_secs(8), |t| {
        t.shown("Compose reply R") && t.shown("default-R")
    });
    // Insert → Normal → request list → the pane that opened Inbox.
    terminal.key(b"\x1b[27u\x1b[27u\x1b[27u");
    quit_case(&world, &mut terminal);
}

#[test]
fn backspace_bytes_and_protocol_repeats_edit_once_per_event_across_terminal_suspend() {
    // `$EDITOR` runs after the TUI restores canonical mode. The test shell
    // records stty's portable terminal description rather than a local script.
    let (world, peer, mut terminal) = adversarial_world("backspace", 28, 110);
    let state_file = world.path("rt/editor-state.txt");
    terminal.key(b"i");
    let cases: [(&str, &[&[u8]], &str); 7] = [
        ("legacy DEL burst", &[b"\x7f\x7f\x7f"], "KEEP"),
        ("legacy BS burst", &[b"\x08\x08\x08"], "KEEP"),
        ("legacy BS paced", &[b"\x08", b"\x08", b"\x08"], "KEEP"),
        ("CSI-u Backspace", &[b"\x1b[127u\x1b[127u\x1b[127u"], "KEEP"),
        (
            "kitty Press/Repeat/Release",
            &[b"\x1b[127;1:1u\x1b[127;1:2u\x1b[127;1:2u\x1b[127;1:3u"],
            "KEEP",
        ),
        ("mixed legacy/protocol", &[b"\x08\x7f\x1b[127;1:2u"], "KEEP"),
        (
            "release only",
            &[b"\x1b[127;1:3u\x1b[127;1:3u\x1b[127;1:3u"],
            "KEEPxyz",
        ),
    ];
    for phase in ["initial", "resumed"] {
        if phase == "resumed" {
            terminal.send(b"\x07");
            terminal.wait_for(
                "external editor sees cooked terminal",
                Duration::from_secs(8),
                |t| state_file.exists() && count_bytes(t.output(), b"\x1b[>7u") == 2,
            );
            let mode = fs::read_to_string(&state_file).unwrap();
            let flags: Vec<_> = mode.split_whitespace().collect();
            assert!(
                flags.contains(&"icanon")
                    && flags.contains(&"echo")
                    && !flags.contains(&"-icanon")
                    && !flags.contains(&"-echo"),
                "editor terminal not restored: {mode}"
            );
            assert_eq!(
                count_bytes(terminal.output(), b"\x1b[<1u"),
                1,
                "keyboard flags were not popped for editor"
            );
        }
        let mode = terminal_mode(&world, &terminal.tty_name());
        let flags: Vec<_> = mode.split_whitespace().collect();
        assert!(
            flags.contains(&"-icanon")
                && flags.contains(&"-echo")
                && flags.contains(&"-icrnl")
                && flags.contains(&"-ixon"),
            "{phase}: terminal not raw: {mode}"
        );
        for (label, chunks, expected) in cases {
            let before = peer.sent().len();
            terminal.paste(b"KEEPxyz");
            terminal.wait_for("draft text", Duration::from_secs(8), |t| t.shown("KEEPxyz"));
            for chunk in chunks {
                terminal.key(chunk);
            }
            terminal.send(b"\r");
            terminal.wait_for("sent text", Duration::from_secs(8), |_| {
                peer.sent().len() == before + 1
            });
            assert_eq!(
                peer.sent().last().unwrap()["text"],
                expected,
                "{phase}: {label}"
            );
            terminal.wait_for("draft cleared", Duration::from_secs(8), |t| {
                !t.shown("KEEP") && !t.shown("Action pending")
            });
            assert!(!terminal.shown("Message accepted"));
        }
    }

    peer.open_request(ScriptedPeer::text_request("BS", "w1"));
    terminal.send(b"\x1b[27u\x1b[27u i");
    wait_shown(&mut terminal, "Inbox");
    terminal.send(b"\r");
    terminal.wait_for("inbox editor", Duration::from_secs(8), |t| {
        t.shown("default-BS")
    });
    let inbox_zero_before = title_occurrences(&terminal, 0);
    terminal.send(b"\x08\x08\x1b[127;1:2u\x1b[127;1:3u\r");
    terminal.wait_for("inbox response", Duration::from_secs(8), |_| {
        peer.responses().len() == 1
    });
    assert_eq!(
        peer.responses()[0]["response"]["response"]["content"]["answer"],
        "default"
    );
    terminal.wait_for("inbox response accepted", Duration::from_secs(8), |t| {
        title_occurrences(t, 0) > inbox_zero_before
            && t.shown("q quit")
            && !t.shown("Action pending")
    });
    assert!(!terminal.shown("Inbox response accepted"));
    quit_case(&world, &mut terminal);
    assert_eq!(count_bytes(terminal.output(), b"\x1b[>7u"), 2);
    assert_eq!(count_bytes(terminal.output(), b"\x1b[<1u"), 2);
}

#[test]
fn tui_stashes_a_prompt_for_an_interruption_with_legacy_and_kitty_keys() {
    let (world, peer, mut terminal) = adversarial_world("stash", 28, 110);
    const LEGACY_SHIFT_S: &[u8] = b"\x1bS";
    const LEGACY_CTRL_S: &[u8] = b"\x1b\x13";
    const KITTY_SHIFT_S: &[u8] = b"\x1b[115;4u";
    const KITTY_ALT_CODE: &[u8] = b"\x1b[115:83;4u";
    const KITTY_CTRL_S: &[u8] = b"\x1b[115;7u";

    terminal.key(b"?");
    wait_shown(&mut terminal, "alt+shift+s, alt+ctrl+s");
    terminal.key(b"\x1b[27u");
    terminal.key(b"i");
    terminal.key(KITTY_CTRL_S);
    wait_shown(&mut terminal, "Nothing to stash");

    terminal.key(b"original answer");
    terminal.key(LEGACY_SHIFT_S);
    terminal.wait_for("stashed and cleared", WAIT, |t| {
        t.shown("● stashed") && !t.shown("original answer")
    });

    terminal.send(b"\x1b[27u\x1b[27u\t\rj\ri");
    terminal.key(KITTY_CTRL_S);
    wait_shown(&mut terminal, "Nothing to stash");
    assert!(!terminal.shown("● stashed"));
    assert!(!terminal.shown("original answer"));
    terminal.send(b"\x1b[27u\x1b[27u\t\rk\ri");
    wait_shown(&mut terminal, "● stashed");

    terminal.key(b"urgent aside");
    terminal.key(KITTY_SHIFT_S);
    wait_shown(&mut terminal, "Empty the editor to restore the stash");
    assert!(terminal.shown("urgent aside"));
    assert!(terminal.shown("● stashed"));
    assert!(peer.sent().is_empty());

    terminal.key(b"\r");
    terminal.wait_for("only the aside was sent", WAIT, |t| {
        peer.sent().len() == 1 && !t.shown("urgent aside")
    });
    assert_eq!(peer.sent()[0]["text"], "urgent aside");

    for (restore, restash) in [
        (LEGACY_CTRL_S, Some(KITTY_ALT_CODE)),
        (KITTY_SHIFT_S, Some(KITTY_CTRL_S)),
        (KITTY_CTRL_S, None),
    ] {
        terminal.key(restore);
        terminal.wait_for("restored draft", WAIT, |t| {
            t.shown("original answer") && !t.shown("● stashed")
        });
        if let Some(restash) = restash {
            terminal.key(restash);
            terminal.wait_for("stashed again", WAIT, |t| {
                t.shown("● stashed") && !t.shown("original answer")
            });
        }
    }
    assert_eq!(peer.sent().len(), 1);
    terminal.key(b"\x1b[27u\x1b[27u");
    quit_case(&world, &mut terminal);
}

#[test]
fn freshly_typed_gw_selects_a_whole_word_and_changes_it_before_send() {
    let (world, peer, mut terminal) = adversarial_world("gw", 28, 110);
    terminal.key(b"ithe dog goes");
    wait_shown(&mut terminal, "the dog goes");
    terminal.key(b"\x1b[27u");
    terminal.key(b"gw");
    wait_shown(&mut terminal, "ace abg aaes");
    terminal.key(b"aa");
    terminal.wait_for("word selected", Duration::from_secs(8), |t| {
        t.shown("the dog goes") && t.shown("NORMAL")
    });
    terminal.key(b"creplacement\r");
    terminal.wait_for("replacement sent", Duration::from_secs(8), |_| {
        peer.sent().len() == 1
    });
    assert_eq!(peer.sent()[0]["text"], "the dog replacement");
    terminal.wait_for("draft cleared", Duration::from_secs(8), |t| {
        !t.shown("the dog replacement") && !t.shown("Action pending")
    });
    quit_case(&world, &mut terminal);
}

#[test]
fn bracketed_paste_never_sends_and_idle_ui_does_not_redraw() {
    let (world, peer, mut terminal) = adversarial_world("paste", 28, 110);
    terminal.key(b"iPRIVATE DRAFT\x1b[27u");
    terminal.paste(b"%diINJECTED\r\nq");
    wait_shown(&mut terminal, "PRIVATE DRAFT%diINJECTED");
    assert!(peer.sent().is_empty());
    let idle_deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < idle_deadline && !terminal.quiet(Duration::from_millis(300)) {}
    assert!(
        terminal.quiet(Duration::from_secs(1)),
        "idle frontend kept drawing"
    );
    terminal.key(b"\r");
    terminal.wait_for("pasted draft sent", Duration::from_secs(8), |_| {
        peer.sent().len() == 1
    });
    assert_eq!(peer.sent()[0]["text"], "PRIVATE DRAFT%diINJECTED\nq");
    terminal.wait_for("sent draft cleared", Duration::from_secs(8), |t| {
        !t.shown("PRIVATE DRAFT%diINJECTED") && !t.shown("Action pending")
    });
    quit_case(&world, &mut terminal);
}

#[test]
fn paste_stays_with_the_thinking_picker_then_the_selected_composer() {
    let world = World::for_tui();
    let draft = format!("{}Ω", "wide界\tword ".repeat(2048));
    world.scripted_role("director", json!({
        "reusable": common::pi_telemetry(),
        "steps": [
            pi_reply(json!({"type":"get_available_models"}), json!({"models":[]})),
            pi_reply(json!({"type":"get_available_thinking_levels"}), json!({"levels":["minimal","high"]})),
            common::pi_text_exchange(&draft, "received exact long paste")
        ]
    }));
    let mut terminal = TuiPty::spawn(&world, 22, 48, &[]);
    wait_shown(&mut terminal, "to director");
    terminal.send(b"i/thinking\r");
    wait_shown(&mut terminal, "Choose thinking");
    terminal.paste(b"NOT-FOR-COMPOSER");
    terminal.key(pty::ESC);
    wait_shown(&mut terminal, "Picker closed; draft retained");
    assert!(
        terminal.shown("/thinking") && !terminal.shown("NOT-FOR-COMPOSER"),
        "{}",
        terminal.screen()
    );

    // Replace the slash draft. This time the composer owns the paste: the end
    // must paint at phone width, and Pi must receive the exact string on Enter.
    terminal.send(&[pty::ESC, b"%di"].concat());
    terminal.paste(draft.as_bytes());
    wait_shown(&mut terminal, "Ω");
    assert!(!terminal.shown("received exact long paste"));
    terminal.send(b"\r");
    wait_shown(&mut terminal, "received exact long paste");
    terminal.quit();
    assert_terminal_restored(&world, &terminal);
}

#[test]
fn hung_daemon_still_allows_q_and_restores_raw_mode() {
    let (world, peer, mut terminal) = adversarial_world("hung", 28, 110);
    terminal.wait_for("hung hello request", Duration::from_secs(8), |_| {
        peer.call_count("hello") > 0
    });
    terminal.confirm_quit();
    let status = terminal.wait_exit(Duration::from_secs(8));
    assert!(status.success(), "{status}");
    assert_terminal_restored(&world, &terminal);
}

#[test]
fn pending_send_keeps_new_draft_and_never_duplicates() {
    let (world, peer, mut terminal) = adversarial_world("pending", 28, 110);
    terminal.key(b"ioriginal\r");
    terminal.wait_for("first send pending", Duration::from_secs(8), |_| {
        peer.sent().len() == 1
    });
    terminal.key(b" new draft\r");
    terminal.wait_for("duplicate warning", Duration::from_secs(8), |t| {
        t.shown("Not sent again; still sending to w1") && t.shown("original new draft")
    });
    assert_eq!(peer.sent().len(), 1);
    peer.release();
    let end = Instant::now() + Duration::from_secs(8);
    while peer.sent().len() < 2 && Instant::now() < end {
        terminal.key(b"\r");
    }
    assert_eq!(peer.sent().len(), 2, "accepted send was not retried");
    assert_eq!(peer.sent()[0]["text"], "original");
    assert_eq!(peer.sent()[1]["text"], "original new draft");
    terminal.wait_for("draft cleared", Duration::from_secs(8), |t| {
        !t.shown("original new draft")
    });
    quit_case(&world, &mut terminal);
}

#[test]
fn send_outcomes_keep_the_draft_and_do_not_guess_from_error_text() {
    let (world, peer, mut terminal) = adversarial_world("send-outcomes", 24, 105);
    terminal.key(b"ikeep this draft");
    for (index, outcome) in ["not attempted", "refused", "not confirmed"]
        .iter()
        .enumerate()
    {
        terminal.key(b"\r");
        wait_shown(&mut terminal, &format!("Send to w1 {outcome}"));
        assert!(terminal.shown("keep this draft"), "{}", terminal.screen());
        assert_eq!(peer.sent().len(), index + 1);
    }
    // A fresh owner submission after inspecting the state succeeds. No
    // stalled or uncertain request is itself replayed.
    terminal.key(b"\r");
    terminal.wait_for("a real receipt clears the matching draft", WAIT, |t| {
        peer.sent().len() == 4 && !t.shown("keep this draft")
    });
    assert!(
        peer.sent()
            .iter()
            .all(|s| s["id"] == "w1" && s["text"] == "keep this draft")
    );
    quit_case(&world, &mut terminal);
}

#[test]
fn lost_send_receipt_keeps_a_check_after_reconnect() {
    let (world, peer, mut terminal) = adversarial_world("feedback-recovery", 12, 40);
    terminal.key(b"iprivate owner draft\r");
    terminal.wait_for("the submitted draft and named Send progress", WAIT, |t| {
        peer.sent().len() == 1 && t.shown("Sending to w1") && t.shown("private owner draft")
    });
    terminal.key(b"\r");
    assert_eq!(peer.sent().len(), 1);
    terminal.key(b"\x1b[27u");
    peer.release();
    wait_shown(&mut terminal, "Error: Send to w1 not confirmed");
    terminal.key(b"m");
    wait_shown(&mut terminal, "Message · esc close");
    let subscriptions = peer.call_count("events.subscribe");
    let transcripts = peer.call_count("transcript.get");
    peer.disconnect_first_subscriber();
    terminal.wait_for(
        "replacement feed and transcript read behind the reader",
        WAIT,
        |t| {
            peer.call_count("events.subscribe") > subscriptions
                && peer.call_count("transcript.get") > transcripts
                && t.shown("Message · esc close")
                && t.shown("Error: Send to w1 not confirmed")
        },
    );
    terminal.key(b"q");
    terminal.collect(Duration::from_millis(100));
    assert!(terminal.shown("Message · esc close") && !terminal.shown("Quit Demi TUI?"));
    terminal.key(pty::ESC);
    terminal.wait_for(
        "Esc closes the reader and keeps Check and the draft",
        WAIT,
        |t| {
            !t.shown("Message · esc close")
                && t.shown("Check: send to w1")
                && t.shown("private owner draft")
        },
    );
    terminal.key(b" l");
    wait_shown(&mut terminal, "Issue details");
    let terminal_entries = count_bytes(terminal.output(), b"\x1b[>7u");
    terminal.key(b"e"); // The fixture's editor is `true`, not a live harness.
    terminal.wait_for(
        "terminal is restored to Issue details after the editor",
        WAIT,
        |t| t.shown("Issue details") && count_bytes(t.output(), b"\x1b[>7u") > terminal_entries,
    );
    terminal.key(b"d");
    wait_shown(&mut terminal, "Dismissed #1 · not resolved");
    terminal.key(b"\x1b[27u");
    terminal.wait_for("dismissal leaves the draft unchanged", WAIT, |t| {
        !t.shown("Check: send to w1") && t.shown("private owner draft")
    });
    let sent = peer.sent();
    assert_eq!(sent.len(), 1, "recovery must never replay");
    assert_eq!(sent[0]["id"], "w1");
    assert_eq!(sent[0]["text"], "private owner draft");
    quit_case(&world, &mut terminal);
}

#[test]
fn issue_triage_scripted_pty_keeps_target_and_accepts_real_fast_taps() {
    const D_PRESS: &[u8] = b"\x1b[100;1:1u";
    const D_REPEAT: &[u8] = b"\x1b[100;1:2u";
    const D_RELEASE: &[u8] = b"\x1b[100;1:3u";
    const CSI_ESCAPE: &[u8] = b"\x1b[27u";
    for (rows, cols) in [(28, 54), (22, 40)] {
        let (world, peer, mut terminal) = adversarial_world("issue-triage", rows, cols);
        terminal.key(b"iprivate owner draft\x1b[27u");
        for count in 1..=4 {
            terminal.send(b"\r l");
            wait_shown(&mut terminal, &format!("Issue details · 1/{count}"));
            if count != 4 {
                terminal.send(CSI_ESCAPE);
                wait_shown(&mut terminal, "private owner draft");
            }
        }
        assert!(
            terminal.output_contains(b"\x1b[=15u"),
            "request printable key releases while triaging"
        );
        assert!(terminal.shown("diagnostic 1") && terminal.shown("d Dismiss · y Yank body"));
        let paint = terminal.screen();
        assert!(
            paint.starts_with("Issue details"),
            "reader uses the top edge: {paint}"
        );
        assert!(
            !paint.contains(['│', '┌', '┘'])
                && !paint.contains("? help")
                && !paint.contains("q quit")
        );
        terminal.send(b"\x1b[Z"); // BackTab from the first reminder wraps to #4.
        wait_shown(&mut terminal, "diagnostic 4");
        terminal.send(b"\x1b[6~");
        terminal.wait_for("scroll only the body", WAIT, |t| {
            t.shown("offscreen diagnostic line")
                && !t.shown("diagnostic 4")
                && t.shown("4/4")
                && t.shown("d Dismiss · y Yank body")
                && t.shown("Next step")
        });
        terminal.send(b"y");
        wait_shown(&mut terminal, "Body sent to terminal");
        assert!(terminal.output_contains(b"\x1b]52;c;"));
        assert!(!terminal.shown("diagnostic 4"), "y must not reset scroll");
        terminal.send(D_PRESS);
        wait_shown(&mut terminal, "Dismissed #4 · not resolved");
        assert!(
            terminal.shown("diagnostic 1"),
            "wrap to the first and paint its top"
        );
        terminal.key(&D_REPEAT.repeat(15));
        assert!(terminal.shown("diagnostic 1") && terminal.shown("1/3"));
        terminal.send(&[D_RELEASE, D_PRESS, D_RELEASE, D_PRESS, D_RELEASE].concat());
        wait_shown(&mut terminal, "Dismissed #2 · not resolved");
        assert!(terminal.shown("1/1") && terminal.shown("diagnostic 3"));
        terminal.send(&[D_PRESS, D_RELEASE].concat());
        wait_shown(&mut terminal, "No unresolved reminders");
        assert!(terminal.shown("Issue details") && terminal.shown("u Undo dismissal"));
        assert!(
            terminal
                .screen_rows()
                .iter()
                .take(5)
                .any(|row| row.contains("No unresolved reminders"))
        );
        assert!(terminal.footer().contains("Esc close"));
        terminal.send(b"u");
        wait_shown(&mut terminal, "Restored reminder #3");
        terminal.send(CSI_ESCAPE);
        wait_shown(&mut terminal, "private owner draft");
        assert!(
            terminal.output_contains(b"\x1b[=7u"),
            "restore the ordinary keyboard mode"
        );
        assert_eq!(peer.sent().len(), 4, "triage does not send or replay");
        assert!(peer.responses().is_empty() && peer.begins().is_empty());
        quit_case(&world, &mut terminal);
    }
}

#[test]
fn late_native_panel_catalog_does_not_take_keys_from_issue_details() {
    late_panel_journey(b" l", "Issue details");
}

#[test]
fn late_native_panel_catalog_does_not_take_keys_from_board() {
    late_panel_journey(b" ba", "Agent Board · w1");
}

fn late_panel_journey(open: &[u8], title: &str) {
    let (world, peer, mut terminal) = adversarial_world("feedback-panel-late", 24, 80);
    terminal.key(b"i/panel\x1b[27u\r");
    wait_shown(&mut terminal, "Will run once loaded if unchanged");
    terminal.key(open);
    wait_shown(&mut terminal, title);
    // Hydration follows the catalog completion. Don't test an earlier frame
    // while the worker is still waiting on the deliberately delayed response.
    assert_eq!(peer.call_count("transcript.get"), 0);
    peer.release();
    terminal.wait_for("catalog completed behind the visible surface", WAIT, |t| {
        peer.call_count("transcript.get") > 0 && t.shown(title)
    });
    // The same Esc must leave the visible surface (not an invisible panel).
    terminal.key(pty::ESC);
    terminal.wait_for("back to the retained panel draft", WAIT, |t| {
        t.shown("to w1 ·") && t.shown("/panel") && !t.shown(title)
    });
    let catalogs = peer.call_count("agents.commands");
    // Board returns to Transcript. Issue details restores the normal editor.
    // For both, Enter in the composer may now use the cached native command;
    // the fixture has no live route, so the panel itself reports that fact.
    if open == b" ba" {
        terminal.key(b"i");
    }
    terminal.key(b"\r");
    wait_shown(&mut terminal, "Panel unavailable; attach with space o a");
    assert_eq!(peer.call_count("agents.commands"), catalogs);
    assert!(peer.sent().is_empty());
    terminal.key(pty::ESC);
    quit_case(&world, &mut terminal);
}

fn spinner_count(line: &str, workers: usize) -> bool {
    let mut chars = line.strip_prefix(' ').unwrap_or(line).chars();
    chars.next().is_some_and(|ch| "◰◳◲◱".contains(ch))
        && chars.as_str().starts_with(&format!("{workers}   ◆"))
}

fn animates(terminal: &mut TuiPty, peer: &ScriptedPeer, workers: usize, message: &str) {
    terminal.wait_for("spinner", Duration::from_secs(8), |t| {
        spinner_count(&t.footer(), workers) && (message.is_empty() || t.shown(message))
    });
    let writes = peer.writes_len();
    let end = Instant::now() + Duration::from_millis(450);
    let mut frames = Vec::new();
    while Instant::now() < end {
        terminal.collect(Duration::from_millis(30));
        let line = terminal.footer();
        assert!(
            spinner_count(&line, workers) && (message.is_empty() || terminal.shown(message)),
            "{line:?}"
        );
        frames.push(line.trim_start().chars().next().unwrap());
    }
    frames.sort_unstable();
    frames.dedup();
    assert!(frames.len() >= 2, "spinner did not advance: {frames:?}");
    assert_eq!(
        peer.writes_len(),
        writes,
        "daemon wrote during animation sample"
    );
}

fn stopped(terminal: &mut TuiPty, message: &str) {
    terminal.wait_for("settled status", Duration::from_secs(8), |t| {
        t.shown(message) && t.footer().starts_with(" □0   ◆")
    });
}

// Sample real silence on pending Send, unrelated work and a return
// to idle, not every label change. App tests cover the tick deadline.
fn stays_stopped(terminal: &mut TuiPty, message: &str) {
    stopped(terminal, message);
    terminal.collect(Duration::from_millis(150));
    assert!(
        terminal.footer().starts_with(" □0   ◆"),
        "{}",
        terminal.footer()
    );
    assert!(
        terminal.quiet(Duration::from_millis(350)),
        "idle footer kept redrawing"
    );
}

#[test]
fn footer_animates_for_confirmed_tree_work_not_pending_requests() {
    let (world, peer, mut terminal) = adversarial_world("spinner", 28, 110);
    terminal.wait_for("command catalog", Duration::from_secs(8), |_| {
        peer.call_count("agents.commands") > 0
    });
    // Both startup reads must be applied before the Send: the project badge
    // and the saved All presentation each come from a different reply.
    terminal.wait_for("startup project and chat state applied", WAIT, |t| {
        t.shown("New · General") && t.shown("All ·")
    });
    terminal.send(b"ioriginal\r");
    terminal.wait_for("send received", Duration::from_secs(8), |_| {
        peer.sent().len() == 1
    });
    stays_stopped(&mut terminal, "Sending to w1");
    terminal.send(b" edited while waiting");
    wait_shown(&mut terminal, "original edited while waiting");
    assert_eq!(peer.sent().len(), 1);
    peer.push_row(json!({"id":"w1","name":"w1","role":"director","depth":0,"harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"thinking","openRequests":0,"extensionStatus":{"mcp":"MCP ready: 2 servers"}}));
    terminal.wait_for(
        "confirmed work and selected MCP status on the footer",
        WAIT,
        |t| spinner_count(&t.footer(), 0) && t.footer().ends_with("MCP ready: 2 servers"),
    );
    peer.release();
    // The thinking row queued a chat-state read behind the pending Send.
    // Gone progress alone does not mean the peer has finished that read.
    terminal.wait_for("turn remains active after the chat refresh", WAIT, |t| {
        spinner_count(&t.footer(), 0) && !t.shown("Sending to w1") && t.shown("Quiet ·")
    });
    assert!(!terminal.footer().contains("Message accepted"));
    animates(&mut terminal, &peer, 0, "");
    assert!(terminal.shown("original edited while waiting"));
    terminal.send(b"\x03");
    terminal.wait_for("interrupt pending", Duration::from_secs(8), |_| {
        peer.interrupts().len() == 1
    });
    assert_eq!(peer.interrupts()[0]["id"], "w1");
    animates(&mut terminal, &peer, 0, "Interrupting w1");
    peer.release_interrupt();
    wait_shown(&mut terminal, "All ·");
    stopped(&mut terminal, "Interrupt requested for w1");
    assert!(terminal.shown("original edited while waiting"));
    peer.push_row(json!({"id":"w2","name":"w2","role":"director","depth":0,"harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"thinking","openRequests":0}));
    stays_stopped(&mut terminal, "Interrupt requested for w1");

    let mut deep = json!({"id":"deep","name":"deep","role":"worker","depth":2,"parentId":"lead","harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"tool","openRequests":0});
    peer.push_row(deep.clone());
    animates(&mut terminal, &peer, 1, "Interrupt requested for w1");
    deep["status"] = json!("idle");
    peer.push_row(deep);
    stays_stopped(&mut terminal, "Interrupt requested for w1");

    terminal.send(b"\x1b[27u%vdi/name Spinner journey\r");
    terminal.wait_for("session-name control", Duration::from_secs(8), |_| {
        peer.controls().len() == 1
    });
    assert_eq!(
        peer.controls()[0]["action"],
        json!({"kind":"set_session_name","data":{"name":"Spinner journey"}})
    );
    stopped(&mut terminal, "Updating w1's session name");
    peer.release_control(0);
    stopped(
        &mut terminal,
        "Updated w1's session name to Spinner journey",
    );
    terminal.send(b"/name Rejected\r");
    terminal.wait_for("second control", Duration::from_secs(8), |_| {
        peer.controls().len() == 2
    });
    stopped(&mut terminal, "Updating w1's session name");
    assert!(!terminal.shown("/name Rejected"));
    peer.release_control(1);
    stopped(&mut terminal, "Name w1 not confirmed");
    assert!(!terminal.shown("/name Rejected"));
    terminal.key(b"\x1b[27u\x1b[27u ok");
    stopped(&mut terminal, "Kill w1 now?");
    terminal.key(b"n");
    stopped(&mut terminal, "Kill w1 cancelled");
    assert!(!peer.calls().iter().any(|call| call == "agents.stop"));
    assert_eq!(peer.sent().len(), 1);
    assert_eq!(peer.controls().len(), 2);
    quit_case(&world, &mut terminal);
}

#[test]
fn inbox_refresh_resets_removed_request_draft_and_external_editor_redraws() {
    let (world, peer, mut terminal) = adversarial_world("inbox", 28, 110);
    terminal.key(b"iordinary prompt draft");
    terminal.key(b"\x1b[27u\x1b[27u");
    wait_shown(&mut terminal, "ordinary prompt draft");
    terminal.key(b" i");
    terminal.wait_for(
        "Inbox covers wide main view and keeps composer",
        Duration::from_secs(8),
        |t| t.shown("Inbox") && t.shown("ordinary prompt draft") && !t.shown("to w1 ·"),
    );
    // Pointer input on the Inbox list (including a wheel event) cannot select
    // or open a request; navigation is keyboard-only.
    terminal.send(b"\x1b[<0;2;3M\x1b[<0;2;3m\x1b[<64;2;3M");
    terminal.key(b"\r");
    terminal.wait_for("first request form", Duration::from_secs(8), |t| {
        t.shown("Compose reply A") && t.shown("From w1") && t.shown("ordinary prompt draft")
    });
    terminal.key(b"\x1b[27u\x1b[27u");
    terminal.wait_for(
        "Escape returns to the Inbox list",
        Duration::from_secs(8),
        |t| {
            t.shown("Inbox")
                && t.shown("Compose reply B")
                && !t.shown("From w1")
                && t.shown("ordinary prompt draft")
        },
    );
    // Clicking the separate ordinary composer restores message-input focus,
    // while clicks and wheels inside the Inbox outline above were ignored.
    let prompt_row = terminal
        .screen_rows()
        .iter()
        .position(|row| row.contains("NORMAL"))
        .expect("visible composer mode line");
    let click_prompt = format!("\x1b[<0;3;{}M\x1b[<0;3;{}m", prompt_row + 1, prompt_row + 1);
    terminal.send(click_prompt.as_bytes());
    terminal.wait_for(
        "ordinary composer receives pointer focus",
        Duration::from_secs(8),
        |t| !t.shown("Inbox") && t.shown("to w1 ·") && t.shown("ordinary prompt draft"),
    );
    terminal.key(b"\x1b[27u\x1b[27u i");
    wait_shown(&mut terminal, "Inbox");
    terminal.key(b"\r");
    terminal.wait_for(
        "request reopened after returning from composer",
        Duration::from_secs(8),
        |t| t.shown("Compose reply A") && t.shown("From w1"),
    );
    terminal.key(b"i");
    terminal.paste(b" DRAFT FOR A");
    wait_shown(&mut terminal, "default-A DRAFT FOR A");
    peer.close_request("A");
    terminal.wait_for(
        "second request with fresh draft",
        Duration::from_secs(8),
        |t| {
            t.shown("Compose reply B")
                && !t.shown("Compose reply A")
                && t.shown("default-B")
                && !t.shown("DRAFT FOR A")
        },
    );
    let mark = terminal.output().len();
    terminal.key(b"\x07");
    terminal.wait_for("editor redraw", Duration::from_secs(8), |t| {
        t.output()[mark..]
            .windows(b"\x1b[?1049h".len())
            .any(|w| w == b"\x1b[?1049h")
            && t.shown("Compose reply B")
            && t.shown("Inbox")
    });
    let inbox_zero_before = title_occurrences(&terminal, 0);
    terminal.key(b"\r");
    terminal.wait_for("response recorded", Duration::from_secs(8), |_| {
        peer.responses().len() == 1
    });
    assert_eq!(peer.responses()[0]["requestId"], "B");
    assert_eq!(
        peer.responses()[0]["response"]["response"]["content"]["answer"],
        "default-B"
    );
    terminal.wait_for("accepted response", Duration::from_secs(8), |t| {
        title_occurrences(t, 0) > inbox_zero_before
            && t.shown("q quit")
            && !t.shown("Action pending")
    });
    assert!(!terminal.shown("Inbox response accepted"));
    quit_case(&world, &mut terminal);
}

#[test]
fn inbox_cancel_and_interrupt_bind_to_request_and_brackets_are_literal() {
    let (world, peer, mut terminal) = adversarial_world("cancel", 28, 110);
    terminal.key(b" i");
    wait_shown(&mut terminal, "Inbox");
    terminal.key(b"\r");
    wait_shown(&mut terminal, "default-B");
    terminal.key(b"[]x");
    wait_shown(&mut terminal, "default-B[]x");
    terminal.key(b"\x03");
    terminal.wait_for("interrupt target", Duration::from_secs(8), |_| {
        peer.interrupts().len() == 1
    });
    assert_eq!(peer.interrupts()[0]["id"], "w2");
    assert!(peer.responses().is_empty());
    wait_shown(&mut terminal, "Interrupt requested for w2");
    let inbox_zero_before = title_occurrences(&terminal, 0);
    terminal.key(b"\x18");
    terminal.wait_for("request cancellation", Duration::from_secs(8), |_| {
        peer.responses().len() == 1
    });
    assert_eq!(peer.responses()[0]["requestId"], "B");
    assert_eq!(
        peer.responses()[0]["response"]["response"]["action"],
        "cancel"
    );
    terminal.wait_for("cancel completed", Duration::from_secs(8), |t| {
        title_occurrences(t, 0) > inbox_zero_before
            && t.shown("q quit")
            && !t.shown("Action pending")
    });
    quit_case(&world, &mut terminal);
}

#[test]
fn inbox_pending_editor_command_gets_question_mark_before_help() {
    let (world, peer, mut terminal) = adversarial_world("inbox-help", 28, 110);
    terminal.key(b" i");
    wait_shown(&mut terminal, "Inbox");
    terminal.key(b"\r");
    terminal.wait_for("request editor", Duration::from_secs(8), |t| {
        t.shown("Compose reply B") && t.shown("default-B")
    });
    terminal.key(b"\x1b[27ughr?Z");
    terminal.wait_for(
        "pending replace received question mark",
        Duration::from_secs(8),
        |t| t.shown("?efault-B") && !t.shown("Keys"),
    );
    assert!(peer.sent().is_empty() && peer.responses().is_empty());
    quit_case(&world, &mut terminal);
}

#[test]
fn compact_help_scrolls_with_terminal_wheel_and_returns_to_the_draft() {
    let (world, peer, mut terminal) = adversarial_world("help-mouse", 15, 36);
    terminal.key(b"idraft-to-keep\x1b[27u?");
    wait_shown(&mut terminal, "Keys");
    assert!(terminal.shown("Anywhere"), "{}", terminal.screen());
    // SGR mouse wheel reports at one-based column 9, row 7. The terminal
    // may generate these from a finger swipe; no drag or key is sent here.
    terminal.key(b"\x1b[<65;9;7M");
    terminal.wait_for("help content moved up", WAIT, |t| {
        t.shown("Keys") && !t.shown("Anywhere")
    });
    let after_wheel = terminal.screen_rows();
    terminal.key(b"\x1b[<0;9;7M\x1b[<32;9;10M\x1b[<0;9;10m");
    assert_eq!(
        terminal.screen_rows(),
        after_wheel,
        "left drag isn't a wheel"
    );
    terminal.key(b"\x1b[<64;9;7M");
    wait_shown(&mut terminal, "Anywhere");
    terminal.key(b"\x1b[27u");
    wait_shown(&mut terminal, "draft-to-keep");
    assert!(!terminal.shown("Keys"));
    assert!(peer.sent().is_empty() && peer.responses().is_empty());
    quit_case(&world, &mut terminal);
}

#[test]
fn compact_tree_wheel_moves_highlight_and_viewport_one_row_without_switching_chat() {
    let (world, peer, mut terminal) = adversarial_world("mobile-wheel", 15, 36);
    terminal.key(b"idraft-under-chooser\x1b[27u");
    wait_shown(&mut terminal, "draft-under-chooser");
    terminal.key(b"p");
    assert!(terminal.shown("draft-under-chooser") && !terminal.shown("Projects"));
    terminal.key(b"%d");
    terminal.wait_for("Normal d deletes the draft selection", WAIT, |t| {
        !t.shown("draft-under-chooser") && !t.shown("Directors")
    });
    terminal.key(b"u");
    wait_shown(&mut terminal, "draft-under-chooser");

    for (key, title) in [(b" g", "Directors"), (b" w", "Projects")] {
        terminal.key(key);
        wait_shown(&mut terminal, title);
        let rows = terminal.screen_rows();
        let title_y = rows.iter().position(|line| line.contains(title)).unwrap();
        let label = |row: &str| row.trim_matches(|c: char| !c.is_alphanumeric()).to_owned();
        let first = label(&rows[title_y + 1]);
        let next = label(&rows[title_y + 2]);
        let wheel = |code, y| format!("\x1b[<{code};10;{y}M");
        // An event over the header must neither scroll nor dismiss the menu.
        terminal.key(wheel(65, 1).as_bytes());
        assert_eq!(terminal.screen_rows()[title_y + 1], rows[title_y + 1]);
        terminal.key(wheel(65, title_y + 2).as_bytes());
        terminal.wait_for(
            "next choice highlighted at the new viewport top",
            WAIT,
            |t| {
                let row = &t.screen_rows()[title_y + 1];
                t.shown(title) && row.contains('›') && label(row) == next
            },
        );
        assert!(terminal.shown("to w1"), "{}", terminal.screen());
        terminal.key(wheel(64, title_y + 2).as_bytes());
        terminal.wait_for("previous choice highlighted at the top again", WAIT, |t| {
            let row = &t.screen_rows()[title_y + 1];
            t.shown(title) && row.contains('›') && label(row) == first
        });
        terminal.key(b"\x1b[A\x1b[27u");
        terminal.wait_for("Esc kept chat and draft", WAIT, |t| {
            !t.shown(title) && t.shown("to w1") && t.shown("draft-under-chooser")
        });
    }
    terminal.key(b" w");
    wait_shown(&mut terminal, "Projects");
    let first_row = terminal
        .screen_rows()
        .iter()
        .position(|line| line.contains("Projects"))
        .unwrap()
        + 2; // One-based SGR coordinate for the row just below the title.
    terminal.key(format!("\x1b[<65;10;{first_row}M").as_bytes());
    wait_shown(&mut terminal, "› · child-00");
    assert!(terminal.shown("to w1"));
    terminal.key(format!("\x1b[<0;10;{first_row}M\x1b[<0;10;{first_row}m").as_bytes());
    wait_shown(&mut terminal, "to child-00");
    assert!(!terminal.shown("Projects"));
    assert!(peer.sent().is_empty() && peer.responses().is_empty());
    quit_case(&world, &mut terminal);
}

#[test]
fn help_mouse_events_cannot_change_the_selected_interrupt_target() {
    let (world, peer, mut terminal) = adversarial_world("help-mouse", 28, 110);
    terminal.key(b"\t\rj\r");
    wait_shown(&mut terminal, "to w2 ·");
    terminal.key(b"?");
    wait_shown(&mut terminal, "Keys");
    terminal.key(b"\x1b[<0;20;4M");
    assert!(terminal.shown("Keys"));
    terminal.key(b"\x03");
    assert!(terminal.shown("Keys") && peer.interrupts().is_empty());
    terminal.key(b"\x1b[27u");
    terminal.key(b"\x03");
    terminal.wait_for("selected agent interrupted", Duration::from_secs(8), |_| {
        peer.interrupts().len() == 1
    });
    assert_eq!(peer.interrupts()[0]["id"], "w2");
    quit_case(&world, &mut terminal);
}

#[test]
fn first_rust_fence_is_highlighted_without_speculative_prewarm() {
    let (world, peer, mut terminal) = adversarial_world("push", 28, 110);
    terminal.wait_for("live feed", WAIT, |_| {
        peer.call_count("events.subscribe") == 1
    });
    let code = "fn lazy_grammar() {}";
    let update = json!({"sessionUpdate":"agent_message_chunk","messageId":"fence",
        "content":{"type":"text","text":format!("```rust\n{code}\n```")}});
    peer.add_entry(json!({"at":1,"update":update}));
    peer.event(json!("w1"), json!({"type":"update","data":update}));
    terminal.wait_for("keyword and function have distinct colors", WAIT, |t| {
        t.syntax_colors_differ(code, 0, 3)
    });
    quit_case(&world, &mut terminal);
}

#[test]
fn push_transcript_rows_focus_and_reconnect_do_not_poll_or_duplicate() {
    let (world, peer, mut terminal) = adversarial_world("push", 28, 110);
    terminal.wait_for("first subscriber", Duration::from_secs(8), |t| {
        t.shown("to w1 ·")
            && peer.call_count("agents.list") == 1
            && peer.call_count("events.subscribe") == 1
    });
    let update = json!({"sessionUpdate":"agent_message_chunk","messageId":"m1","content":{"type":"text","text":"PUSHED_HELLO"}});
    peer.add_entry(json!({"at":1,"update":update}));
    peer.event(json!("w1"), json!({"type":"update","data":update}));
    wait_shown(&mut terminal, "PUSHED_HELLO");
    peer.disconnect_first_subscriber();
    terminal.wait_for("subscriber reconnected", Duration::from_secs(8), |_| {
        peer.call_count("events.subscribe") == 2 && peer.call_count("transcript.get") == 2
    });
    terminal.wait_for("reconnected transcript", Duration::from_secs(8), |t| {
        t.shown("PAGE_CAUGHT_UP") && !t.shown("Disconnected")
    });
    assert_eq!(terminal.screen().matches("PUSHED_HELLO").count(), 1);
    peer.push_notification("lagged", json!({}));
    terminal.wait_for("lag resubscribe", Duration::from_secs(8), |_| {
        peer.call_count("events.subscribe") == 3 && peer.call_count("transcript.get") == 3
    });
    peer.push_notification("resync", json!({"id":"w1"}));
    terminal.wait_for("transcript resync", Duration::from_secs(8), |_| {
        peer.call_count("transcript.get") == 4
    });
    peer.push_row(json!({"id":"w2","name":"w2","role":"worker","depth":0,"harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"thinking","openRequests":0}));
    terminal.key(b"\t\rj\r");
    terminal.wait_for("focus follows selection", Duration::from_secs(8), |t| {
        t.shown("to w2 ·") && t.shown("thinking") && peer.call_count("transcript.get") == 5
    });
    terminal.collect(Duration::from_millis(800));
    assert_eq!(peer.call_count("agents.list"), 3);
    assert_eq!(peer.call_count("requests.list"), 3);
    assert_eq!(peer.call_count("transcript.get"), 5);
    quit_case(&world, &mut terminal);
}

#[test]
fn pending_attach_keeps_pushes_flowing_and_ctrl_c_interrupts_its_wait() {
    let (world, peer, mut terminal) = adversarial_world("attach", 28, 110);
    terminal.key(b" oa");
    terminal.wait_for("attach request pending", Duration::from_secs(8), |t| {
        peer.begins().len() == 1
            && t.shown("Attach to w1: waiting for turn")
            && t.shown("Ctrl+C: interrupt w1")
    });
    peer.push_row(json!({"id":"w2","name":"w2","role":"worker","depth":0,"harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"thinking","openRequests":0}));
    assert_eq!(peer.call_count("agents.list"), 1);
    terminal.key(b"\x03");
    terminal.wait_for("attach interrupted", Duration::from_secs(8), |_| {
        peer.interrupts().len() == 1
    });
    assert_eq!(peer.interrupts()[0]["id"], "w1");
    terminal.wait_for("foreground command", Duration::from_secs(8), |_| {
        world.path("rt/foreground-ran").exists()
    });
    wait_shown(&mut terminal, "Attach to w1: lease retained");
    assert!(terminal.shown("Check: attach to w1"));
    assert_eq!(peer.ends(), vec![json!({"id":"w1","leaseId":"L1"})]);
    quit_case(&world, &mut terminal);
}

fn graphics_case(mode: &str, expected: &str, kitty: bool) {
    let (world, peer, mut terminal) = adversarial_world(mode, 28, 110);
    let query = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";
    terminal.wait_for("terminal capability query", Duration::from_secs(8), |t| {
        t.output_contains(query)
    });
    if mode == "graphics" {
        terminal.send(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22;52c");
        terminal.wait_for("kitty graphics transfer", Duration::from_secs(30), |t| {
            count_bytes(t.output(), b"\x1b_Ga=T,U=1,f=100,") >= 2
                && t.output()
                    .windows("\u{10eeee}".len())
                    .any(|w| w == "\u{10eeee}".as_bytes())
        });
        assert!(terminal.output_contains(b"\x1b_Ga=T,U=1,f=100,t=d,i="));
        assert!(terminal.output_contains(b",q=2,"));
    } else {
        match mode {
            "graphics-da1" => terminal.send(b"\x1b[?62;22c"),
            "graphics-late" => {}
            "graphics-split-late" | "graphics-abandoned-apc" => terminal.send(b"\x1b_Gi=31;O"),
            "graphics-abandoned-da1" => terminal.send(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;"),
            "graphics-split-da1" => terminal.send(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;"),
            _ => unreachable!(),
        }
        terminal.wait_for("text fallback", Duration::from_secs(30), |t| {
            t.shown("[image: image/png 1×1]") && t.shown("Start")
        });
        assert!(
            !terminal
                .output()
                .windows(b"\x1b_Ga=".len())
                .any(|w| w == b"\x1b_Ga=")
        );
        assert!(
            !terminal
                .output()
                .windows("\u{10eeee}".len())
                .any(|w| w == "\u{10eeee}".as_bytes())
        );
    }
    if mode == "graphics-late" {
        terminal.send(b"ibefore=31;OK");
        terminal.send(b"\x1b_Gi=31;");
        // Let the input loop read the fragment separately, within the grace period.
        terminal.collect(Duration::from_millis(50));
        terminal.send(b"OK\x1b\\after\r");
    } else if mode == "graphics-split-late" {
        terminal.send(b"K\x1b\\iplain\r");
    } else if mode == "graphics-split-da1" {
        terminal.send(b"22;");
        terminal.collect(Duration::from_millis(50));
        terminal.send(b"52ciplain\r");
    } else if mode == "graphics-abandoned-apc" {
        terminal.send(b"iplain123");
        wait_shown(&mut terminal, "plain123");
        terminal.send(b"\r");
    } else {
        terminal.send(b"iplain\r");
    }
    terminal.wait_for("editor input delivered", Duration::from_secs(8), |_| {
        peer.sent().len() == 1
    });
    assert_eq!(peer.sent()[0]["text"], expected);
    if kitty {
        assert!(
            terminal
                .output()
                .windows(b"\x1b_Ga=T,U=1,f=100,".len())
                .any(|w| w.starts_with(b"\x1b_Ga=T,U=1,f=100,"))
        );
    }
    terminal.wait_for("graphics draft cleared", Duration::from_secs(8), |t| {
        !t.screen()
            .lines()
            .rev()
            .take(4)
            .any(|line| line.contains(expected))
            && !t.shown("Action pending")
    });
    quit_case(&world, &mut terminal);
}

#[test]
fn kitty_graphics_answered_places_images_and_diagrams() {
    graphics_case("graphics", "plain", true);
}
#[test]
fn kitty_graphics_da1_only_keeps_text_placeholders() {
    graphics_case("graphics-da1", "plain", false);
}
#[test]
fn kitty_graphics_late_reply_preserves_real_editor_input() {
    graphics_case("graphics-late", "before=31;OKafter", false);
}
#[test]
fn kitty_graphics_reply_split_across_timeout_does_not_leak() {
    graphics_case("graphics-split-late", "plain", false);
}
#[test]
fn kitty_graphics_split_da1_is_consumed_without_interleaved_keys() {
    graphics_case("graphics-split-da1", "plain", false);
}
#[test]
fn kitty_graphics_abandoned_da1_preserves_owner_input() {
    graphics_case("graphics-abandoned-da1", "plain", false);
}
#[test]
fn kitty_graphics_abandoned_apc_replays_owner_input_while_idle() {
    graphics_case("graphics-abandoned-apc", "plain123", false);
}

#[test]
fn external_review_opens_only_unlanded_changes_and_offers_notes_on_return() {
    let world = &mut World::for_tui();
    let repo = world.init_repo("review-repo", "seed.txt", "base\n", true);
    // Fetch the repository's own local Git export once. The remote-tracking
    // main stays behind when the local landing bookmark later moves.
    world.jj(
        &repo,
        &["git", "remote", "add", "origin", repo.to_str().unwrap()],
    );
    world.jj(&repo, &["git", "fetch", "--remote", "origin"]);
    world.jj(
        &repo,
        &[
            "config",
            "set",
            "--repo",
            "revset-aliases.\"trunk()\"",
            "main@origin",
        ],
    );
    let fake_mux = world.path("fake zmx.sh");
    fs::write(
        &fake_mux,
        r#"
set -eu
case "$1" in
  list)
    for session in "$ZMX_DIR"/r-*; do [ ! -f "$session" ] || basename "$session"; done
    ;;
  attach)
    session="$ZMX_DIR/$2"
    shift 2
    if [ -f "$session" ]; then
      if [ -f "$HOME/detach-again" ]; then
        rm "$HOME/detach-again"
      else
        rm "$session"
        if [ -f "$HOME/lose-review-on-attach" ]; then "$@"; fi
      fi
    else
      "$@"
      : > "$session"
    fi
    ;;
  *) exit 99 ;;
esac
"#,
    )
    .unwrap();
    world.extra_env.push((
        "DEMI_ZMX_COMMAND".into(),
        json!(["/bin/sh", fake_mux]).to_string(),
    ));
    let fake_viewer = world.path("fake tuicr.sh");
    fs::write(&fake_viewer, r#"
set -eu
case "$1 $2" in
  'review list')
    if test -f "$HOME/wrong-session" || ! test -f "$HOME/viewer-argv"; then
      printf '[]\n'
    else
      row=$(tail -1 "$HOME/viewer-argv")
      printf '[{"slug":"%s","kind":"local","path":"%s/%s.json"}]\n' "$row" "$HOME" "$row"
    fi
    ;;
  'review comments')
    test "$3" = --session
    row=$(tail -1 "$HOME/viewer-argv")
    test "$4" = "$HOME/$row.json"
    printf '[{"id":"note-1","path":"seed.txt","start_line":1,"end_line":1,"side":"old","lifecycle_state":"local_draft","content":"%s"}]\n' "$(cat "$HOME/note")"
    ;;
  '--no-update-check -r')
    printf '%s\n' "$3" >> "$HOME/viewer-argv"
    printf 'tuicr-session: %s\n' "$3" >&2
    ;;
  *) exit 99 ;;
esac
"#).unwrap();
    world.config(format!(
        "[review]\ncommand = {}\n",
        json!(["/bin/sh", fake_viewer])
    ));
    world.expect_prompt("review my change", "lead ready");
    world.ok(&[
        "agent",
        "dispatch",
        "--cwd",
        repo.to_str().unwrap(),
        "--isolated",
        "--base",
        "main",
        "--name",
        "review-lead",
        "review my change",
    ]);
    let lead = world.until("review-lead", "settled with diffstat", |row| {
        row["status"] == "idle" && row["diffstat"].is_object()
    });
    let id = lead["id"].as_str().unwrap();
    let cwd = PathBuf::from(lead["cwd"].as_str().unwrap());
    let base = lead["workspaceBase"].as_str().unwrap();
    let pid = pi_pid(world, id, 1);
    let target = || {
        world
            .client()
            .ok("workspaces.unlandedReviewTarget", json!({"id": id}))
    };
    let recorded = || {
        world.jj(
            &cwd,
            &[
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                "@",
                "-T",
                "commit_id",
            ],
        )
    };
    let invocations = || fs::read_to_string(world.path("home/viewer-argv")).unwrap();

    let mut terminal = TuiPty::spawn(world, 29, 144, &[]);
    wait_shown(&mut terminal, "to director ·");
    choose_project_chat(&mut terminal, "review-lead");
    terminal.key(b" e");
    wait_shown(&mut terminal, "Review for review-lead failed");
    terminal.key(b"m");
    wait_shown(&mut terminal, "No recorded unlanded changes");
    terminal.key(pty::ESC);
    assert!(!world.path("home/viewer-argv").exists());

    fs::write(cwd.join("seed.txt"), "first pass\n").unwrap();
    let first = world.jj(&cwd, &["log", "--no-graph", "-r", "@", "-T", "commit_id"]);
    world.jj(&cwd, &["new"]);
    fs::write(cwd.join("seed.txt"), "second pass\n").unwrap();
    let tip = world.jj(&cwd, &["log", "--no-graph", "-r", "@", "-T", "commit_id"]);
    assert_eq!(
        target()["tip"],
        tip,
        "recorded nonempty working commit included"
    );
    world.jj(&cwd, &["new"]);
    let empty_head = recorded();
    fs::write(cwd.join("seed.txt"), "unsnapshotted newer edit\n").unwrap();
    assert_eq!(target()["tip"], tip, "trailing empty commit skipped");
    assert_eq!(recorded(), empty_head, "range lookup must not snapshot");
    // Ordinary chat turns can refresh workspace stats and snapshot the lead.
    fs::write(cwd.join("seed.txt"), "second pass\n").unwrap();

    fs::write(world.path("home/note"), "Keep this edge case.").unwrap();
    terminal.key(b" e");
    wait_shown(
        &mut terminal,
        "Notes added to review-lead’s draft; Send to deliver",
    );
    let first_view = format!("commit_id({base})..commit_id({tip})\n");
    assert_eq!(invocations(), first_view);
    assert_eq!(pi_pid(world, id, 1), pid, "review changed Pi writer");
    assert!(
        !world
            .ok(&["data", "transcript", "review-lead"])
            .contains("Keep this edge case.")
    );
    let feedback = |base: &str, note: &str| {
        format!(
            "Review feedback from tuicr session opened for JJ {base}..{tip}\n\nLine locations are viewer-relative; tuicr does not export each note's commit subset or the old path of a rename. Verify the anchors before editing.\n\nseed.txt (old 1)\n{note}"
        )
    };
    world.expect_prompt(
        &feedback(base, "Keep this edge case."),
        "review feedback received",
    );
    terminal.key(b"\r");
    wait_shown(&mut terminal, "review feedback received");

    // The same live viewer resumes despite a changed unlanded range.
    world.jj(&repo, &["bookmark", "move", "main", "--to", &first]);
    assert_eq!(
        world.jj(
            &repo,
            &["log", "--no-graph", "-r", "trunk()", "-T", "commit_id"]
        ),
        base
    );
    assert_eq!(
        target()["base"],
        first,
        "use current local main, not its cached remote"
    );
    terminal.send(b"existing draft");
    terminal.key(pty::ESC);
    fs::write(world.path("home/note"), "Edited note, same ID.").unwrap();
    fs::write(world.path("home/detach-again"), "").unwrap();
    terminal.key(b" e");
    wait_shown(
        &mut terminal,
        "review-lead’s draft unchanged; new notes remain in tuicr",
    );
    assert_eq!(invocations(), first_view);
    world.expect_prompt("existing draft", "draft sent");
    terminal.key(b"\r");
    wait_shown(&mut terminal, "draft sent");
    terminal.key(b" e");
    terminal.wait_for("edited review note staged", WAIT, |t| {
        t.shown("Notes added to review-lead’s draft; Send to deliver")
            && t.shown("Edited note, same ID.")
    });
    assert_eq!(invocations(), first_view);
    world.expect_prompt(
        &feedback(base, "Edited note, same ID."),
        "edited feedback received",
    );
    terminal.key(b"\r");
    wait_shown(&mut terminal, "edited feedback received");

    // A new pass starts at current trunk, not at the dispatch base.
    fs::write(world.path("home/note"), "Second pass review.").unwrap();
    terminal.key(b" e");
    let both = format!("{first_view}commit_id({first})..commit_id({tip})\n");
    terminal.wait_for("new review range and note staged", WAIT, |t| {
        invocations() == both
            && t.shown("Notes added to review-lead’s draft; Send to deliver")
            && t.shown("Second pass review.")
    });
    assert_eq!(invocations(), both);
    world.expect_prompt(
        &feedback(&first, "Second pass review."),
        "second feedback received",
    );
    terminal.key(b"\r");
    wait_shown(&mut terminal, "second feedback received");
    terminal.key(b" e");
    terminal.wait_for(
        "review ends without staging already staged notes",
        WAIT,
        |t| t.shown("Review viewer ended") && !t.shown("Notes added to review-lead’s draft"),
    );
    assert_eq!(invocations(), both);
    terminal.key(b"\r");
    assert_eq!(pi_pid(world, id, 1), pid);

    // Reopen the exact same bound file and refuse an attach race without relaunch.
    terminal.key(b" e");
    terminal.wait_for("review detaches and retains the bound session", WAIT, |t| {
        invocations().lines().count() == 3 && t.shown("Review detached")
    });
    fs::write(world.path("home/lose-review-on-attach"), "").unwrap();
    terminal.key(b" e");
    wait_shown(&mut terminal, "Review viewer is no longer available");
    assert_eq!(invocations().lines().count(), 3);
    assert_eq!(recorded(), empty_head);
    world.jj(&repo, &["bookmark", "move", "main", "--to", &tip]);
    terminal.key(b" e");
    wait_shown(&mut terminal, "No recorded unlanded");
    terminal.key(b"m");
    wait_shown(&mut terminal, "No recorded unlanded changes");
    terminal.key(pty::ESC);
    assert_eq!(invocations().lines().count(), 3);
    quit_case(world, &mut terminal);
}

#[test]
fn quitting_before_an_attach_is_dispatched_does_not_claim_a_writer_handoff() {
    let (world, peer, mut terminal) = adversarial_world("pending", 28, 110);
    terminal.key(b"ihold this send\r");
    terminal.wait_for("ordinary send observed but not acknowledged", WAIT, |t| {
        peer.sent().len() == 1 && t.shown("Sending to w1")
    });
    terminal.key(b"\x1b[27u oa");
    wait_shown(&mut terminal, "Attach to w1: queued locally");
    assert!(peer.begins().is_empty());
    terminal.key(b"q");
    wait_shown(&mut terminal, "Quit drops the unsent request.");
    terminal.key(b"\x1b[113;1:3uq");
    let status = terminal.wait_exit(WAIT);
    assert!(status.success(), "{status}");
    assert_terminal_restored(&world, &terminal);
    assert!(peer.begins().is_empty() && peer.ends().is_empty());
    let output = String::from_utf8_lossy(terminal.output());
    assert!(
        output.contains("quit before the attach to w1 was sent. Demi did not start this attach")
    );
    assert!(!output.contains("keeps the handoff"));
}

#[test]
fn quitting_during_an_attach_wait_explains_the_retained_lease() {
    let (world, peer, mut terminal) = adversarial_world("attach-quit", 28, 110);
    terminal.key(b" oa");
    terminal.wait_for("attach starts", Duration::from_secs(8), |_| {
        !peer.begins().is_empty()
    });
    terminal.confirm_quit();
    let status = terminal.wait_exit(Duration::from_secs(8));
    assert!(status.success(), "{status}");
    let screen = String::from_utf8_lossy(terminal.output());
    assert!(
        screen.contains("The lease status is not confirmed"),
        "{screen}"
    );
    assert!(screen.contains("`demi repair attach --id "), "{screen}");
    assert!(
        screen.contains("quitting did not cancel the request"),
        "{screen}"
    );
    assert!(
        !screen.contains("parked") && !screen.contains("demi agent resume"),
        "{screen}"
    );
    assert_terminal_restored(&world, &terminal);
}

#[test]
fn tui_sends_from_editor_and_restores_the_terminal() {
    let world = World::for_tui();
    let repo = world.init_repo("repo", "a.txt", "base contents\n", true);
    let capture =
        include_str!("../../../../fixtures/pi/pi-ext-ui-select-answer-then-abort-pending.jsonl");
    let question = common::pi_capture(capture, "out", |v| {
        v["type"] == "extension_ui_request" && v["method"] == "select"
    });
    let choice = question["options"][1].as_str().unwrap();
    let id = &question["id"];
    world.scripted(json!({"reusable":common::pi_telemetry(),"steps":[
        {"expect":{"type":"prompt","message":"choose a colour","streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":"choose a colour"}}},
            {"record":question}
        ]},
        {"expect":{"type":"extension_ui_response","id":id,"value":choice},"emit":[
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"thanks for choosing blue"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"thanks for choosing blue"}]}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]},
        common::pi_text_exchange("message from pty", "received the editor text")
    ]}));
    world.ok(&[
        "agent",
        "dispatch",
        "--cwd",
        repo.to_str().unwrap(),
        "--isolated",
        "--base",
        "main",
        "choose a colour",
    ]);
    let row = world.until("w1", "show the Pi question", |r| r["openRequests"] == 1);
    let workspace = PathBuf::from(row["cwd"].as_str().unwrap());
    assert!(workspace.starts_with(world.path("home/data/demi/workspaces")));
    let jj_before = world.jj(&workspace, &["status"]);
    assert!(jj_before.contains("no changes"), "{jj_before}");

    let mut tui = TuiPty::spawn_in(&world, &workspace, 28, 110);
    tui.wait_for("initial director chat and inbox title", WAIT, |p| {
        p.shown("to director ·") && p.output_contains(&title_marker(1))
    });
    choose_project_chat(&mut tui, "w1");
    tui.send(b" i");
    wait_shown(&mut tui, "Inbox");
    tui.send(b"\r");
    tui.wait_for("captured selection prompt", WAIT, |p| {
        p.shown("Which color?")
    });
    let inbox_zero_before = title_occurrences(&tui, 0);
    tui.send(b"j\r");
    tui.wait_for("answer acknowledged", WAIT, |p| {
        title_occurrences(p, 0) > inbox_zero_before && !p.shown("Which color?")
    });
    world.idle("w1");
    tui.send(&[pty::ESC, pty::ESC, b"j"].concat());
    tui.wait_for("answer visible in selected transcript", WAIT, |p| {
        p.shown("thanks for choosing blue")
    });
    tui.send(b"imessage from pty\r");
    tui.wait_for("turn rendered without a pending draft", WAIT, |p| {
        p.shown("received the editor text")
            && !p.shown("Action pending")
            && !p
                .screen_rows()
                .iter()
                .rev()
                .take(4)
                .any(|row| row.contains("message from pty"))
    });
    tui.quit();
    assert_terminal_restored(&world, &tui);
    world.check_script_exit("w1");
    assert_eq!(world.row("director")["lifecycle"]["state"], "running");
    assert_eq!(world.jj(&workspace, &["status"]), jj_before);
    assert_eq!(
        fs::read_to_string(workspace.join("a.txt")).unwrap(),
        "base contents\n"
    );
}

#[test]
fn inbox_custom_answer_stays_focused_and_escape_returns_to_choices() {
    custom_answer_journey(110);
    custom_answer_journey(65);
}

fn custom_answer_journey(columns: u16) {
    let world = World::for_tui();
    let first_input = world.pi_gate("select acknowledged before custom input opens");
    let options = json!([
        "1. red — Choose red.",
        "2. blue — Choose blue.",
        "3. Type something."
    ]);
    let select = |id| {
        json!({"type":"extension_ui_request","id":id,"method":"select",
        "title":"[Color] Which color?\n\n--- 1. red preview ---\nA preview", "options":options})
    };
    let input = |id| {
        json!({"type":"extension_ui_request","id":id,"method":"input",
        "title":"[Color] Which color?\n\n1. red — Choose red.\n2. blue — Choose blue.\n\nType your answer:", "placeholder":""})
    };
    world.scripted(json!({"reusable":common::pi_telemetry(),"steps":[
        {"expect":{"type":"prompt","message":"ask for a color","streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"tool_execution_start","toolName":"ask_user_question","toolCallId":"ask"}},
            {"record":select("first-select")}
        ]},
        {"expect":{"type":"extension_ui_response","id":"first-select","value":options[2]},
            "emit":[{"wait":first_input.path()}, {"record":input("first-input")}]}, 
        {"expect":{"type":"extension_ui_response","id":"first-input","cancelled":true},
            "emit":[{"record":select("second-select")}]},
        {"expect":{"type":"extension_ui_response","id":"second-select","value":options[2]},
            "emit":[{"record":input("second-input")}]},
        {"expect":{"type":"extension_ui_response","id":"second-input","value":"forest green"},"emit":[
            {"record":{"type":"tool_execution_end","toolName":"ask_user_question","toolCallId":"ask","result":{}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}
    ]}));
    world.ok(&["agent", "dispatch", "ask for a color"]);
    world.until("w1", "question is open", |r| r["openRequests"] == 1);
    let mut tui = TuiPty::spawn(&world, 30, columns, &[]);
    tui.wait_for("initial request title", WAIT, |t| {
        t.output_contains(&title_marker(1))
    });
    tui.send(b" i");
    wait_shown(&mut tui, "Inbox");
    tui.send(b"\r");
    wait_shown(&mut tui, "A preview");
    tui.send(b"jj\r");
    let release = first_input.wait_for_peer();
    tui.wait_for("inbox stays visible after acknowledgment", WAIT, |t| {
        t.shown("Waiting for the next question step") && !t.shown("Action pending")
    });
    release.release();
    wait_shown(&mut tui, "Type your answer:");
    tui.send(b"discard this draft");
    wait_shown(&mut tui, "discard this draft");
    tui.send(pty::ESC);
    wait_shown(&mut tui, "A preview");
    assert!(!tui.shown("discard this draft"));
    tui.send(b"\r"); // The custom option is still selected.
    wait_shown(&mut tui, "Type your answer:");
    assert!(!tui.shown("discard this draft"));
    let inbox_zero_before = title_occurrences(&tui, 0);
    tui.send(b"forest green\r");
    tui.wait_for("final answer leaves the inbox", WAIT, |t| {
        title_occurrences(t, 0) > inbox_zero_before && !t.shown("Type your answer:")
    });
    world.idle("w1");
    tui.quit();
    assert_terminal_restored(&world, &tui);
    world.check_script_exit("w1");
}

#[test]
fn tui_starts_the_global_director_and_fresh_sessions_preserve_children_and_history() {
    global_director_journey("director");
    global_director_journey("Demi");
}

fn global_director_journey(director_name: &str) {
    let world = World::for_tui();
    if director_name != "director" {
        world.config("[director]\nname = 'Demi'\n");
    }
    world.scripted_role(
        "director",
        json!({
            "reusable":common::pi_telemetry(),
            "cases":[[common::pi_text_exchange("owner request", "director reply")]]
        }),
    );
    let mut terminal = TuiPty::spawn(&world, 28, 140, &[]);
    let end = Instant::now() + Duration::from_secs(12);
    loop {
        terminal.collect(Duration::from_millis(50));
        let rows = world.rows();
        let idle = rows
            .iter()
            .any(|row| row["role"] == "director" && row["status"] == "idle");
        if terminal.shown(&format!("to {director_name} ·")) && idle {
            break;
        }
        assert!(
            Instant::now() < end,
            "TUI did not show idle director: {}",
            terminal.screen()
        );
    }
    terminal.send(b"iowner request\r");
    terminal.wait_for(
        "director reply rendered in the PTY",
        Duration::from_secs(12),
        |t| t.shown("director reply"),
    );
    terminal.wait_for("draft cleared", Duration::from_secs(10), |t| {
        let prompt = t
            .screen_rows()
            .into_iter()
            .rev()
            .take(2)
            .collect::<Vec<_>>()
            .join("\\n");
        prompt.contains("INSERT")
            && !prompt.contains("owner request")
            && !prompt.contains("Action pending")
    });
    let old = world
        .rows()
        .into_iter()
        .find(|row| row["role"] == "director")
        .unwrap();
    let old_id = old["id"].as_str().unwrap().to_owned();
    let mut director_client = world.agent_client(&old_id);
    let child_id = director_client.id(
        "agents.spawn",
        json!({
            "role":"worker",
            "cwd":world.path("work"),
            "name":"director-child"
        }),
    );
    let until = Instant::now() + WAIT;
    let mut children = world.rows();
    while !children.iter().any(|row| row["name"] == "director-child") {
        assert!(
            Instant::now() < until,
            "child was not created: {children:?}"
        );
        thread::sleep(Duration::from_millis(25));
        children = world.rows();
    }
    assert!(children.iter().any(|row| row["id"] == child_id));
    assert_eq!(
        children.iter().find(|row| row["id"] == old_id).unwrap()["id"],
        old_id
    );
    assert!(
        world
            .ok(&["agent", "director", "recreate"])
            .contains("fresh director session")
    );
    let end = Instant::now() + WAIT;
    let mut rows = world.rows();
    while !rows
        .iter()
        .any(|row| row["role"] == "director" && row["status"] == "idle")
    {
        assert!(
            Instant::now() < end,
            "fresh director did not become idle: {rows:?}"
        );
        thread::sleep(Duration::from_millis(25));
        rows = world.rows();
    }
    let directors: Vec<_> = rows
        .iter()
        .filter(|row| row["role"] == "director")
        .collect();
    assert_eq!(directors.len(), 1);
    let new = directors[0];
    assert_ne!(new["id"], old_id);
    assert_eq!(new["name"], director_name);
    assert_eq!(new["depth"], 0);
    assert_eq!(new["parentId"], Value::Null);
    assert_eq!(new["workspaceId"], Value::Null);
    assert_eq!(
        new["cwd"],
        world
            .path("home/data/demi/director")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(new["status"], "idle");
    let retired = rows.iter().find(|row| row["id"] == old_id).unwrap();
    assert_eq!(retired["role"], "worker");
    assert_eq!(retired["parentId"], Value::Null);
    assert_eq!(retired["depth"], 1);
    assert_eq!(retired["lifecycle"]["state"], "stopped");
    let child = rows.iter().find(|row| row["id"] == child_id).unwrap();
    assert_eq!(child["parentId"], new["id"]);
    assert_eq!(child["depth"], 1);
    assert!(
        world
            .ok(&["data", "transcript", &old_id])
            .contains("director reply")
    );
    terminal.wait_for("replacement director chat", WAIT, |t| {
        t.shown(&format!("to {director_name} ·")) && !t.shown("director reply")
    });
    terminal.key(&[pty::ESC, pty::ESC].concat());
    choose_project_chat(&mut terminal, retired["name"].as_str().unwrap());
    wait_shown(&mut terminal, "director reply");
    terminal.quit();
    assert_terminal_restored(&world, &terminal);
}

fn chat_header_project_journey(cols: u16) {
    let mut world = World::for_tui();
    world.expect_case(
        "worker",
        vec![common::pi_text_exchange("Lead instruction", "Lead reply")],
    );
    world.expect_case(
        "worker",
        vec![common::pi_text_exchange(
            "Nested instruction",
            "Nested reply",
        )],
    );
    world.start_daemon(&[]);
    let director = common::ensure_director(&mut world.client());
    let peer = world
        .client()
        .id("director.create", json!({"name":"zz-Peer"}));
    world.idle("zz-Peer");
    let mut director_client = world.agent_client(&director);
    let lead = director_client.id(
        "agents.spawn",
        json!({"role":"worker", "cwd":world.path("work"), "name":"Lead"}),
    );
    world.idle("Lead");
    let mut lead_client = world.agent_client(&lead);
    let nested = lead_client.id(
        "agents.spawn",
        json!({"role":"worker", "cwd":world.path("work"), "name":"Nested"}),
    );
    world.idle("Nested");
    assert_eq!(world.row("Nested")["id"].as_str(), Some(nested.as_str()));
    let result_prompt = format!(
        "<agent-result id=\"{lead}\" name=\"Lead\" turn=\"1\" status=\"done\" prompted_by=\"owner\" prompt=\"Lead instruction\">\nLead reply\n</agent-result>"
    );
    let mut result_exchange = common::pi_text_exchange(&result_prompt, "Lead task complete");
    result_exchange["expect"]["streamingBehavior"] = json!("followUp");
    world.expect_case("director", vec![result_exchange]);
    let nested_result_prompt = format!(
        "<agent-result id=\"{nested}\" name=\"Nested\" turn=\"1\" status=\"done\" prompted_by=\"owner\" prompt=\"Nested instruction\">\nNested reply\n</agent-result>"
    );
    let mut nested_result_exchange =
        common::pi_text_exchange(&nested_result_prompt, "Nested task complete");
    nested_result_exchange["expect"]["streamingBehavior"] = json!("followUp");
    world.expect_case("worker", vec![nested_result_exchange]);
    let lead_followup_prompt = format!(
        "<agent-result id=\"{lead}\" name=\"Lead\" turn=\"2\" status=\"done\">\nNested task complete\n</agent-result>"
    );
    let mut lead_followup_exchange =
        common::pi_text_exchange(&lead_followup_prompt, "Nested summary acknowledged");
    lead_followup_exchange["expect"]["streamingBehavior"] = json!("followUp");
    world.expect_case("director", vec![lead_followup_exchange]);

    let mut terminal = TuiPty::spawn(&world, 28, cols, &[]);
    terminal.wait_for("director transcript ready", WAIT, |t| {
        t.shown("to director ·")
    });
    assert!(
        !terminal.shown("Agents") && !terminal.shown("Threads"),
        "the header must not reserve a permanent sidebar:\n{}",
        terminal.screen()
    );
    terminal.send(b"iAgenda draft");
    wait_shown(&mut terminal, "Agenda draft");

    // Escape returns to Transcript; two Tabs reach Directors and Projects.
    terminal.send(&[pty::ESC, pty::ESC, b"\t\r"].concat());
    terminal.wait_for("director chooser", WAIT, |t| {
        t.shown("Directors") && t.shown("director") && t.shown("zz-Peer")
    });
    terminal.send(b"j\r");
    terminal.wait_for("peer director selected", WAIT, |t| {
        t.shown("to zz-Peer ·") && !t.shown("Agenda draft")
    });
    terminal.send(b"\t\rk\r");
    terminal.wait_for("primary director restored", WAIT, |t| {
        t.shown("to director ·") && t.shown("Agenda draft")
    });

    terminal.send(b"\t\t\r");
    terminal.wait_for("project chooser", WAIT, |t| {
        t.shown("Projects") && t.shown("General") && t.shown("Lead")
    });
    terminal.send(b"j\r");
    terminal.wait_for("Lead selected without the director draft", WAIT, |t| {
        t.shown("to Lead ·") && !t.shown("Agenda draft") && !t.shown("Projects")
    });
    assert!(
        !world
            .ok(&["data", "transcript", "director"])
            .contains("Lead instruction")
    );

    terminal.send(b"iLead instruction\r");
    terminal.wait_for("lead-only response", WAIT, |t| {
        t.shown("to Lead ·") && t.shown("Lead reply")
    });
    let lead_transcript = world.ok(&["data", "transcript", "Lead"]);
    assert!(
        lead_transcript.contains("Lead instruction"),
        "{lead_transcript}"
    );
    assert!(lead_transcript.contains("Lead reply"), "{lead_transcript}");
    assert!(
        !world
            .ok(&["data", "transcript", "Nested"])
            .contains("Lead instruction")
    );

    // The same Projects chooser exposes the deeper agent as its own target.
    terminal.send(b"\x1b[27u\x1b[27u\t\t\r");
    terminal.wait_for("collapsed Lead branch", WAIT, |t| {
        t.shown("Projects") && t.shown("▸ Lead") && !t.shown("Nested")
    });
    terminal.send(b"\x1b[C");
    terminal.wait_for("nested project row", WAIT, |t| {
        t.shown("▾ Lead") && t.shown("Nested")
    });
    terminal.send(b"j\r");
    terminal.wait_for("deep agent selected from Projects", WAIT, |t| {
        t.shown("to Nested ·") && !t.shown("Agenda draft") && !t.shown("Projects")
    });
    terminal.send(b"iNested instruction\r");
    terminal.wait_for("nested-only response", WAIT, |t| {
        t.shown("to Nested ·") && t.shown("Nested reply")
    });
    let nested_transcript = world.ok(&["data", "transcript", "Nested"]);
    assert!(
        nested_transcript.contains("Nested instruction")
            && nested_transcript.contains("Nested reply"),
        "{nested_transcript}"
    );
    // The real Nested transcript confirms the deep recipient received this prompt.

    // General selects the actual director and restores its independent draft.
    terminal.send(b"\x1b[27u\x1b[27u\t\t\r");
    terminal.wait_for("project chooser for General", WAIT, |t| {
        t.shown("Projects") && t.shown("General") && t.shown("Lead")
    });
    terminal.send(b"k\r");
    terminal.wait_for("General and the director draft restored", WAIT, |t| {
        t.shown("to director ·") && t.shown("Agenda draft") && !t.shown("Projects")
    });

    terminal.send(b"\t\rj\r");
    terminal.wait_for("second root chooser selected", WAIT, |t| {
        t.shown("to zz-Peer ·") && !t.shown("Agenda draft")
    });
    terminal.send(b"\t\rk\r");
    terminal.wait_for("director draft survives root switching", WAIT, |t| {
        t.shown("to director ·") && t.shown("Agenda draft")
    });
    assert_eq!(world.row("zz-Peer")["id"], peer);
    assert!(
        !terminal.shown("Agents") && !terminal.shown("Threads"),
        "the header must remain sidebar-free:\n{}",
        terminal.screen()
    );
    terminal.quit();
    assert_terminal_restored(&world, &terminal);
}

#[test]
fn chat_header_switches_projects_and_restores_drafts_at_narrow_and_wide_widths() {
    for cols in [40, 120] {
        chat_header_project_journey(cols);
    }
}

#[test]
fn tui_director_chooser_switches_real_peer_threads_and_restores_the_descendant_draft() {
    let mut world = World::for_tui();
    let repo = world.init_repo("RailRepo", "seed", "rail", true);
    world.scripted_role(
        "director",
        json!({
            "reusable": common::pi_telemetry(),
            "cases": [[common::pi_text_exchange("Peer request", "Peer reply")]],
        }),
    );
    world.start_daemon(&[]);
    let primary = common::ensure_director(&mut world.client());
    world.idle("director");
    let child = world.agent_client(&primary).id(
        "agents.spawn",
        json!({"role":"worker", "cwd":repo, "name":"rail-child", "workspace":{"kind":"shared"}}),
    );
    world.idle("rail-child");
    assert_eq!(world.row("rail-child")["parentId"], primary);
    assert_ne!(child, primary);

    let mut tui = TuiPty::spawn(&world, 28, 120, &[]);
    tui.wait_for("primary transcript ready", WAIT, |t| {
        t.shown("to director ·")
    });
    tui.send(b" wj\r");
    tui.wait_for("child selected from Projects", WAIT, |t| {
        t.shown("to rail-child ·")
    });
    tui.send(b"iDescendant draft");
    tui.wait_for("descendant selected with an unsent draft", WAIT, |t| {
        t.shown("to rail-child ·") && t.shown("Descendant draft")
    });

    tui.send(&[pty::ESC, b" br"].concat());
    tui.wait_for("repository boards open without a sidebar", WAIT, |t| {
        t.shown("Repository Boards") && t.shown("/RailRepo")
    });
    tui.send(pty::ESC);
    tui.wait_for(
        "closing repository boards restores the chat and unsent draft",
        WAIT,
        |t| t.shown("to rail-child ·") && t.shown("Descendant draft"),
    );

    tui.send(b" nz-Peer\t");
    tui.wait_for("optional workspace picker opens", WAIT, |t| {
        t.shown("Create peer director")
            && t.shown("Repository associations: none")
            && t.shown("[ ]")
            && t.shown("/RailRepo")
    });
    tui.send(b" ");
    wait_shown(&mut tui, "1 selected");
    tui.send(b"\r");
    tui.wait_for("new peer selected", WAIT, |t| {
        t.shown("to z-Peer ·") && !t.shown("Descendant draft")
    });
    let peer = world.idle("z-Peer");
    let mut peer_client = world.agent_client(peer["id"].as_str().unwrap());
    let boards = peer_client.ok("boards.repos", json!({}));
    assert_eq!(boards[0]["repoRoot"], json!(repo.canonicalize().unwrap()));
    tui.send(b"iPeer request\r");
    wait_shown(&mut tui, "Peer reply");
    tui.send(b"Peer draft");
    wait_shown(&mut tui, "Peer draft");

    let descendant_restored = |t: &TuiPty| {
        t.shown("to rail-child ·") && t.shown("Descendant draft") && !t.shown("Peer draft")
    };
    // The Directors chooser switches real roots and restores each saved chat.
    tui.send(b"\x1b[27u gk\r");
    tui.wait_for(
        "director chooser restores the child and only its draft",
        WAIT,
        descendant_restored,
    );
    tui.send(b"\t\rj\r");
    tui.wait_for(
        "peer chooser restores its transcript and draft",
        WAIT,
        |t| {
            t.shown("to z-Peer ·")
                && t.shown("Peer draft")
                && t.shown("Peer reply")
                && !t.shown("Descendant draft")
        },
    );
    tui.send(b"\t\rk\r");
    tui.wait_for(
        "director chooser restores the descendant draft again",
        WAIT,
        descendant_restored,
    );

    tui.send(b" z");
    wait_shown(&mut tui, "Unknown leader key");
    assert!(tui.footer().starts_with(" □0   ◆"));
    assert!(!tui.footer().contains("Unknown leader key"));
    tui.send(b"m");
    wait_shown(&mut tui, "Message ·");
    tui.key(b"q");
    assert!(!tui.shown("Quit Demi TUI?"));
    tui.send(pty::ESC);
    tui.wait_for("message closes without editing the draft", WAIT, |t| {
        !t.shown("Message ·") && descendant_restored(t)
    });
    tui.send(b"q");
    wait_shown(&mut tui, "Quit Demi TUI?");
    tui.key(b"\x1b[113;1:2u");
    assert!(tui.shown("Quit Demi TUI?"), "repeat must not confirm quit");
    tui.send(pty::ESC);
    tui.wait_for("quit cancels without editing the draft", WAIT, |t| {
        !t.shown("Quit Demi TUI?") && descendant_restored(t)
    });
    quit_case(&world, &mut tui);
}

#[test]
fn unavailable_model_picker_leaves_readable_issue_details() {
    let world = World::for_tui();
    let mut terminal = TuiPty::spawn(&world, 24, 120, &[]);
    terminal.wait_for("director idle", WAIT, |t| {
        t.shown("to director ·")
            && world
                .rows()
                .iter()
                .any(|row| row["role"] == "director" && row["status"] == "idle")
    });
    terminal.send(b"i/model");
    // Space opens the picker only after the TUI has applied the command catalog.
    wait_shown(&mut terminal, "Show or switch the model");
    terminal.send(b" ");
    wait_shown(&mut terminal, "Issue: model picker for director");
    assert!(terminal.shown("/model "));
    terminal.send(b"\x1b[27u l");
    terminal.wait_for("full model scope failure in Issue details", WAIT, |t| {
        t.shown("Issue details") && t.shown("requires a live scoped-model bridge")
    });
    terminal.send(b"d");
    wait_shown(&mut terminal, "Dismissed #1 · not resolved");
    terminal.send(pty::ESC);
    wait_shown(&mut terminal, "/model ");
    quit_case(&world, &mut terminal);
}

#[test]
fn tui_completes_slash_commands_opens_model_picker_and_retains_refused_draft() {
    let world = World::for_tui();
    let gate = world.pi_gate("compact");
    let mut configure_case = vec![pi_reply(
        json!({"type":"set_model","provider":"openai","modelId":"gpt-6-sol"}),
        json!({"provider":"openai","id":"gpt-6-sol","name":"Sol"}),
    )];
    configure_case.extend(state_case("openai/gpt-6-sol"));
    world.scripted_role(
        "director",
        strict_pi_script(
            &["get_state"],
            vec![
                state_case("fake/fake-1"),
                vec![
                    json!({
                        "expect":{"type":"compact"},
                        "emit":[
                            {"record":{"type":"compaction_start","reason":"manual"}},
                            {"wait":gate.path()},
                            {"record":{"type":"compaction_end","reason":"manual","aborted":false,"willRetry":false,"result":{"summary":"done","tokensBefore":10,"estimatedTokensAfter":2}}},
                            {"reply":{"success":true,"data":{"tokensBefore":10,"estimatedTokensAfter":2}}}
                        ]
                    }),
                    common::pi_text_exchange("external compact queue", "sent after external compact"),
                    json!({
                        "expect":{"type":"prompt","message":"preserved draft","streamingBehavior":"steer"},
                        "emit":[{"reply":{"success":false,"error":"currently compacting"}}]
                    }),
                    common::pi_text_exchange("preserved draft", "draft accepted"),
                    json!({
                        "expect":{"type":"compact"},
                        "emit":[
                            {"record":{"type":"compaction_start","reason":"manual"}},
                            {"record":{"type":"compaction_end","reason":"manual","aborted":false,"willRetry":false,"result":{"summary":"done","tokensBefore":10,"estimatedTokensAfter":2}}},
                            {"reply":{"success":true,"data":{"tokensBefore":10,"estimatedTokensAfter":2}}}
                        ]
                    }),
                ],
                configure_case,
            ],
        ),
    );
    let mut terminal = TuiPty::spawn(&world, 28, 100, &[]);
    terminal.wait_for("director idle", Duration::from_secs(12), |t| {
        t.shown("to director ·")
            && world
                .rows()
                .iter()
                .any(|row| row["role"] == "director" && row["status"] == "idle")
    });
    let director = world
        .rows()
        .into_iter()
        .find(|row| row["role"] == "director")
        .unwrap();
    let log = world.path(&format!(
        "home/state/demi/agents/{}/events.1.log",
        director["id"].as_str().unwrap()
    ));
    let log_has =
        |needle: &str| fs::read_to_string(&log).is_ok_and(|contents| contents.contains(needle));
    terminal.wait_for("initial command catalog", Duration::from_secs(12), |_| {
        log_has("\"command\":\"get_commands\"")
    });
    let socket = world.runtime().join("demid.sock");
    let director_id = director["id"].as_str().unwrap().to_owned();
    let compact = thread::spawn(move || {
        let mut client = Client::new(&socket);
        client.ok("agents.compact", json!({"id":director_id}));
    });
    terminal.wait_for("external compaction starts", Duration::from_secs(12), |t| {
        log_has("\"type\":\"compaction_start\"")
            && world.row("director")["status"] == "compacting"
            && t.shown("compacting")
    });
    terminal.send(b"iexternal compact queue\r");
    wait_shown(&mut terminal, "Message queued for director");
    assert!(!log_has("\"message\":\"external compact queue\""));
    gate.release();
    compact.join().unwrap();
    wait_shown(&mut terminal, "sent after external compact");
    terminal.send(b"preserved draft\r");
    terminal.wait_for("normal send refusal retains draft", WAIT, |t| {
        t.shown("currently compacting") && t.inserting("preserved draft")
    });
    terminal.key(b"\r");
    terminal.wait_for("retained draft is sent", Duration::from_secs(12), |t| {
        t.shown("draft accepted") && !t.shown("Action pending") && t.inserting("")
    });
    terminal.send(b"/com");
    terminal.wait_for("completion draft", WAIT, |t| t.inserting("/com"));
    terminal.send(b"\t");
    terminal.wait_for("completed token", WAIT, |t| t.inserting("/compact"));
    terminal.send(b"\t");
    terminal.collect(Duration::from_millis(100));
    terminal.key(b"\r");
    terminal.wait_for(
        "slash completion runs compact",
        Duration::from_secs(12),
        |t| {
            fs::read_to_string(&log)
                .is_ok_and(|contents| contents.matches("\"type\":\"compaction_end\"").count() >= 2)
                && t.shown("Compacted director")
        },
    );
    let id = director["id"].as_str().unwrap();
    let unavailable = world
        .client()
        .request("agents.scopedModels", json!({"id":id}))
        .unwrap_err();
    assert!(
        unavailable["message"]
            .as_str()
            .unwrap()
            .contains("scoped models unavailable")
    );
    let mut bridge = Client::connect(&world.runtime().join("demid.sock"));
    bridge.ok(
        "hello",
        json!({"client":"bridge", "protocolVersion":demi_protocol::PROTOCOL_VERSION, "agentId":id}),
    );

    // Send the full sequence before the bridge replies: the query must work
    // even when the keystrokes following Space beat model discovery.
    terminal.send(b"/model s");
    let query = bridge.line().expect("scoped model query");
    assert_eq!(query["method"], "bridge.modelScope");
    let token = &query["params"]["token"];
    let scope = json!({"models":[
        {"provider":"fake","id":"fake-1","name":"Fake Model One"},
        {"provider":"openai","id":"gpt-6-base","name":"Base"},
        {"provider":"openai","id":"gpt-6-sol","name":"Sol"}
    ],"currentModel":"fake/fake-1"});
    let rejected = world.client().request(
        "bridge.modelScopeReply",
        json!({"token":token,"scope":scope}),
    );
    assert!(
        rejected.is_err(),
        "a different connection cannot answer a scope query"
    );
    bridge.ok(
        "bridge.modelScopeReply",
        json!({"token":token,"scope":scope}),
    );
    wait_shown(&mut terminal, "openai/gpt-6-sol");
    terminal.send(b"zzz");
    wait_shown(&mut terminal, "No matching models");
    terminal.send(b"\r\x7f\x7f\x7f");
    wait_shown(&mut terminal, "openai/gpt-6-sol");
    terminal.key(b"\r");
    terminal.wait_for(
        "selected model reported in the PTY",
        Duration::from_secs(10),
        |t| t.shown("Configured director: model openai/gpt-6-sol"),
    );
    terminal.expect_signal_exit(Signal::SIGTERM);
    assert_eq!(world.idle("director")["lifecycle"]["state"], "running");
    assert!(
        world
            .ok(&["data", "transcript", "director"])
            .contains("draft accepted")
    );
}

#[test]
fn tui_compact_keeps_parked_visits_deletion_and_owner_input_live() {
    let world = World::for_tui();
    let gate = world.pi_gate("hold owner compaction");
    let reply_gate = world.pi_gate("hold correlated compact reply after Idle");
    world.scripted_role("director", json!({
        "reusable":telemetry_except(&[]),
        "steps":[
            {"expect":{"type":"compact"},"emit":[
                {"record":{"type":"compaction_start","reason":"manual"}},
                {"wait":gate.path()},
                {"record":{"type":"compaction_end","reason":"manual","result":{"summary":"new summary"}}},
                {"wait":reply_gate.path()},
                {"reply":{"success":true,"data":{"tokensBefore":10,"estimatedTokensAfter":2}}}
            ]},
            common::pi_text_exchange("keep  the exact first text", "first queued reply"),
            common::pi_text_exchange("then the second text", "second queued reply")
        ]
    }));
    for (name, task, response) in [
        (
            "parked-story",
            "park story fixture",
            "unique parked transcript",
        ),
        (
            "parked-delete",
            "park delete fixture",
            "delete only this fixture",
        ),
    ] {
        world.expect_prompt(task, response);
        world.ok(&["agent", "dispatch", "--name", name, task]);
        world.idle(name);
        world.ok(&["agent", "stop", name]);
        world.until(name, "parked", |r| r["lifecycle"]["state"] == "parked");
    }
    let mut tui = TuiPty::spawn(&world, 32, 116, &[]);
    wait_shown(&mut tui, "to director ·");
    let director = world.idle("director");
    let log = world
        .agent_dir(director["id"].as_str().unwrap())
        .join("events.1.log");
    tui.send(b"i/compact\r");
    let release = gate.wait_for_peer();
    wait_shown(&mut tui, "Compacting director");
    tui.send(b"\x1b[27u\x1b[27u");
    choose_project_chat(&mut tui, "parked-story");
    wait_shown(&mut tui, "unique parked transcript");
    choose_project_chat(&mut tui, "parked-delete");
    tui.send(b" od");
    wait_shown(&mut tui, "Delete parked-delete (parked)?");
    tui.key(b"\r");
    wait_shown(&mut tui, "Deleted parked-delete.");
    tui.key(b"x");
    assert!(!world.rows().iter().any(|r| r["name"] == "parked-delete"));
    assert_eq!(world.row("director")["status"], "compacting");
    // Select the director root again; the two visits above must not retarget
    // either the outstanding /compact or the next Send.
    tui.send(b" w");
    wait_shown(&mut tui, "Projects");
    tui.send(b"kkk\r");
    wait_shown(&mut tui, "to director ·");
    tui.send(b"ikeep  the exact first text\r");
    wait_shown(&mut tui, "Message queued for director");
    tui.wait_for("first owner prompt is in the editable queue", WAIT, |t| {
        t.shown("alt+↑ to edit your queued messages")
            && world.row("director")["queued"]
                .as_array()
                .is_some_and(|q| q.len() == 1)
    });
    release.release();
    let finish = reply_gate.wait_for_peer();
    tui.wait_for("observed Idle before correlated compact reply", WAIT, |t| {
        t.shown("Quiet · idle ·")
            && t.shown("Compacting director")
            && world.row("director")["status"] == "idle"
    });
    tui.send(b"then the second text\r");
    tui.wait_for("two prompts accepted by Demi", WAIT, |t| {
        t.shown("then the second text")
            && world.row("director")["queued"]
                .as_array()
                .is_some_and(|q| q.len() == 2)
    });
    let written_prompts = || -> Vec<String> {
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let record: Value = serde_json::from_str(line.splitn(4, '\t').nth(3)?).ok()?;
                (record["type"] == "prompt").then(|| record["message"].as_str().unwrap().to_owned())
            })
            .collect()
    };
    assert!(
        written_prompts().is_empty(),
        "no native prompts while compacting"
    );
    // Completion of the background operation must not consume a newer draft.
    tui.send(b"draft stays here");
    // PTY write is not a paint barrier: exercise a newer draft that is
    // already in the composer before releasing the correlated reply.
    wait_shown(&mut tui, "draft stays here");
    finish.release();
    wait_shown(&mut tui, "second queued reply");
    assert!(tui.shown("draft stays here"));
    assert_eq!(
        written_prompts(),
        ["keep  the exact first text", "then the second text"]
    );
    assert_eq!(
        world.row("director")["held"].as_u64().unwrap_or_default(),
        0
    );
    tui.expect_signal_exit(Signal::SIGTERM);
}

#[test]
fn tui_takes_back_the_compaction_queue_without_touching_native_input() {
    let mut world = World::for_tui();
    let gate = world.pi_gate("hold manual compact during Alt+Up");
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = owner.id("director.ensure", json!({}));
    owner.idle(&director);
    let sender = world.agent_client(&director).id(
        "agents.spawn",
        json!({
            "cwd":world.path("work"),"role":"worker","name":"sender"
        }),
    );
    owner.idle(&sender);
    let foreign = demi_protocol::envelope::format_agent_message(
        "sender",
        &sender.as_str().into(),
        "foreign native input",
    );
    world.expect_case(
        "director",
        vec![json!({
            "expect":{"type":"prompt","message":foreign,"streamingBehavior":"followUp"},
            "emit":[
                {"reply":{"success":true,"data":{"disposition":"queued"}}},
                {"record":{"type":"agent_start"}},
                {"record":{"type":"agent_settled","aborted":true}},
                {"record":{"type":"queue_update","steering":[],"followUp":[foreign]}}
            ]
        })],
    );
    assert_eq!(
        world.agent_client(&sender).ok(
            "agents.send",
            json!({"id":director,"text":"foreign native input","mode":"follow_up"})
        ),
        "sent"
    );
    world.expect_case(
        "director",
        vec![json!({"expect":{"type":"compact"},"emit":[
            {"record":{"type":"compaction_start","reason":"manual"}},
            {"wait":gate.path()},
            {"record":{"type":"compaction_end","reason":"manual","result":{"summary":"done"}}},
            {"reply":{"success":true,"data":{}}}
        ]})],
    );
    let mut tui = TuiPty::spawn(&world, 30, 112, &[]);
    wait_shown(&mut tui, "to director ·");
    wait_shown(&mut tui, "Also queued: 1 from agents");
    assert!(!tui.shown("alt+↑ to edit your queued messages"));
    tui.send(b"i/compact\r");
    let release = gate.wait_for_peer();
    tui.wait_for("compact is active", WAIT, |t| t.shown("Quiet · compacting"));
    tui.send(b"take back this text\r");
    wait_shown(&mut tui, "Message queued for director");
    wait_shown(&mut tui, "alt+↑ to edit your queued messages");
    tui.send(b"leave my new draft");
    wait_shown(&mut tui, "leave my new draft");
    tui.key(b"\x1b[1;3A");
    tui.wait_for(
        "only active Demi text is restored ahead of the new draft",
        WAIT,
        |t| {
            !t.shown("alt+↑ to edit your queued messages")
                && t.shown("take back this text")
                && t.shown("leave my new draft")
                && t.shown("Also queued: 1 from agents")
        },
    );
    release.release();
    wait_shown(&mut tui, "Compacted director");
    let row = owner.row(&director);
    assert_eq!(
        row["queued"][0]["text"],
        "from sender: foreign native input"
    );
    assert_eq!(row["queued"].as_array().unwrap().len(), 1);
    assert!(row.get("held").is_none());
    let journal = fs::read_to_string(world.agent_dir(&director).join("events.1.log")).unwrap();
    assert!(
        !journal.contains("take back this text") && !journal.contains("\"type\":\"clear_queue\"")
    );
    tui.expect_signal_exit(Signal::SIGTERM);
}

#[test]
fn tui_selected_compact_clears_before_reply_and_cannot_run_on_a_second_enter() {
    let world = World::for_tui();
    let first = world.pi_gate("compact success");
    let refused = world.pi_gate("compact refusal");
    let edited = world.pi_gate("compact refusal with new draft");
    world.scripted_role(
        "director",
        json!({
            "reusable":telemetry_except(&[]),
            "steps":[
                {
                    "expect":{"type":"compact"},
                    "emit":[
                        {"record":{"type":"compaction_start","reason":"manual"}},
                        {"wait":first.path()},
                        {"record":{"type":"compaction_end","reason":"manual","aborted":false,"willRetry":false,"result":{"summary":"done","tokensBefore":10,"estimatedTokensAfter":2}}},
                        {"reply":{"success":true,"data":{"tokensBefore":10,"estimatedTokensAfter":2}}}
                    ]
                },
                {
                    "expect":{"type":"compact"},
                    "emit":[
                        {"wait":refused.path()},
                        {"reply":{"success":false,"error":"retry compaction once idle"}}
                    ]
                },
                {
                    "expect":{"type":"compact","customInstructions":"keep plan"},
                    "emit":[
                        {"wait":edited.path()},
                        {"reply":{"success":false,"error":"not enough context to compact"}}
                    ]
                }
            ]
        }),
    );
    let mut terminal = TuiPty::spawn(&world, 28, 120, &[]);
    wait_shown(&mut terminal, "to director ·");
    let director = world.row("director");
    let log = world.path(&format!(
        "home/state/demi/agents/{}/events.1.log",
        director["id"].as_str().unwrap()
    ));
    terminal.send(b"i/co");
    wait_shown(&mut terminal, "/copy");
    // The ambiguous prefix does not run on its own. Explicitly select the
    // compact row with Up, then submit it through the real terminal route.
    terminal.key(b"\x1b[A\r");
    terminal.wait_for("compaction starts without a reply", WAIT, |t| {
        t.shown("Compacting director")
            && fs::read_to_string(&log)
                .is_ok_and(|events| events.contains("\"type\":\"compaction_start\""))
    });
    let assert_command_consumed = |terminal: &TuiPty| {
        assert!(!terminal.shown("/compact"), "{}", terminal.screen());
        assert!(!terminal.shown("Commands ·"), "{}", terminal.screen());
    };
    assert_command_consumed(&terminal);
    terminal.key(b"\r");
    wait_shown(&mut terminal, "Message is empty");
    first.release();
    wait_shown(&mut terminal, "Compacted director");
    terminal.key(b"\r");
    wait_shown(&mut terminal, "Message is empty");
    assert_eq!(
        fs::read_to_string(&log)
            .unwrap()
            .matches("\"type\":\"compact\"")
            .count(),
        1,
        "Enter on the consumed draft must not send another compact"
    );

    terminal.send(b"/compact\r");
    wait_shown(&mut terminal, "Compacting director");
    assert_command_consumed(&terminal);
    refused.release();
    wait_shown(&mut terminal, "retry compaction once idle");
    assert_command_consumed(&terminal);

    terminal.send(b"/compact keep plan\r");
    wait_shown(&mut terminal, "Compacting director");
    assert_command_consumed(&terminal);
    terminal.send(b"keep this newer draft");
    wait_shown(&mut terminal, "keep this newer draft");
    edited.release();
    wait_shown(&mut terminal, "not enough context to compact");
    assert!(terminal.shown("keep this newer draft"));
    assert_command_consumed(&terminal);
    terminal.key(b"\x1b[27u\x1b[27u");
    terminal.confirm_quit();
    let status = terminal.wait_exit(WAIT);
    assert!(status.success(), "{status}");
    assert_terminal_restored(&world, &terminal);
}

#[test]
fn tui_defers_a_slash_command_until_the_slow_catalog_arrives() {
    let world = World::for_tui();
    let gate = world.pi_gate("catalog");
    world.scripted_role(
        "director",
        json!({
            "reusable":telemetry_except(&["get_commands"]),
            "steps":[
                {
                    "expect":{"type":"get_commands"},
                    "emit":[
                        {"wait":gate.path()},
                        {"reply":{"success":true,"data":{"commands":[]}}}
                    ]
                },
                {
                    "expect":{"type":"get_commands"},
                    "emit":[{"reply":{"success":true,"data":{"commands":[]}}}]
                }
            ]
        }),
    );
    let mut terminal = TuiPty::spawn(&world, 28, 120, &[]);
    terminal.wait_for("director and idle state", Duration::from_secs(15), |t| {
        t.shown("to director ·")
            && world
                .rows()
                .iter()
                .any(|row| row["role"] == "director" && row["status"] == "idle")
    });
    let director = world.row("director");
    let log = world.path(&format!(
        "home/state/demi/agents/{}/events.1.log",
        director["id"].as_str().unwrap()
    ));
    let lines = || fs::read_to_string(&log).unwrap_or_default();
    let end = Instant::now() + Duration::from_secs(15);
    while lines().matches("\"type\":\"get_commands\"").count() < 1 {
        assert!(Instant::now() < end, "command catalog request absent");
        terminal.collect(Duration::from_millis(50));
    }
    assert!(
        !lines().contains("\"command\":\"get_commands\""),
        "catalog answered too early"
    );
    terminal.send(b"i/session\r");
    terminal.wait_for("pending command hint", Duration::from_secs(8), |t| {
        t.shown("Will run once loaded if unchanged")
    });
    gate.release();
    let end = Instant::now() + Duration::from_secs(15);
    while !lines().contains("\"type\":\"get_session_stats\"") {
        assert!(Instant::now() < end, "session stats request absent");
        terminal.collect(Duration::from_millis(50));
    }
    let order = lines();
    let answered = order.find("\"command\":\"get_commands\"").unwrap();
    let stats = order.find("\"type\":\"get_session_stats\"").unwrap();
    assert!(answered < stats, "command ran before catalog: {order}");
    terminal.wait_for("session command result", Duration::from_secs(8), |t| {
        t.shown("director: 0 messages")
    });
    assert!(
        !lines().contains("\"message\":\"/session"),
        "built-in reached model"
    );
    terminal.expect_signal_exit(Signal::SIGTERM);
}

fn choose_project_chat(terminal: &mut TuiPty, name: &str) {
    let choice = format!("· {name} ·");
    terminal.send(b"\t\t\r");
    terminal.wait_for("project choice", WAIT, |t| {
        t.shown("Projects") && t.shown(&choice)
    });
    let (row, col) = terminal
        .screen_rows()
        .iter()
        .enumerate()
        .find_map(|(y, row)| {
            row.find(&choice)
                .map(|at| (y + 1, row[..at].chars().count() + 1))
        })
        .unwrap();
    terminal.send(format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").as_bytes());
    wait_shown(terminal, &format!("to {name} ·"));
}

#[test]
fn tui_parks_kills_with_confirmation_repairs_and_resumes_tree() {
    let world = World::for_tui();
    for index in 1..=4 {
        let task = format!("hi-{index}");
        world.expect_prompt(&task, "done");
        world.ok(&["agent", "dispatch", &task]);
    }
    let end = Instant::now() + WAIT;
    while !world
        .rows()
        .iter()
        .all(|row| row["lifecycle"]["state"] == "running" && row["status"] == "idle")
    {
        assert!(
            Instant::now() < end,
            "agents never idle: {:?}",
            world.rows()
        );
        thread::sleep(Duration::from_millis(50));
    }
    let mut terminal = TuiPty::spawn(&world, 28, 140, &[]);
    wait_shown(&mut terminal, "to director ·");
    choose_project_chat(&mut terminal, "w1");
    terminal.send(b" op");
    wait_for_world(&world, "w1", "parked", Duration::from_secs(10));
    wait_shown(&mut terminal, "Parked w1");
    choose_project_chat(&mut terminal, "w2");
    terminal.send(b" ok");
    wait_shown(&mut terminal, "Kill w2 now?");
    terminal.key(b"n");
    wait_shown(&mut terminal, "Kill w2 cancelled");
    assert_eq!(world.row("w2")["lifecycle"]["state"], "running");
    terminal.send(b" ok");
    wait_shown(&mut terminal, "Kill w2 now?");
    terminal.send(b"y");
    wait_for_world(&world, "w2", "stopped", Duration::from_secs(10));
    wait_shown(&mut terminal, "Killed w2");
    choose_project_chat(&mut terminal, "w1");
    terminal.send(b" ok");
    wait_shown(&mut terminal, "Kill w1 now?");
    terminal.send(b"y");
    wait_for_world(&world, "w1", "stopped", Duration::from_secs(10));
    wait_shown(&mut terminal, "Killed w1");
    let id = world.row("w3")["id"].as_str().unwrap().to_owned();
    kill_pid(pi_pid(&world, &id, 1), Signal::SIGKILL);
    wait_for_world(&world, "w3", "interrupted", Duration::from_secs(10));
    let id = world.row("w4")["id"].as_str().unwrap().to_owned();
    kill_pid(pi_pid(&world, &id, 1), Signal::SIGKILL);
    wait_for_world(&world, "w4", "interrupted", Duration::from_secs(10));
    choose_project_chat(&mut terminal, "w3");
    terminal.send(b" r");
    wait_for_world(&world, "w3", "running", Duration::from_secs(10));
    wait_shown(&mut terminal, "Resumed w3");
    terminal.send(b" r");
    wait_shown(&mut terminal, "Resume w3 refused: the agent is running");
    assert!(!terminal.shown("Check: resume w3"));
    let id = world.row("w3")["id"].as_str().unwrap().to_owned();
    kill_pid(pi_pid(&world, &id, 2), Signal::SIGKILL);
    wait_for_world(&world, "w3", "interrupted", Duration::from_secs(10));
    terminal.send(b" R");
    wait_shown(&mut terminal, "Unknown leader key");
    assert_eq!(world.row("w3")["lifecycle"]["state"], "interrupted");
    terminal.send(b" t");
    wait_shown(&mut terminal, "Space t · Tree");
    for action in ["r Resume tree", "x Interrupt tree", "c Compact tree"] {
        assert!(terminal.shown(action), "{}", terminal.screen());
    }
    terminal.key(b"r");
    wait_shown(
        &mut terminal,
        "Resume tree at w3: 1 of 1 confirmed, 0 skipped",
    );
    assert_eq!(world.row("w4")["lifecycle"]["state"], "interrupted");
    choose_project_chat(&mut terminal, "w4");
    terminal.send(b" tr");
    wait_for_world(&world, "w3", "running", Duration::from_secs(10));
    wait_for_world(&world, "w4", "running", Duration::from_secs(10));
    wait_shown(
        &mut terminal,
        "Resume tree at w4: 1 of 1 confirmed, 0 skipped",
    );
    for (name, launches) in [("w3", &[2, 3][..]), ("w4", &[2][..])] {
        let row = world.row(name);
        let dir = world.agent_dir(row["id"].as_str().unwrap());
        for launch in launches {
            let log = fs::read_to_string(dir.join(format!("events.{launch}.log"))).unwrap();
            assert!(
                !log.contains("\"message\":\"hi-"),
                "original prompt replay in {name} launch {launch}: {log}"
            );
        }
    }
    assert_eq!(world.row("w1")["lifecycle"]["state"], "stopped");
    terminal.confirm_quit();
    let status = terminal.wait_exit(Duration::from_secs(8));
    assert!(status.success(), "{status}");
}

#[test]
fn operations_wake_is_promptless_for_only_the_selected_worker() {
    let mut world = World::for_tui();
    world.config("[limits]\nmax_running = 1\n");
    let gate = world.pi_gate("hold capacity until Wake is visibly queued");
    let mut exchange = common::pi_text_exchange("hold capacity", "released");
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(2, json!({"wait":gate.path()}));
    world.expect_case("worker", vec![exchange]);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let primary = common::ensure_director(&mut owner);
    let spawn = |parent: &str, name: &str| {
        world.agent_client(parent).id(
            "agents.spawn",
            json!({"role":"worker", "cwd":world.path("work"), "name":name}),
        )
    };
    let lead = spawn(&primary, "Lead");
    owner.idle(&lead);
    let child = spawn(&lead, "Child");
    owner.idle(&child);
    owner.ok("agents.stop", json!({"id":child,"mode":"park"}));

    let mut terminal = TuiPty::spawn(&world, 28, 140, &[]);
    wait_shown(&mut terminal, "to director ·");
    terminal.send(b"\t\t\r");
    wait_shown(&mut terminal, "▸ Lead");
    terminal.send(b"j\r");
    wait_shown(&mut terminal, "to Lead ·");
    let wait_for_parked_row = |terminal: &mut TuiPty| {
        // The stop receipt and a different client's row do not prove this
        // TUI has received the parked row it uses for Wake preselection.
        terminal.send(b" w");
        wait_shown(terminal, "Lead · parked");
        terminal.send(b"\x1b[27u");
        terminal.wait_for("Projects closed, same chat selected", WAIT, |t| {
            !t.shown("Projects") && t.shown("to Lead ·")
        });
    };
    terminal.key(b" op");
    wait_shown(&mut terminal, "Parked Lead");
    wait_for_parked_row(&mut terminal);
    assert_eq!(owner.row(&lead)["lifecycle"]["state"], "parked");
    world.assert_script_exit(&lead, 1);

    let holder = owner.spawn_named(&world.path("work"), "hold capacity", "Slot holder");
    let release = gate.wait_for_peer();
    terminal.send(b" oP");
    wait_shown(&mut terminal, "Wake Lead: queued for capacity");
    assert_eq!(owner.row(&lead)["lifecycle"]["state"], "queued");
    assert_eq!(owner.row(&child)["lifecycle"]["state"], "parked");
    assert!(!world.agent_dir(&lead).join("events.2.log").exists());
    release.release();
    owner.idle(&holder);
    owner.idle(&lead);

    terminal.key(b" op");
    wait_shown(&mut terminal, "Parked Lead");
    wait_for_parked_row(&mut terminal);
    world.assert_script_exit(&lead, 2);
    // CSI-u Shift+p reports a lowercase base key, but must still Wake.
    terminal.send(b" o\x1b[112;2u");
    wait_shown(&mut terminal, "Wake Lead: started without a prompt");
    owner.idle(&lead);
    assert_eq!(owner.row(&child)["lifecycle"]["state"], "parked");
    assert!(!world.agent_dir(&child).join("events.2.log").exists());
    terminal.key(b" op");
    wait_shown(&mut terminal, "Parked Lead");
    world.assert_script_exit(&lead, 3);
    terminal.quit();
}

#[test]
fn board_parent_view_is_read_only_at_wide_and_narrow_widths() {
    let mut world = World::socket_only();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let parent = common::ensure_director(&mut owner);
    let mut lead = world.agent_client(&parent);
    let author = lead.id(
        "agents.spawn",
        json!({"role":"worker","cwd":world.path("work"),"name":"board-author"}),
    );
    let mut worker = world.agent_client(&author);
    let posted = worker.ok("boards.post", json!({
        "parentId":parent,"clientKey":"contract-1","draft":{
            "kind":"root","topic":"contract","title":"Shared status schema",
            "body":format!("Status can be absent. {}\nEND-OF-ROOT", "Status is optional for every entry. ".repeat(45))
        }
    }));
    for cols in [56, 110] {
        let mut terminal = TuiPty::spawn(&world, 28, cols, &[]);
        wait_shown(&mut terminal, "to director ·");
        terminal.send(b" ba");
        wait_shown(&mut terminal, "Shared status schema");
        terminal.send(b"\r");
        wait_shown(&mut terminal, "Status can be absent.");
        wait_shown(&mut terminal, "board-author");
        terminal.send(b"iDO-NOT-SEND\r");
        terminal.send(b"\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~");
        wait_shown(&mut terminal, "END-OF-ROOT");
        terminal.key(b"\x1b[27u");
        wait_shown(&mut terminal, "Shared status schema");
        terminal.key(b"\x1b[27u\x1b[27u");
        terminal.confirm_quit();
        let status = terminal.wait_exit(Duration::from_secs(8));
        assert!(status.success(), "board PTY at {cols}: {status}");
    }
    let detail = owner.ok(
        "boards.thread",
        json!({"parentId":parent,"threadId":posted["threadId"]}),
    );
    assert_eq!(detail["thread"]["replyCount"], 0);
    for agent in [&parent, &author] {
        assert!(!owner.transcript(agent).to_string().contains("DO-NOT-SEND"));
    }
}

/// `space o d` offers all three workspace choices, including Delete for a
/// clean stale parked creator, and refuses a running worker.
#[test]
fn tui_removes_stopped_workers_with_each_workspace_choice_and_refuses_a_running_one() {
    let world = World::for_tui();
    let repo = world.init_repo("repo", "a.txt", "base contents\n", true);
    let names = ["a1-busy", "a2-keep", "a3-forget", "a4-delete"];
    for name in names {
        let task = format!("task {name}");
        world.expect_prompt(&task, "done");
        world.ok(&[
            "agent",
            "dispatch",
            "--cwd",
            repo.to_str().unwrap(),
            "--isolated",
            "--base",
            "main",
            "--name",
            name,
            &task,
        ]);
    }
    for name in names {
        world.idle(name);
    }
    for name in &names[1..3] {
        world.ok(&["agent", "stop", "--kill", name]);
        world.until(name, "stopped", |row| {
            row["lifecycle"]["state"] == "stopped"
        });
    }
    world.ok(&["agent", "stop", "a4-delete"]);
    world.until("a4-delete", "parked", |row| {
        row["lifecycle"]["state"] == "parked"
    });
    let dir = |name: &str| PathBuf::from(world.row(name)["cwd"].as_str().unwrap());
    let (keep, forget, delete) = (dir("a2-keep"), dir("a3-forget"), dir("a4-delete"));
    // Rewrite only the parked Delete candidate from the owner checkout.
    // Its old on-disk contents must differ from the repo's latest @ for it.
    fs::write(repo.join("a.txt"), "rewritten contents\n").unwrap();
    world.jj(&repo, &["rebase", "-r", "demi-a4-delete@", "-d", "@"]);
    assert_eq!(
        fs::read_to_string(delete.join("a.txt")).unwrap(),
        "base contents\n"
    );
    assert_eq!(
        world.jj(
            &repo,
            &[
                "--ignore-working-copy",
                "file",
                "show",
                "-r",
                "demi-a4-delete@",
                "a.txt"
            ]
        ),
        "rewritten contents\n"
    );
    let inventory = world.client().ok("cache.list", json!({}));
    let delete_root = json!(delete.canonicalize().unwrap());
    let delete_cache = PathBuf::from(
        inventory["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["sourceRoot"] == delete_root)
            .unwrap()["path"]
            .as_str()
            .unwrap(),
    );
    fs::create_dir_all(delete_cache.join("target")).unwrap();
    fs::write(delete_cache.join("target/built"), "x").unwrap();

    let mut terminal = TuiPty::spawn(&world, 28, 110, &[]);
    wait_shown(&mut terminal, "to director ·");
    choose_project_chat(&mut terminal, "a1-busy");
    terminal.send(b" od");
    for text in ["Delete a1-busy refused", "stop it first (space o p parks"] {
        wait_shown(&mut terminal, text);
    }
    choose_project_chat(&mut terminal, "a2-keep");
    terminal.send(b" od");
    wait_shown(&mut terminal, "Delete a2-keep (stopped)?");
    wait_shown(&mut terminal, "Workspace: demi-a2-keep@");
    terminal.key(b"\r");
    for text in [
        "Deleted a2-keep.",
        "Workspace kept at",
        "run in its repo: jj workspace forget demi-a2-keep",
    ] {
        wait_shown(&mut terminal, text);
    }
    terminal.send(b"x");
    terminal.wait_for("kept row removed", Duration::from_secs(15), |t| {
        !t.shown("to a2-keep ·")
    });
    choose_project_chat(&mut terminal, "a3-forget");
    terminal.send(b" od");
    wait_shown(&mut terminal, "Delete a3-forget (stopped)?");
    terminal.key(b"f");
    for text in [
        "Deleted a3-forget.",
        "Workspace forgotten; directory kept at",
    ] {
        wait_shown(&mut terminal, text);
    }
    terminal.send(b"x");
    terminal.wait_for("forgotten row removed", Duration::from_secs(15), |t| {
        !t.shown("to a3-forget ·")
    });
    choose_project_chat(&mut terminal, "a4-delete");
    terminal.send(b" od");
    wait_shown(&mut terminal, "Delete a4-delete (parked)?");
    terminal.key(b"D");
    for text in ["Deleted a4-delete.", "directory and cache deleted"] {
        wait_shown(&mut terminal, text);
    }
    terminal.send(b"x");
    terminal.wait_for("deleted row removed", Duration::from_secs(15), |t| {
        !t.shown("to a4-delete ·")
    });
    terminal.confirm_quit();
    let status = terminal.wait_exit(Duration::from_secs(8));
    assert!(status.success(), "{status}");

    let left: Vec<String> = world
        .rows()
        .iter()
        .map(|row| row["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(left.iter().any(|name| name == "a1-busy"), "{left:?}");
    for gone in &names[1..] {
        assert!(
            !left.iter().any(|name| name == gone),
            "{gone} still listed: {left:?}"
        );
    }
    let jj_workspaces = world.jj(&repo, &["workspace", "list"]);
    assert!(jj_workspaces.contains("demi-a2-keep"), "{jj_workspaces}");
    assert!(!jj_workspaces.contains("demi-a3-forget"), "{jj_workspaces}");
    assert!(!jj_workspaces.contains("demi-a4-delete"), "{jj_workspaces}");
    assert!(keep.join("a.txt").exists() && forget.join("a.txt").exists());
    assert!(!delete.exists(), "deleted workspace dir remains");
    assert!(!delete_cache.exists(), "workspace cache remains");
}

#[test]
fn tui_separates_board_scopes_and_assigns_multiple_repositories_at_creation() {
    let mut world = World::for_tui();
    let alpha = world.init_repo("Alpha", "seed", "alpha", true);
    let beta = world.init_repo("Beta", "seed", "beta", true);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let primary = common::ensure_director(&mut owner);
    let mut terminal = TuiPty::spawn(&world, 28, 72, &[]);
    wait_shown(&mut terminal, "director");
    terminal.send(b" br");
    wait_shown(&mut terminal, "No repository boards yet.");
    terminal.key(pty::ESC);
    let mut director = world.agent_client(&primary);
    for (cwd, title) in [(&alpha, "Alpha roadmap"), (&beta, "Beta roadmap")] {
        let child = director.id(
            "agents.spawn",
            json!({"role":"worker","cwd": cwd, "workspace":{"kind":"shared"}}),
        );
        owner.idle(&child);
        let repos = director.ok("boards.repos", json!({}));
        let repo_root = json!(cwd.canonicalize().unwrap());
        let repo = repos
            .as_array()
            .unwrap()
            .iter()
            .find(|repo| repo["repoRoot"] == repo_root)
            .unwrap();
        let receipt = director.ok("boards.repoPost", json!({"repoId":repo["repoId"], "clientKey":"root-note",
            "draft":{"kind":"root","topic":"contract","title":title,"body":"Repository root note"}}));
        director.ok("boards.repoPost", json!({"repoId":repo["repoId"], "clientKey":"reply-note",
            "draft":{"kind":"reply","threadId":receipt["threadId"],"body":"Repository reply note"}}));
    }
    director.ok("boards.post", json!({"parentId":primary,"clientKey":"agent-note",
        "draft":{"kind":"root","topic":"contract","title":"Agent-only handoff","body":"Private tree"}}));
    terminal.send(b" ba");
    wait_shown(&mut terminal, "Agent-only handoff");
    assert!(!terminal.shown("Repository Boards"));
    terminal.key(pty::ESC);
    terminal.send(b" br");
    terminal.wait_for("both repository paths", WAIT, |t| {
        t.shown("/Alpha") && t.shown("/Beta")
    });
    terminal.send(b"j\r");
    wait_shown(&mut terminal, "Beta roadmap");
    assert!(!terminal.shown("Agent-only handoff"));
    terminal.send(b"\r");
    wait_shown(&mut terminal, "Repository root note");
    wait_shown(&mut terminal, "Repository reply note");
    terminal.send(&[pty::ESC, pty::ESC, pty::ESC].concat());
    terminal.send(b" nPlain\r");
    terminal.wait_for("plain director created", WAIT, |_| {
        world.rows().iter().any(|r| r["name"] == "Plain")
    });
    let plain = world.row("Plain");
    let plain_id = plain["id"].as_str().unwrap();
    assert_eq!(
        world.agent_client(plain_id).ok("boards.repos", json!({})),
        json!([])
    );

    terminal.send(&[pty::ESC, b" nTester\t"].concat());
    terminal.wait_for("both optional repository choices unchecked", WAIT, |t| {
        // In a narrow modal a long scoped temp prefix can clip the path names.
        // The repo board view above checks both labels; below we verify both grants.
        t.shown("Repository associations: none") && t.screen().matches("[ ]").count() == 2
    });
    terminal.send(b" j ");
    wait_shown(&mut terminal, "2 selected");
    terminal.send(b"\r");
    terminal.wait_for("director with associations created", WAIT, |_| {
        world.rows().iter().any(|r| r["name"] == "Tester")
    });
    let tester = world.row("Tester");
    let tester_id = tester["id"].as_str().unwrap();
    assert_eq!(
        world
            .agent_client(tester_id)
            .ok("boards.repos", json!({}))
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(
        world
            .agent_client(tester_id)
            .request("boards.threads", json!({"parentId":primary}))
            .is_err()
    );
    drop(terminal);
    world.restart();
    let mut terminal = TuiPty::spawn(&world, 28, 72, &[]);
    wait_shown(&mut terminal, "director");
    terminal.send(b" br");
    terminal.wait_for("repository list survives restart", WAIT, |t| {
        t.shown("/Alpha") && t.shown("/Beta")
    });
}

#[test]
fn tui_launches_named_peer_switches_transcripts_and_preserves_primary_without_pausing_it() {
    let mut world = World::for_tui();
    world.scripted_role(
        "director",
        json!({
            "reusable":common::pi_telemetry(),
            "cases":[
                [common::pi_text_exchange("primary request", "primary reply")],
                [common::pi_text_exchange("Peer request", "peer reply")]
            ]
        }),
    );
    // Keep an older peer ahead of a newly replaced primary in registry/list
    // order, so startup must honor director.ensure's receipt rather than role age.
    world.start_daemon(&[]);
    let mut owner = world.client();
    let retired_primary_id = common::ensure_director(&mut owner);
    let older_peer_id = owner.id("director.create", json!({"name":"0-old-peer"}));
    owner.idle(&older_peer_id);
    let ensured_primary_id = owner.id("director.new", json!({}));
    assert_ne!(retired_primary_id, ensured_primary_id);
    owner.idle(&ensured_primary_id);
    let older_peer_pid = pi_pid(&world, &older_peer_id, 1);

    // Exercise the header on a small terminal with three roots.
    let mut terminal = TuiPty::spawn(&world, 28, 80, &[]);
    terminal.wait_for("primary director ready", WAIT, |t| {
        t.shown("director")
            && world.rows().iter().any(|row| {
                row["name"] == "director" && row["role"] == "director" && row["status"] == "idle"
            })
    });
    let primary = world.row("director");
    let primary_id = primary["id"].as_str().unwrap().to_owned();
    assert_eq!(primary_id, ensured_primary_id);
    let primary_pid = pi_pid(&world, &primary_id, 1);
    terminal.send(b"i");
    terminal.wait_for("startup selected the ensured primary", WAIT, |t| {
        t.shown("to director ·") && !t.shown("to 0-old-peer ·")
    });
    terminal.send(b"primary request\r");
    terminal.wait_for("primary prompt and reply", WAIT, |t| {
        t.shown("primary reply")
    });
    world.idle("director");
    terminal.send(b"Primary draft");
    terminal.wait_for("primary-only draft", WAIT, |t| t.shown("Primary draft"));

    // The launch is a separate named root; it must not use director.new or stop the primary.
    terminal.send(&[pty::ESC, b" n"].concat());
    terminal.wait_for("peer name dialog", WAIT, |t| {
        t.shown("Create peer director") && t.shown("Name:")
    });
    terminal.send(b"Peer\r");
    terminal.wait_for("named peer appears", WAIT, |t| {
        t.shown("to Peer ·") && world.rows().iter().any(|row| row["name"] == "Peer")
    });
    let peer = world.row("Peer");
    let peer_id = peer["id"].as_str().unwrap().to_owned();
    assert_ne!(peer_id, primary_id);
    assert_eq!(peer["role"], "director");
    assert_eq!(peer["parentId"], Value::Null);
    assert!(
        !terminal.shown("Primary draft"),
        "draft leaked into the peer thread"
    );

    world.idle("Peer");
    terminal.send(b"Peer request\r");
    terminal.wait_for("peer prompt and reply", WAIT, |t| t.shown("peer reply"));
    world.idle("Peer");

    // The Directors chooser switches real roots without a tree or rail.
    terminal.send(&[pty::ESC, pty::ESC, b"\t\rj\r"].concat());
    terminal.wait_for("primary thread and its saved draft", WAIT, |t| {
        t.shown("to director ·") && t.shown("primary reply") && t.shown("Primary draft")
    });
    terminal.send(b"\t\rk\r");
    terminal.wait_for("peer transcript restored", WAIT, |t| {
        t.shown("to Peer ·") && t.shown("peer reply") && !t.shown("Primary draft")
    });
    terminal.key(b"i");

    let primary = world.row("director");
    assert_eq!(primary["id"], primary_id);
    assert_eq!(primary["role"], "director");
    assert_eq!(primary["lifecycle"]["state"], "running");
    assert!(
        process_alive(primary_pid),
        "the primary Pi process was paused or replaced"
    );
    assert!(!world.agent_dir(&primary_id).join("exit.1.json").exists());
    assert!(!world.agent_dir(&primary_id).join("launch.2.json").exists());
    let older_peer = world.row("0-old-peer");
    assert_eq!(older_peer["id"], older_peer_id);
    assert_eq!(older_peer["lifecycle"]["state"], "running");
    assert!(
        process_alive(older_peer_pid),
        "switching roots paused the older peer"
    );
    assert!(!world.agent_dir(&older_peer_id).join("exit.1.json").exists());
    assert!(
        world
            .ok(&["data", "transcript", "director"])
            .contains("primary reply")
    );
    assert!(
        world
            .ok(&["data", "transcript", "Peer"])
            .contains("peer reply")
    );
    let directors: Vec<_> = world
        .rows()
        .into_iter()
        .filter(|row| row["role"] == "director")
        .collect();
    assert_eq!(
        directors.len(),
        3,
        "peer creation must not replace the primary or older peer"
    );

    // The daemon refused this duplicate without a second launch. The TUI
    // cannot distinguish generic REFUSED from a lost actor reply, so it
    // preserves the server explanation and asks the owner to verify.
    terminal.send(&[pty::ESC, b" n"].concat());
    terminal.wait_for("duplicate-name dialog", WAIT, |t| {
        t.shown("Create peer director")
    });
    terminal.send(b"Peer\r");
    wait_shown(&mut terminal, "Check: create director Peer");
    terminal.key(b" l");
    terminal.wait_for("duplicate-name explanation in Issue details", WAIT, |t| {
        t.shown("Issue details") && t.shown("already in use")
    });
    terminal.key(b"\x1b[27u");
    assert_eq!(
        world
            .rows()
            .iter()
            .filter(|row| row["role"] == "director")
            .count(),
        3
    );
    assert_eq!(world.row("director")["id"], primary_id);
    assert_eq!(world.row("Peer")["id"], peer_id);

    terminal.quit();
    assert_terminal_restored(&world, &terminal);
}

#[test]
fn tui_kill_confirmation_waits_for_an_explicitly_submitted_thinking_command() {
    const TRANSCRIPT: &str = "worker ready for thinking control";
    const KILL: &str = "Kill w1 now?";
    const WAITING: &str = "Waiting for pending command.";

    let mut world = World::for_tui();
    let idle_probe = world.pi_gate("post-turn worker idle probe");
    let levels = world.pi_gate("hold worker thinking choices");
    let configure = world.pi_gate("hold worker set_thinking_level reply");
    let mut idle_state = state_case("fixture/wire").remove(0);
    idle_state["emit"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"wait":idle_probe.path()}));
    let mut high_state = state_case("fixture/wire").remove(0);
    high_state["emit"][0]["reply"]["data"]["thinkingLevel"] = json!("high");
    world.scripted(json!({
        "reusable":telemetry_except(&["get_state"]),
        "steps":[
            state_case("fixture/wire").remove(0),
            common::pi_text_exchange("start thinking worker", TRANSCRIPT),
            idle_state,
            pi_reply(json!({"type":"get_available_models"}), json!({"models":[
                {"provider":"fixture","id":"wire"}
            ]})),
            {"expect":{"type":"get_available_thinking_levels"},"emit":[
                {"wait":levels.path()},
                {"reply":{"success":true,"data":{"levels":["minimal","high"]}}}
            ]},
            state_case("fixture/wire").remove(0),
            {"expect":{"type":"set_thinking_level","level":"high"},"emit":[
                {"wait":configure.path()},
                {"reply":{"success":true,"data":{}}}
            ]},
            high_state
        ]
    }));
    world.start_with_checks();
    world.ok(&["agent", "dispatch", "start thinking worker"]);
    let worker = world.idle("w1");
    let worker_log = world
        .agent_dir(worker["id"].as_str().unwrap())
        .join("events.1.log");

    let mut terminal = TuiPty::spawn(&world, 28, 120, &[]);
    wait_shown(&mut terminal, "to director ·");
    choose_project_chat(&mut terminal, "w1");
    wait_shown(&mut terminal, TRANSCRIPT);
    // The turn invalidates the launch's idle sample. Let the periodic probe
    // reach the worker before asking for models so these reads cannot race.
    idle_probe.release();
    terminal.send(b"i/thinking");
    wait_shown(&mut terminal, "Show or switch the thinking level");
    terminal.send(b" ");
    let loaded = levels.wait_for_peer();
    terminal.send(b"high\r");
    wait_shown(&mut terminal, "Will run if unchanged");

    let click = |terminal: &mut TuiPty, text: &str| {
        let (x, y) = terminal
            .screen_rows()
            .iter()
            .enumerate()
            .find_map(|(i, row)| {
                row.find(text)
                    .map(|at| (row[..at].chars().count() + 1, i + 1))
            })
            .unwrap_or_else(|| panic!("could not click {text:?}:\n{}", terminal.screen()));
        terminal.key(format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").as_bytes());
    };
    click(&mut terminal, TRANSCRIPT);
    terminal.send(b" ok");
    wait_shown(&mut terminal, KILL);
    loaded.release();
    let configured = configure.wait_for_peer();

    // This press must not consume the confirmation or be replayed when the
    // preceding explicit configure completes.
    terminal.key(b"y");
    terminal.wait_for("busy Kill either stays disabled or is lost", WAIT, |t| {
        !t.shown(KILL) || (t.shown(WAITING) && t.shown("Esc Cancel"))
    });
    assert!(
        terminal.shown(KILL),
        "busy y closed Kill:\n{}",
        terminal.screen()
    );
    assert!(!terminal.shown("y Kill"), "{}", terminal.screen());
    click(&mut terminal, WAITING);
    assert!(terminal.shown(KILL) && terminal.shown("Esc Cancel"));
    assert_eq!(world.row("w1")["lifecycle"]["state"], "running");

    configured.release();
    terminal.wait_for("a newly painted Kill action after configure", WAIT, |t| {
        t.shown(KILL) && t.shown("y Kill") && !t.shown(WAITING)
    });
    let ready = world.row("w1");
    assert_eq!(ready["thinking"], "high");
    assert_eq!(
        ready["lifecycle"]["state"], "running",
        "busy input replayed: {ready}"
    );
    terminal.key(b"y");
    wait_shown(&mut terminal, "Killed w1");
    let stopped = world.row("w1");
    assert_eq!(stopped["id"], worker["id"]);
    assert_eq!(
        stopped["lifecycle"],
        json!({"state":"stopped","reason":"user"})
    );
    assert_eq!(world.row("director")["lifecycle"]["state"], "running");
    let log = fs::read_to_string(worker_log).unwrap();
    assert_eq!(
        log.matches("\"type\":\"set_thinking_level\"").count(),
        1,
        "{log}"
    );
    assert!(!log.contains("\"message\":\"/thinking high\""), "{log}");
    quit_case(&world, &mut terminal);
}

#[test]
fn tui_tree_never_calls_unguarded_mutations_on_an_older_daemon() {
    let (_world, peer, mut terminal) = adversarial_world("narrow", 24, 116);
    terminal.send(b" tc");
    wait_shown(
        &mut terminal,
        "Compact tree at w1: 0 of 3 confirmed, 0 skipped, 3 not attempted",
    );
    assert_eq!(peer.call_count("agents.compact"), 0);
    terminal.send(b" l");
    wait_shown(&mut terminal, "Tree operations unavailable on this daemon");
    assert_eq!(peer.call_count("agents.resume"), 0);
    assert_eq!(peer.call_count("agents.interrupt"), 0);
    terminal.quit();
}

#[test]
fn tui_tree_park_and_unpark_have_no_fallback_to_earlier_tree_or_single_agent_calls() {
    let (_world, peer, mut terminal) = adversarial_world("tree-before-park", 24, 128);
    terminal.send(b" tP");
    wait_shown(
        &mut terminal,
        "Park tree at w1: 0 of 3 parked, 1 skipped, 2 not attempted",
    );
    terminal.send(b" tp");
    wait_shown(
        &mut terminal,
        "Unpark tree at w1: 0 of 3 started, 2 skipped, 1 not attempted",
    );
    for method in [
        "agents.parkIdle",
        "agents.unpark",
        "agents.stop",
        "agents.resume",
    ] {
        assert_eq!(peer.call_count(method), 0, "unexpected fallback: {method}");
    }
    terminal.quit();
}

#[test]
fn tui_tree_parks_and_unparks_only_settled_scoped_workers_without_releasing_held_text() {
    use demi_protocol::daemon::RpcError;

    let mut world = World::for_tui();
    let limits = |n| format!("[limits]\nmax_running = {n}\nwriters_per_repo = {n}\n");
    world.config(limits(1));
    world.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":"keep working","streamingBehavior":"steer"},
            "emit":[{"reply":{"success":true,"data":{"disposition":"started"}}},
                    {"record":{"type":"agent_start"}}]
        })],
    );
    world.expect_case("worker", vec![json!({"expect":{"type":"compact"},"emit":[
        {"record":{"type":"compaction_start","reason":"manual"}},
        {"record":{"type":"compaction_end","reason":"manual","result":{"summary":"compacted after wake"},"willRetry":false}},
        {"reply":{"success":true,"data":{"tokensBefore":12}}}
    ]})]);
    let original = world.pi_gate("settle Deep's original task after registering its result route");
    let mut exchange = common::pi_text_exchange("original Deep task", "original Deep reply");
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(2, json!({"wait":original.path()}));
    world.expect_case("worker", vec![exchange]);
    for text in ["keep this held", "deliberate send after wake"] {
        world.expect_case(
            "worker",
            vec![pi_reply(
                json!({"type":"prompt","message":text,"streamingBehavior":"steer"}),
                json!({"disposition":"handled"}),
            )],
        );
    }
    world.start_with_checks();
    let mut owner = world.client();
    let director = common::ensure_director(&mut owner);
    let peer = owner.id("director.create", json!({"name":"zz-Peer"}));
    owner.idle(&peer);
    let spawn = |parent: &str, name: &str| {
        world.agent_client(parent).id(
            "agents.spawn",
            json!({"role":"worker", "cwd":world.path("work"), "name":name}),
        )
    };
    let lead = spawn(&director, "Lead");
    owner.idle(&lead);
    let branch = spawn(&lead, "Branch");
    owner.idle(&branch);
    let deep = world.agent_client(&branch).id(
        "agents.spawn",
        json!({"role":"worker", "cwd":world.path("work"), "name":"Deep", "task":"original Deep task"}),
    );
    let result = format!(
        "<agent-result id=\"{deep}\" name=\"Deep\" turn=\"1\" status=\"done\">\noriginal Deep reply\n</agent-result>"
    );
    world.expect_case(
        "worker",
        vec![pi_reply(
            json!({"type":"prompt","message":result,"streamingBehavior":"followUp"}),
            json!({"disposition":"handled"}),
        )],
    );
    original.release();
    owner.idle(&deep);
    let active = spawn(&lead, "Active");
    owner.idle(&active);
    let outside = spawn(&peer, "Outside");
    owner.idle(&outside);
    let journal = |id: &str, launch| world.agent_dir(id).join(format!("events.{launch}.log"));
    let log = |id: &str, launch| fs::read_to_string(journal(id, launch)).unwrap_or_default();
    let await_probe =
        |id: &str, launch| common::until(|| log(id, launch).contains("\"command\":\"get_state\""));
    for id in [&lead, &branch, &deep] {
        await_probe(id, 1);
    }

    owner.ok("agents.send", json!({"id":active,"text":"keep working"}));
    owner.until(&active, "mid-turn", |row| row["status"] == "thinking");
    // A stale or forged TUI request cannot disable the actor guard or change
    // it into a Kill, even when the row looked eligible on another client.
    let error = owner
        .request(
            "agents.parkIdle",
            json!({"id":active,"mode":"kill","requireEligible":false}),
        )
        .unwrap_err();
    assert_eq!(error["code"], RpcError::NOT_ELIGIBLE);
    let mut agent = world.agent_client(&lead);
    for (method, id) in [("agents.parkIdle", &branch), ("agents.unpark", &branch)] {
        let error = agent.request(method, json!({"id":id})).unwrap_err();
        assert!(error["message"].as_str().unwrap().contains("owner-only"));
    }

    assert!(log(&deep, 1).contains("\"message\":\"original Deep task\""));
    // The result itself is not suppressed by Tree. Wait for Branch's idle
    // witness after its normal delivery rather than relying on an old probe.
    common::until(|| {
        let branch_log = log(&branch, 1);
        branch_log
            .find("original Deep reply")
            .is_some_and(|result_at| {
                branch_log
                    .rfind("\"command\":\"get_state\"")
                    .is_some_and(|probe_at| probe_at > result_at)
            })
    });
    // Seed held input through the ordinary stop+send+queue path, not SQL.
    owner.ok("agents.stop", json!({"id":deep,"mode":"park"}));
    assert_eq!(
        owner.ok("agents.send", json!({"id":deep,"text":"keep this held"})),
        "queued"
    );
    owner.ok("agents.stop", json!({"id":deep,"mode":"park"}));
    assert_eq!(owner.row(&deep)["held"], 1);

    let mut terminal = TuiPty::spawn(&world, 30, 140, &[]);
    wait_shown(&mut terminal, "to director ·");
    terminal.send(b"iroot draft\x1b[27u\x1b[27u t");
    terminal.wait_for("case-sensitive labels", WAIT, |t| {
        t.shown("P Park tree") && t.shown("p Unpark tree")
    });
    terminal.send(b"\x1b[112;2u"); // Enhanced keyboard protocol Shift+p (base key + modifier).
    wait_shown(
        &mut terminal,
        "Park tree at director: 2 of 5 parked, 3 skipped",
    );
    terminal.key(b"m"); // The summary banner may truncate individual skip reasons.
    wait_shown(&mut terminal, "directors never park");
    terminal.key(pty::ESC);
    for id in [&lead, &branch, &deep] {
        assert_eq!(owner.row(id)["lifecycle"]["state"], "parked");
        world.assert_script_exit(id, 1);
    }
    assert_eq!(owner.row(&active)["status"], "thinking");
    assert_eq!(owner.row(&director)["lifecycle"]["state"], "running");
    assert!(!log(&active, 1).contains("\"type\":\"abort\""));
    assert!(terminal.shown("root draft"));
    assert_eq!(owner.row(&outside)["lifecycle"]["state"], "running");
    // The other director's parked worker must also be excluded from p.
    owner.ok("agents.stop", json!({"id":outside,"mode":"park"}));

    terminal.send(b" tp");
    wait_shown(
        &mut terminal,
        "Unpark tree at director: 0 of 5 started, 2 skipped, 3 queued for capacity",
    );
    for id in [&lead, &branch, &deep] {
        assert_eq!(owner.row(id)["lifecycle"]["state"], "queued");
        assert!(!journal(id, 2).exists());
    }
    assert_eq!(owner.row(&deep)["held"], 1);
    world.config(limits(4));
    for id in [&lead, &branch, &deep] {
        owner.idle(id);
        await_probe(id, 2);
        assert!(!log(id, 2).contains("\"type\":\"prompt\""));
    }

    terminal.send(b" w");
    wait_shown(&mut terminal, "▸ Lead");
    assert!(!terminal.shown("Deep"));
    terminal.send(b"j\r");
    wait_shown(&mut terminal, "to Lead ·");
    terminal.send(b"iLead draft\x1b[27u\x1b[27u tP"); // Literal uppercase terminal byte.
    wait_shown(&mut terminal, "Park tree at Lead: 3 of 4 parked, 1 skipped");
    terminal.send(b" tp");
    wait_shown(
        &mut terminal,
        "Unpark tree at Lead: 3 of 4 started, 1 skipped",
    );
    terminal.send(b" tc");
    wait_shown(
        &mut terminal,
        "Compact tree at Lead: 3 of 4 confirmed, 1 skipped",
    );
    assert!(terminal.shown("Lead draft"));
    for id in [&lead, &branch, &deep] {
        assert!(log(id, 3).contains("compacted after wake"));
        assert!(!log(id, 3).contains("\"type\":\"prompt\""));
    }
    assert_eq!(owner.row(&outside)["lifecycle"]["state"], "parked");
    assert!(!journal(&outside, 2).exists());
    for id in [&active, &director, &peer] {
        assert_eq!(owner.row(id)["lifecycle"]["state"], "running");
        assert!(!journal(id, 2).exists(), "unrelated launch for {id}");
    }

    assert_eq!(owner.row(&deep)["held"], 1);
    owner.ok(
        "agents.send",
        json!({"id":deep,"text":"deliberate send after wake"}),
    );
    let wire = log(&deep, 3);
    let held = wire.find("\"message\":\"keep this held\"").unwrap();
    let sent = wire
        .find("\"message\":\"deliberate send after wake\"")
        .unwrap();
    assert!(held < sent, "the explicit Send submits held text first");
    assert_eq!(owner.row(&deep)["held"].as_u64().unwrap_or(0), 0);
    quit_case(&world, &mut terminal);
}

#[test]
fn tui_tree_compacts_hidden_live_descendant_and_interrupts_its_native_wait() {
    let mut world = World::for_tui();
    let compact = world.pi_gate("both live idle compacts reached Pi");
    world.expect_case("worker", vec![json!({"expect":{"type":"compact"},"emit":[
        {"wait":compact.path()},
        {"record":{"type":"compaction_start","reason":"manual"}},
        {"record":{"type":"compaction_end","reason":"manual","result":{"summary":"compacted tree history"},"willRetry":false}},
        {"reply":{"success":true,"data":{"tokensBefore":12}}}
    ]})]);
    world.expect_case(
        "director",
        vec![common::pi_text_exchange(
            "unrelated turn",
            "unrelated reply",
        )],
    );
    world.expect_case("worker", vec![
        json!({"expect":{"type":"prompt","message":"open native input","streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"extension_ui_request","id":"tree-question","method":"input","title":"Private tree question"}}
        ]}),
        json!({"expect":{"type":"prompt","message":"queued only for Deep","streamingBehavior":"followUp"},"emit":[
            {"record":{"type":"queue_update","steering":[],"followUp":["queued only for Deep"]}},
            {"reply":{"success":true,"data":{"disposition":"queued"}}}
        ]}),
        json!({"expect":{"type":"extension_ui_response","id":"tree-question","cancelled":true}}),
        pi_reply(json!({"type":"clear_queue"}), json!({"steering":[],"followUp":["queued only for Deep"]})),
        json!({"expect":{"type":"abort"},"emit":[
            {"record":{"type":"agent_settled","aborted":true}}, {"reply":{"success":true}}
        ]}),
    ]);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = common::ensure_director(&mut owner);
    let peer = owner.id("director.create", json!({"name":"zz-Peer"}));
    owner.idle(&peer);
    let spawn = |parent: &str, name: &str| {
        world.agent_client(parent).id(
            "agents.spawn",
            json!({"role":"worker", "cwd":world.path("work"), "name":name}),
        )
    };
    let lead = spawn(&director, "Lead");
    owner.idle(&lead);
    let branch = spawn(&lead, "Branch");
    owner.idle(&branch);
    let deep = spawn(&branch, "Deep");
    owner.idle(&deep);
    owner.ok("agents.stop", json!({"id":branch,"mode":"park"}));
    assert_eq!(owner.row(&branch)["lifecycle"]["state"], "parked");

    let mut terminal = TuiPty::spawn(&world, 30, 116, &[]);
    wait_shown(&mut terminal, "to director ·");
    // General is selected; move down into Lead without expanding the branch.
    terminal.send(b" w");
    wait_shown(&mut terminal, "▸ Lead");
    assert!(!terminal.shown("Deep"));
    terminal.send(b"j\r");
    wait_shown(&mut terminal, "to Lead ·");
    terminal.send(b"iLead draft\x1b[27u\x1b[27u");
    wait_shown(&mut terminal, "Lead draft");
    terminal.send(b" tc");
    let first = compact.wait_for_peer();
    let second = compact.wait_for_peer(); // Both native calls are in flight before either receipt.

    terminal.send(b" g");
    wait_shown(&mut terminal, "zz-Peer");
    terminal.send(b"j\r");
    wait_shown(&mut terminal, "to zz-Peer ·");
    terminal.send(b"iunrelated turn\r");
    wait_shown(&mut terminal, "unrelated reply");
    terminal.send(b"\x1b[27u\x1b[27u g");
    wait_shown(&mut terminal, "Directors");
    terminal.send(b"k\r");
    wait_shown(&mut terminal, "to Lead ·");
    wait_shown(&mut terminal, "Lead draft");

    first.release();
    second.release();
    wait_shown(
        &mut terminal,
        "Compact tree at Lead: 2 of 3 confirmed, 1 skipped",
    );
    for id in [&lead, &deep] {
        assert!(
            owner
                .transcript(id)
                .to_string()
                .contains("compacted tree history")
        );
    }
    assert_eq!(owner.row(&branch)["lifecycle"]["state"], "parked");
    assert!(!world.agent_dir(&branch).join("events.2.log").exists());
    assert!(
        !owner
            .transcript(&peer)
            .to_string()
            .contains("compacted tree history")
    );

    // Existing delivery can relay the native request to its parked parent.
    // This is separate from Tree compaction, which already proved no wake.
    let question = demi_protocol::interaction::RoutedRequest {
        agent_name: "Deep".into(),
        request: serde_json::from_value(json!({
            "id":format!("{deep}/L1/tree-question"),"agentId":deep,"createdAt":1,"nativeId":"tree-question",
            "body":{"kind":"elicitation","request":{"mode":"form","sessionId":deep,
                "message":"Private tree question","requestedSchema":{
                    "type":"object","properties":{"answer":{"type":"string"}},"required":["answer"]
                }
            }}
        })).unwrap(),
    };
    let receive = |message: String| {
        pi_reply(
            json!({"type":"prompt","message":message,"streamingBehavior":"followUp"}),
            json!({"disposition":"handled"}),
        )
    };
    world.expect_case(
        "worker",
        vec![receive(demi_protocol::envelope::format_requests(&[
            question,
        ]))],
    );
    world.expect_case("worker", vec![receive(format!(
        "<agent-result id=\"{deep}\" name=\"Deep\" turn=\"1\" status=\"aborted\">\n\n</agent-result>"
    ))]);
    owner.ok("agents.send", json!({"id":deep,"text":"open native input"}));
    owner.until(&deep, "native input", |r| r["openRequests"] == 1);
    owner.ok(
        "agents.send",
        json!({"id":deep,"text":"queued only for Deep","mode":"follow_up"}),
    );
    terminal.wait_for("open question reached TUI", WAIT, |t| {
        t.output_contains(&title_marker(1))
    });
    terminal.send(b" tx");
    wait_shown(&mut terminal, "Interrupt tree at Lead?");
    assert!(terminal.shown("1 of 3 agents") && terminal.shown("Enter Interrupt"));
    terminal.key(pty::ESC);
    assert_eq!(owner.row(&deep)["openRequests"], 1);
    terminal.send(b" tx");
    wait_shown(&mut terminal, "Enter Interrupt");
    terminal.send(b"\r");
    wait_shown(
        &mut terminal,
        "Interrupt tree at Lead: 1 of 3 requested, 2 skipped",
    );
    owner.idle(&deep);
    assert_eq!(owner.row(&deep)["lifecycle"]["state"], "running");
    assert_eq!(owner.row(&deep)["openRequests"], 0);
    assert!(terminal.shown("Lead draft") && !terminal.shown("queued only for Deep"));
    terminal.send(b" w");
    wait_shown(&mut terminal, "▸ Lead");
    terminal.send(b"\x1b[Cj\x1b[Cj\r");
    wait_shown(&mut terminal, "to Deep ·");
    wait_shown(&mut terminal, "queued only for Deep");
    quit_case(&world, &mut terminal);
}

#[test]
fn tui_hydrates_another_chat_while_send_waits_for_pi() {
    let world = World::for_tui();
    let gate = world.pi_gate("hold Send in Pi preflight compaction");
    let mut original = common::pi_text_exchange("original prompt", "original reply");
    original["emit"].as_array_mut().unwrap().splice(
        0..0,
        [
            json!({"record":{"type":"compaction_start","reason":"threshold"}}),
            json!({"wait":gate.path()}),
            json!({"record":{"type":"compaction_end","reason":"threshold","result":{"summary":"preflight summary"}}}),
        ],
    );
    world.scripted_role(
        "director",
        json!({"reusable":telemetry_except(&[]),"steps":[original]}),
    );
    world.expect_prompt("create parked history", "unique parked history reply");
    world.ok(&[
        "agent",
        "dispatch",
        "--name",
        "parked-story",
        "create parked history",
    ]);
    world.idle("parked-story");
    world.ok(&["agent", "stop", "parked-story"]);
    world.until("parked-story", "parked", |r| {
        r["lifecycle"]["state"] == "parked"
    });

    let mut tui = TuiPty::spawn(&world, 32, 116, &[]);
    wait_shown(&mut tui, "to director ·");
    let director = world.idle("director");
    let log = world
        .agent_dir(director["id"].as_str().unwrap())
        .join("events.1.log");
    let prompt_count = || {
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|line| line.contains("\"type\":\"prompt\""))
            .count()
    };
    tui.send(b"ioriginal prompt\r");
    let release = gate.wait_for_peer();
    wait_shown(&mut tui, "Sending to director");
    tui.send(b" + new revision\r");
    tui.wait_for("pending Send rejects another Enter", WAIT, |t| {
        t.shown("Not sent again; still sending to director")
            && t.shown("original prompt + new revision")
    });
    assert_eq!(prompt_count(), 1);
    tui.send(b"\x1b[27u\x1b[27u");
    choose_project_chat(&mut tui, "parked-story");
    tui.wait_for(
        "parked history hydrates before the Send receipt",
        WAIT,
        |t| t.shown("unique parked history reply") && t.shown("Sending to director"),
    );
    assert_eq!(world.row("director")["status"], "compacting");

    release.release();
    tui.wait_for("receipt settles without switching chats", WAIT, |t| {
        t.shown("to parked-story ·") && !t.shown("Sending to director")
    });
    // The CLI-dispatched parked worker is unrooted. Use Directors to return
    // to the original chat rather than looking for General in its Projects.
    tui.send(b"\x1b[27u g");
    tui.wait_for("director choice", WAIT, |t| {
        t.shown("Directors") && t.shown("director ·")
    });
    tui.send(b"\r");
    tui.wait_for("original chat preserves the newer draft", WAIT, |t| {
        t.shown("to director ·")
            && t.shown("original reply")
            && t.shown("original prompt + new revision")
    });
    assert_eq!(prompt_count(), 1, "Demi must not repeat the Send");
    quit_case(&world, &mut tui);
}
