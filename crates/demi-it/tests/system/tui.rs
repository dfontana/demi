//! End-to-end TUI tests over portable Unix PTYs and a maintained VT100 parser.
use std::fs;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::Signal;
use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;
use vt100::{Cell, Color};

use crate::{common, pty};
use common::{Client, WAIT, World};
use common::{pi_pid, process_alive};
use pty::{ScriptedPeer, TuiPty, kill_pid, terminal_mode, wait_for_world};

mod handoff;
mod paste;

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
            addressed(t, "w1") && peer.call_count("agents.commands") == 1
        });
    } else if !mode.starts_with("graphics") && mode != "hung" {
        terminal.wait_for("initial row and transcript fetch", WAIT, |t| {
            addressed(t, "w1") && peer.call_count("transcript.get") >= 1
        });
        assert!(
            !terminal.output_contains(b"\x1b_Ga=T"),
            "image transmission without a positive graphics reply"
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

fn addressed(terminal: &TuiPty, agent: &str) -> bool {
    terminal.screen_rows().iter().any(|row| {
        row.strip_prefix("To ")
            .and_then(|address| address.split_whitespace().next())
            == Some(agent)
    })
}

fn desk_selected(terminal: &TuiPty, title: &str) -> bool {
    terminal.screen_rows().iter().any(|row| {
        row.strip_prefix("› ")
            .and_then(|selected| selected.trim_start().strip_prefix(title))
            .is_some_and(|suffix| suffix.starts_with(' '))
    })
}

fn choose_unrooted_chat(terminal: &mut TuiPty, direction: &[u8], target: &str) {
    terminal.send(b" w");
    wait_shown(terminal, "Project desk");
    terminal.send(direction);
    terminal.wait_for("exact unrooted Desk row selected", WAIT, |t| {
        desk_selected(t, target)
    });
    terminal.send(b"\r");
    terminal.wait_for("unrooted chat selected", WAIT, |t| addressed(t, target));
}

fn assert_titles(terminal: &TuiPty, expected: &[&str]) {
    let output = String::from_utf8_lossy(terminal.output());
    let titles: Vec<_> = output
        .split("\x1b]2;")
        .skip(1)
        .map(|frame| frame.split_once("\x1b\\").expect("unterminated OSC 2").0)
        .collect();
    assert_eq!(titles, expected, "terminal title sequence");
    assert!(!output.contains("\x1b]0;"), "unexpected OSC 0 title");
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

fn wait_for_transcript_chunk(client: &mut Client, id: &str, kind: &str, text: &str) {
    let mut last = Value::Null;
    assert!(
        common::wait(|| {
            last = client.transcript(id);
            last["entries"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["update"]["sessionUpdate"] == kind
                        && entry["update"]["content"]["text"] == text
                })
            })
        }),
        "transcript never recorded {kind} with {text:?}: {last}"
    );
}

fn project_agent_heading_count(terminal: &TuiPty, label: &str) -> usize {
    terminal
        .screen_rows()
        .iter()
        .filter(|row| {
            let Some(mut heading) = row.trim().strip_prefix("│ ") else {
                return false;
            };
            heading = heading
                .strip_prefix("▸ ")
                .or_else(|| heading.strip_prefix("▾ "))
                .unwrap_or(heading);
            heading == label
        })
        .count()
}

fn set_chat_mode(terminal: &mut TuiPty, mode: &str) {
    // Leave the composer and focus the transcript before its Space v toggle.
    terminal.key(pty::ESC);
    terminal.key(pty::ESC);
    terminal.send(b" v");
    terminal.wait_for(&format!("{mode} chat mode"), WAIT, |t| chat_mode(t, mode));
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
        world.runtime().join("demid.sock").exists() && addressed(t, "director")
    });
    let row = world.idle("director");
    let id = row["id"].as_str().unwrap();
    let daemon = world.daemon_pid().expect("autostarted daemon PID");
    let pi = pi_pid(&world, id, 1);
    assert!(world.agent_dir(id).join("launch.1.json").is_file());
    first.send(format!("i{prompt}\r").as_bytes());
    let hold = gate.wait_for_peer();
    wait_chat_state(&mut first, "director", "thinking");
    first.hangup();

    let mut second = TuiPty::spawn(&world, 28, 110, &[]);
    wait_chat_state(&mut second, "director", "thinking");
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
fn streamed_whitespace_assistant_chunk_has_no_phantom_heading_in_quiet_or_all() {
    const ROWS: u16 = 28;
    const COLS: u16 = 54;
    let mut world = World::for_tui();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = common::ensure_director(&mut owner);

    let prompt = "Summarize the offline fixture";
    let thought = "I should inspect the fixture first.";
    let whitespace = " \n\t ";
    let answer = "The fixture contains synthetic data.";
    let thought_gate = world.pi_gate("hold after a genuine thought delta");
    let whitespace_gate = world.pi_gate("hold after whitespace-only text delta");
    let answer_gate = world.pi_gate("hold after actual assistant text");
    let mut exchange = common::pi_text_exchange(prompt, answer);
    exchange["emit"].as_array_mut().unwrap().splice(
        3..6,
        [
            json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":thought}}}),
            json!({"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"thinking","thinking":thought}]}}}),
            json!({"wait":thought_gate.path()}),
            json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":whitespace}}}),
            json!({"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":whitespace}]}}}),
            json!({"wait":whitespace_gate.path()}),
            json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":answer}}}),
            json!({"wait":answer_gate.path()}),
            json!({"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":answer}],"usage":{"input":10,"output":2}}}}),
        ],
    );
    world.expect_case("director", vec![exchange]);

    let mut terminal = TuiPty::spawn(&world, ROWS, COLS, &[]);
    terminal.wait_for("General opens in Quiet", WAIT, |t| {
        addressed(t, "director") && chat_mode(t, "Quiet")
    });
    terminal.send(format!("i{prompt}\r").as_bytes());
    let after_thought = thought_gate.wait_for_peer();
    wait_for_transcript_chunk(&mut owner, &root, "agent_thought_chunk", thought);
    terminal.wait_for("streaming thought is hidden in Quiet", WAIT, |t| {
        chat_mode(t, "Quiet") && t.shown(prompt) && !t.shown(thought)
    });

    after_thought.release();
    let after_whitespace = whitespace_gate.wait_for_peer();
    wait_for_transcript_chunk(&mut owner, &root, "agent_message_chunk", whitespace);
    after_whitespace.release();
    let after_answer = answer_gate.wait_for_peer();
    wait_for_transcript_chunk(&mut owner, &root, "agent_message_chunk", answer);
    terminal.wait_for("actual answer paints in Quiet", WAIT, |t| {
        chat_mode(t, "Quiet") && t.shown(answer) && !t.shown(thought)
    });
    assert_eq!(
        project_agent_heading_count(&terminal, "director"),
        1,
        "{}",
        terminal.screen()
    );

    set_chat_mode(&mut terminal, "All");
    terminal.wait_for("thought and answer remain visible in All", WAIT, |t| {
        chat_mode(t, "All") && t.shown(thought) && t.shown(answer)
    });
    assert_eq!(
        project_agent_heading_count(&terminal, "director"),
        1,
        "{}",
        terminal.screen()
    );
    after_answer.release();
    owner.idle(&root);
    quit_case(&world, &mut terminal);
}

#[test]
fn a_new_question_rings_the_bell_once_and_help_is_an_overlay() {
    let (world, peer, mut terminal) = adversarial_world("bell", 28, 110);
    assert!(terminal.footer().contains("? keys") && !terminal.footer().contains("Space commands"));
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
        addressed(&terminal, "w1") && !terminal.shown("Compose reply"),
        "bare r opened the Inbox:\n{}",
        terminal.screen()
    );
    terminal.key(b" ");
    wait_shown(&mut terminal, "Space · Leader");
    for action in [
        "w  Project desk",
        "g  Directors",
        "i  Inbox",
        "u  Updates",
        "l  Issues",
        "c  Chat",
        "p  Project",
        "b  Boards",
        "a  Agent",
        "t  Tree",
        "q  Quit TUI",
    ] {
        assert!(
            terminal.shown(action),
            "missing {action:?}:\n{}",
            terminal.screen()
        );
    }
    for removed in [
        "a  Attach",
        "p  Park",
        "k  Kill",
        "d  Delete",
        "a  Agent board",
        "r  Repo boards",
        "e  External review",
        "n  New director",
        "r  Resume",
    ] {
        assert!(
            !terminal.shown(removed),
            "operation or board action leaked into the root menu {removed:?}:\n{}",
            terminal.screen()
        );
    }
    terminal.key(b"a");
    wait_shown(&mut terminal, "Space a · Agent");
    for action in [
        "a  Attach",
        "r  Resume",
        "p  Park",
        "w  Wake",
        "k  Kill",
        "d  Delete",
    ] {
        assert!(
            terminal.shown(action),
            "missing {action:?}:\n{}",
            terminal.screen()
        );
    }
    terminal.key(pty::ESC);
    terminal.wait_for("Esc closes Agent menu", Duration::from_secs(8), |t| {
        !t.shown("Space a · Agent") && addressed(t, "w1")
    });
    terminal.key(b" b");
    terminal.wait_for("Boards submenu", Duration::from_secs(8), |t| {
        t.shown("Space b · Boards")
    });
    for action in ["a  Agent board", "r  Repo boards"] {
        assert!(
            terminal.shown(action),
            "missing {action:?}:\n{}",
            terminal.screen()
        );
    }
    terminal.key(pty::ESC);
    terminal.wait_for("Esc closes Boards", Duration::from_secs(8), |t| {
        !t.shown("Space b · Boards") && addressed(t, "w1")
    });
    terminal.key(b" ");
    wait_shown(&mut terminal, "Space · Leader");
    terminal.key(b"?");
    wait_shown(&mut terminal, "? · Transcript");
    assert!(terminal.shown("Space commands") && terminal.shown("Step through blocks"));
    for removed in [
        "Open commands",
        "Write to recipient",
        "needing input",
        "focus inbox pane",
        "create a named peer director",
        "space a a",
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
    terminal.wait_for(
        "help and its underlying menu closed",
        Duration::from_secs(8),
        |t| !t.shown("? · Transcript") && !t.shown("Space · Leader") && addressed(t, "w1"),
    );
    quit_case(&world, &mut terminal);
}

#[test]
fn nested_leader_popups_escape_and_reject_old_destructive_keys() {
    let (world, peer, mut terminal) = adversarial_world("leader", 28, 110);
    terminal.send(b"ichord draft\x1b[27u");
    wait_shown(&mut terminal, "chord draft");

    terminal.send(b" ");
    wait_shown(&mut terminal, "Space · Leader");
    terminal.send(b"a");
    wait_shown(&mut terminal, "Space a · Agent");
    terminal.send(b"\x7f");
    wait_shown(&mut terminal, "Space · Leader");
    assert!(!terminal.shown("Space a · Agent"));
    terminal.send(b"a");
    wait_shown(&mut terminal, "Space a · Agent");
    terminal.send(pty::ESC);
    terminal.wait_for("Esc closes nested menu", Duration::from_secs(8), |t| {
        !t.shown("Space a · Agent")
            && !t.shown("Space · Leader")
            && addressed(t, "w1")
            && t.shown("chord draft")
    });
    assert!(!terminal.shown("Kill w1?") && !terminal.shown("Delete agent"));

    // p now opens Project; the other retired root shortcuts must neither
    // execute an operation nor fall through to the editor or another menu.
    for old_key in *b"okdBAern" {
        terminal.send(b" ");
        wait_shown(&mut terminal, "Space · Leader");
        terminal.send(&[old_key]);
        wait_shown(
            &mut terminal,
            &format!("No command for Space {}", char::from(old_key)),
        );
        terminal.send(pty::ESC);
        terminal.wait_for("Esc returns to original draft", WAIT, |t| {
            !t.shown("Space · Leader") && addressed(t, "w1") && t.shown("chord draft")
        });
        assert!(!terminal.shown("Kill w1?") && !terminal.shown("Delete agent"));
        assert!(
            !terminal.shown("Agent board · pull-only")
                && !terminal.shown("Repository boards · pull-only")
        );
        assert!(peer.interrupts().is_empty() && peer.begins().is_empty());
        assert!(
            !peer
                .calls()
                .iter()
                .any(|call| matches!(call.as_str(), "agents.stop" | "agents.remove"))
        );
    }

    terminal.send(b" a");
    wait_shown(&mut terminal, "Space a · Agent");
    peer.push_row(json!({"id":"w1","name":"w1","role":"worker","depth":0,"harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"parked"},"status":"idle","openRequests":0}));
    wait_shown(&mut terminal, "Context changed · no action taken");
    terminal.send(b"a");
    terminal.wait_for("stale Agent menu did not start Attach", WAIT, |t| {
        !t.shown("Space a · Agent") && t.shown("chord draft")
    });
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
            addressed(t, "w1")
                && peer.call_count("agents.list") > 0
                && peer.call_count("transcript.get") > 0
        },
    );
    assert!(
        !terminal.shown("Agents") && !terminal.shown("Threads"),
        "the narrow TUI has no persistent sidebar:\n{}",
        terminal.screen()
    );
    terminal.key(b"\t\t\r");
    wait_shown(&mut terminal, "Project desk");
    wait_shown(&mut terminal, "▸ w2");
    // Desk lists unrooted chats independently; navigate to the exact lead.
    for _ in 0..3 {
        if desk_selected(&terminal, "▸ w2") {
            break;
        }
        terminal.key(b"\x1b[B");
    }
    assert!(desk_selected(&terminal, "▸ w2"), "{}", terminal.screen());
    terminal.send(b"\x1b[C");
    wait_shown(&mut terminal, "└ w3");
    terminal.send(b"\x1b[B");
    terminal.wait_for("exact descendant selected", WAIT, |t| {
        desk_selected(t, "└ w3")
    });
    terminal.send(b"\r");
    terminal.wait_for("deep agent selected through Desk", WAIT, |t| {
        addressed(t, "w3") && !t.shown("Agents") && !t.shown("Threads")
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
    peer.open_request(long);
    peer.open_request(json!({
        "id":"P","agentId":"w3","createdAt":2,"nativeId":"P",
        "body":{"kind":"permission","request":{
            "sessionId":"s","toolCall":{"toolCallId":"t","title":"bash"},
            "options":[{"optionId":"allow","name":"Allow this operation after reviewing its long explanation","kind":"allow_once"}]
        }}
    }));
    wait_shown(&mut terminal, "Inbox 2");
    terminal.key(b"\t\t\t");
    terminal.wait_for(
        "Tab reaches Inbox after Directors and Projects",
        Duration::from_secs(8),
        |t| t.shown("From w2 · S") && t.shown("↵ review") && !addressed(t, "w3"),
    );
    terminal.key(b"\r");
    for text in [
        "From w2",
        "deliberately long question",
        "narrow pane and remains",
        "readable.",
        "stays readable",
    ] {
        wait_shown(&mut terminal, text);
    }
    terminal.key(b"\x1b[<65;5;4M");
    terminal.wait_for(
        "Inbox prompt scroll keeps the request and choices pinned",
        WAIT,
        |t| {
            t.shown("Prompt row 03")
                && t.shown("stays readable")
                && t.shown("From w2")
                && !t.shown("deliberately long question")
        },
    );
    terminal.key(b"\x1b[<64;5;4M");
    wait_shown(&mut terminal, "deliberately long question");
    terminal.key(b"\x1b[27u");
    terminal.key(b"\x1b[B");
    terminal.wait_for("permission request selected in the list", WAIT, |t| {
        t.shown("From w3 · P") && t.shown("↵ review")
    });
    terminal.send(b"\r");
    for text in ["From w3 · P", "long explanation", "Allow once"] {
        wait_shown(&mut terminal, text);
    }
    terminal.send(b"yn\x1b[13;1:3u\x1b[13;1:1u");
    wait_shown(&mut terminal, "Choose a permission option");
    assert!(peer.responses().is_empty());
    terminal.key(b"\x1b[27u");
    terminal.wait_for("inbox list", Duration::from_secs(8), |t| {
        t.shown("From w3 · P") && t.shown("↵ review") && !t.shown("Allow once")
    });
    terminal.send(pty::ESC);
    terminal.wait_for(
        "Inbox escapes to the original chat and header focus",
        WAIT,
        |t| addressed(t, "w3") && !t.shown("From w3 · P"),
    );
    terminal.send(b"?");
    wait_shown(&mut terminal, "? · Chat navigation");
    terminal.send(pty::ESC); // close help, retaining the Projects control
    terminal.send(pty::ESC); // leave the Projects control for the transcript
    // Open requests remain: Transcript → Directors → Projects → Inbox → Input.
    terminal.key(b"\t\t\t\t");
    terminal.send(b"typed");
    terminal.wait_for("input pane", Duration::from_secs(8), |t| {
        t.shown("typed") && addressed(t, "w3") && t.footer().contains("INSERT")
    });
    terminal.key(pty::ESC);
    terminal.key(pty::ESC);
    terminal.wait_for(
        "Escape returns to the transcript",
        Duration::from_secs(8),
        |t| addressed(t, "w3") && !t.shown("From w3 · P") && !t.footer().contains("NORMAL"),
    );
    assert!(
        !terminal.shown("Agents") && !terminal.shown("Threads"),
        "the composer returns to the same deep transcript:\n{}",
        terminal.screen()
    );
    terminal.send(b" ak");
    wait_shown(&mut terminal, "Kill w3?");
    assert!(terminal.shown("Descendants are not targeted."));
    assert!(terminal.shown("Enter kill") && terminal.shown("Esc Cancel"));
    for gesture in [
        b"\x03".as_slice(),
        b"\x1b[<65;5;5M",
        b"\x1b[200~y\x1b[201~",
        b"y",
        b"\x1b[121;1:2u",
        b"\x1b[13;1:2u",
    ] {
        terminal.key(gesture);
        assert!(terminal.shown("Kill w3?") && terminal.shown("Enter kill"));
    }
    terminal.send(pty::ESC);
    terminal.wait_for("Esc cancels review without issuing Kill", WAIT, |t| {
        !t.shown("Kill w3?") && addressed(t, "w3") && t.shown("typed")
    });
    assert!(peer.calls().iter().all(|call| call != "agents.stop"));
    assert!(peer.interrupts().is_empty());
    terminal.key(b"?");
    wait_shown(&mut terminal, "? · Transcript");
    assert!(terminal.shown("Step through blocks") && !terminal.shown("Decline request"));
    terminal.send(pty::ESC);
    terminal.wait_for("help closed", WAIT, |t| !t.shown("? · Transcript"));
    terminal.send(&[b"i", pty::ESC, b"%vdi/not-a-command"].concat());
    terminal.wait_for("slash popup", Duration::from_secs(8), |t| {
        t.shown("Commands") && t.shown("No matching command") && addressed(t, "w3")
    });
    quit_case(&world, &mut terminal);
}

#[test]
fn terminal_title_stays_demi_as_inbox_changes_and_clears_on_exit() {
    let (world, peer, mut terminal) = adversarial_world("kitty", 28, 110);
    assert_titles(&terminal, &["demi"]);
    peer.open_request(ScriptedPeer::text_request("K", "w2"));
    wait_shown(&mut terminal, "Inbox 1");
    terminal.send(b" i");
    wait_shown(&mut terminal, "From w2 · K");
    terminal.send(b"\r");
    wait_shown(&mut terminal, "default-K");
    terminal.send(b"!\r");
    wait_shown(&mut terminal, "Answer accepted");
    let responses = peer.responses();
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["requestId"], "K");
    assert_eq!(
        responses[0]["response"]["response"]["content"]["answer"],
        "default-K!"
    );
    terminal.send(pty::ESC);
    terminal.wait_for("back to chat with no Inbox badge", WAIT, |t| {
        addressed(t, "w1") && !t.shown("Inbox")
    });
    quit_case(&world, &mut terminal);
    assert_titles(&terminal, &["demi", ""]);
}

#[test]
fn snapshot_race_keeps_rows_and_inbox_pushes_that_arrive_during_the_list_fetch() {
    let (world, peer, mut terminal) = adversarial_world("snapshot-race", 28, 110);
    terminal.wait_for(
        "racing question reaches the Inbox badge",
        Duration::from_secs(8),
        |t| {
            addressed(t, "w1")
                && t.shown("Inbox 1")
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
        t.shown("From w2 · R") && t.shown("Compose reply R") && t.shown("default-R")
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
            terminal.wait_for("fresh graphics query after handoff", WAIT, |t| {
                t.output_contains(b"\x1b_Gi=32,s=1,v=1,a=q,")
            });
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
    terminal.send(b"\x08\x08\x1b[127;1:2u\x1b[127;1:3u\r");
    terminal.wait_for("inbox response", Duration::from_secs(8), |_| {
        peer.responses().len() == 1
    });
    assert_eq!(
        peer.responses()[0]["response"]["response"]["content"]["answer"],
        "default"
    );
    terminal.wait_for("inbox response accepted", Duration::from_secs(8), |t| {
        t.shown("Receipt")
            && t.shown("Answer accepted")
            && t.shown("From w1 · BS")
            && !t.shown("Action pending")
    });
    assert_eq!(peer.responses()[0]["requestId"], "BS");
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

    terminal.send(b"i\x1b[27u?");
    wait_shown(&mut terminal, "? · Composer");
    assert!(terminal.shown("Alt+⇧+s") && terminal.shown("Alt+Ctrl+s"));
    terminal.key(pty::ESC);
    terminal.key(b"i");
    terminal.key(KITTY_CTRL_S);
    wait_shown(&mut terminal, "Nothing to stash");

    terminal.key(b"original answer");
    terminal.key(LEGACY_SHIFT_S);
    terminal.wait_for("stashed and cleared", WAIT, |t| {
        t.shown("● Stashed") && !t.shown("original answer")
    });

    terminal.send(&[pty::ESC, pty::ESC].concat());
    choose_unrooted_chat(&mut terminal, b"\x1b[B", "w2");
    terminal.send(b"i");
    terminal.key(KITTY_CTRL_S);
    wait_shown(&mut terminal, "Nothing to stash");
    assert!(!terminal.shown("● Stashed"));
    assert!(!terminal.shown("original answer"));
    terminal.send(&[pty::ESC, pty::ESC].concat());
    choose_unrooted_chat(&mut terminal, b"\x1b[A", "w1");
    terminal.send(b"i");
    wait_shown(&mut terminal, "● Stashed");

    terminal.key(b"urgent aside");
    terminal.key(KITTY_SHIFT_S);
    wait_shown(&mut terminal, "Both drafts kept");
    assert!(terminal.shown("urgent aside"));
    assert!(terminal.shown("● Stashed"));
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
            t.shown("original answer") && !t.shown("● Stashed")
        });
        if let Some(restash) = restash {
            terminal.key(restash);
            terminal.wait_for("stashed again", WAIT, |t| {
                t.shown("● Stashed") && !t.shown("original answer")
            });
        }
    }
    // The modifier-free chord toggles the same stash without Enter or a
    // review. Confirm the composer and popup state on each side of the toggle.
    terminal.key(&[pty::ESC, b" cs"].concat());
    terminal.wait_for("chord immediately stashes the current draft", WAIT, |t| {
        t.shown("● Stashed") && !t.shown("original answer") && !t.shown("Space c · Chat")
    });
    assert!(!terminal.shown("Drafts / w1"));
    assert_eq!(peer.sent().len(), 1);
    terminal.key(b" cs");
    terminal.wait_for("chord immediately restores the original draft", WAIT, |t| {
        t.shown("original answer") && !t.shown("● Stashed") && !t.shown("Space c · Chat")
    });
    assert!(!terminal.shown("Drafts / w1"));
    assert_eq!(peer.sent().len(), 1);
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
            pi_reply(json!({"type":"get_available_thinking_levels"}), json!({"levels":["minimal","xhigh","high","medium"]})),
            common::pi_text_exchange(&draft, "received exact long paste")
        ]
    }));
    let mut terminal = TuiPty::spawn(&world, 22, 48, &[]);
    terminal.wait_for("director is addressed", WAIT, |t| addressed(t, "director"));
    terminal.send(b"i/thinking\r");
    wait_shown(&mut terminal, "Choose thinking");
    terminal.send(b"hi");
    wait_shown(&mut terminal, "Search: hi");
    wait_shown(&mut terminal, "› high");
    terminal.send(b"\x1b[B");
    wait_shown(&mut terminal, "› xhigh");
    terminal.paste(b"NOT-FOR-COMPOSER");
    wait_shown(&mut terminal, "No matching levels");
    terminal.key(b"\r");
    assert!(terminal.shown("No matching levels"));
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
    terminal.send(b" q");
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
    terminal.wait_for(
        "first receipt clears progress but not the edited draft",
        WAIT,
        |t| !t.shown("Sending to w1…") && t.inserting("original new draft"),
    );
    assert_eq!(
        peer.sent().len(),
        1,
        "receipt must not send the edited draft"
    );
    terminal.send(b"\r");
    terminal.wait_for("explicit second send receives its own receipt", WAIT, |t| {
        peer.sent().len() == 2 && t.inserting("")
    });
    assert_eq!(peer.sent()[0]["text"], "original");
    assert_eq!(peer.sent()[1]["text"], "original new draft");
    quit_case(&world, &mut terminal);
    assert_eq!(peer.sent().len(), 2, "neither draft is replayed");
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
    // Not-attempted and refused allowed deliberate retry; the identical
    // wording without a no-effect receipt did not. Inspect, then back out,
    // and verify neither Enter nor Esc unlocks the unconfirmed draft.
    for attempt in 0..2 {
        terminal.send(b"\r");
        terminal.wait_for("exact unconfirmed submission review", WAIT, |t| {
            t.shown("Mode: Send (auto)")
                && t.shown("Recipient ID: w1")
                && t.shown("keep this draft")
                && t.shown("r re-arm")
        });
        terminal.key(b"\r");
        assert_eq!(peer.sent().len(), 3, "Enter cannot re-arm or resend");
        assert!(terminal.shown("Mode: Send (auto)"));
        if attempt == 0 {
            terminal.send(pty::ESC);
            terminal.wait_for(
                "cancelled inspection preserves the exact draft",
                WAIT,
                |t| !t.shown("Mode: Send (auto)") && t.inserting("keep this draft"),
            );
        }
    }
    terminal.send(b"r");
    terminal.wait_for("deliberate re-arm without dispatch", WAIT, |t| {
        t.shown("Draft re-armed") && t.inserting("keep this draft")
    });
    assert_eq!(peer.sent().len(), 3, "re-arm itself sends nothing");
    terminal.send(b"\r");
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
    wait_shown(&mut terminal, "Warning: Not sent again");
    assert_eq!(peer.sent().len(), 1);
    terminal.key(b"\x1b[27u");
    peer.release();
    wait_shown(&mut terminal, "Error: Send to w1 not confirmed");
    terminal.key(b" cn");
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
    terminal.key(b" q");
    terminal.collect(Duration::from_millis(100));
    assert!(terminal.shown("Message · esc close") && !terminal.shown("Quit Demi?"));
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
    // The second Enter's pending-send warning clipped before the lost receipt.
    wait_shown(&mut terminal, "Issue details · 1/2");
    assert!(terminal.shown("Not sent again"));
    terminal.key(b"\t");
    wait_shown(&mut terminal, "Issue details · 2/2");
    assert!(terminal.shown("Check: send to w1"));
    let terminal_entries = count_bytes(terminal.output(), b"\x1b[>7u");
    terminal.key(b"e"); // The fixture's editor is `true`, not a live harness.
    terminal.wait_for(
        "terminal is restored to Issue details after the editor",
        WAIT,
        |t| t.shown("Issue details") && count_bytes(t.output(), b"\x1b[>7u") > terminal_entries,
    );
    terminal.key(b"d");
    wait_shown(&mut terminal, "Dismissed #2 · not resolved");
    assert!(terminal.shown("Not sent again"));
    terminal.key(b"\x1b[27u");
    terminal.wait_for("dismissal leaves the draft unchanged", WAIT, |t| {
        !t.shown("Check: send to w1") && t.shown("private owner draft")
    });
    terminal.send(b"\r");
    wait_shown(&mut terminal, "Mode: Send (auto)");
    // On this tight terminal the review scrolls; the original ID and exact
    // draft are evidence carried through both link recovery and dismissal.
    terminal.send(b"\x1b[F");
    terminal.wait_for("original transmission still inspectable", WAIT, |t| {
        t.shown("Recipient ID: w1")
            && t.shown("Original submission")
            && t.shown("private owner draft")
    });
    assert_eq!(peer.sent().len(), 1, "dismissal must not unlock blind Send");
    terminal.send(pty::ESC);
    terminal.wait_for("still fenced after leaving review", WAIT, |t| {
        !t.shown("Mode: Send (auto)") && t.shown("private owner draft")
    });
    quit_case(&world, &mut terminal);
    let sent = peer.sent();
    assert_eq!(sent.len(), 1, "recovery must never replay");
    assert_eq!(sent[0]["id"], "w1");
    assert_eq!(sent[0]["text"], "private owner draft");
}

#[test]
fn missing_send_feed_cannot_release_held_input_on_a_reachable_command_socket() {
    let (world, peer, mut terminal) = adversarial_world("send-feed-gap", 28, 105);
    let text = "owner draft during feed loss";
    terminal.key(format!("i{text}").as_bytes());
    wait_shown(&mut terminal, text);
    peer.disconnect_first_subscriber();
    terminal.wait_for("rejected replacement feed", WAIT, |t| {
        peer.call_count("events.subscribe") > 1 && t.shown("reconnecting")
    });
    let rows = world.client().ok("agents.list", json!({}));
    assert_eq!(rows[0]["id"], "w1");
    assert_eq!(
        rows[0]["held"], 1,
        "command socket is live with newer held state"
    );

    terminal.send(b"\r");
    terminal.wait_for("local refusal with exact draft", WAIT, |t| {
        t.shown("Send to w1 not attempted") && t.inserting(text)
    });
    assert!(peer.sent().is_empty());
    assert!(
        !terminal.shown("Check: send"),
        "nothing reached the receipt lane"
    );

    peer.release();
    terminal.wait_for("fresh held state in the composer", WAIT, |t| {
        t.shown("Held by Demi: 1 unsent") && t.shown(text)
    });
    assert!(peer.sent().is_empty(), "reconnect does not replay Enter");
    terminal.send(b"\r");
    terminal.wait_for(
        "held release review of the exact recipient and draft",
        WAIT,
        |t| {
            t.shown("Send with held input")
                && t.shown("Recipient ID: w1")
                && t.shown(text)
                && t.shown("s send with held")
        },
    );
    terminal.key(b"\r");
    assert!(peer.sent().is_empty(), "Enter cannot accept held release");
    terminal.send(b"s");
    terminal.wait_for("affirmative Send and confirmed draft clear", WAIT, |t| {
        peer.sent().len() == 1 && !t.shown(text) && !t.shown("Sending to w1")
    });
    assert_eq!(peer.sent()[0]["id"], "w1");
    assert_eq!(peer.sent()[0]["text"], text);
    quit_case(&world, &mut terminal);
}

#[test]
fn catalogued_slash_send_keeps_draft_until_receipt_and_history_cannot_bypass_review() {
    let (world, peer, mut terminal) = adversarial_world("send-slash-gap", 28, 105);
    let text = "/skill:review  inspect this";
    terminal.send(format!("i{text}\r").as_bytes());
    terminal.wait_for("catalogued slash Send waiting for its receipt", WAIT, |t| {
        peer.sent().len() == 1 && t.shown("Sending to w1") && t.inserting(text)
    });
    terminal.key(b"\x1b[A\r");
    assert_eq!(
        peer.sent().len(),
        1,
        "Up and Enter cannot duplicate an in-flight command"
    );
    peer.release();
    terminal.wait_for("lost receipt with the unchanged slash draft", WAIT, |t| {
        t.shown("Send to w1 not confirmed") && t.inserting(text)
    });
    terminal.send(b"\r");
    terminal.wait_for("exact uncertain slash review", WAIT, |t| {
        t.shown("Recipient ID: w1") && t.shown(text) && t.shown("r re-arm")
    });
    terminal.key(b"\r");
    assert_eq!(peer.sent().len(), 1);
    terminal.key(pty::ESC);
    terminal.key(b"\x1b[27u%di"); // Deliberately clear the draft; recall it with a new revision.
    terminal.wait_for("empty draft before history recall", WAIT, |t| {
        t.inserting("")
    });
    terminal.send(b"\x1b[A");
    terminal.wait_for("exact original command recalled from history", WAIT, |t| {
        t.inserting(text)
    });
    terminal.send(b"\r");
    terminal.wait_for("recalled command still requires review", WAIT, |t| {
        t.shown("Recipient ID: w1") && t.shown(text) && t.shown("r re-arm")
    });
    assert_eq!(peer.sent().len(), 1);
    terminal.send(b"r");
    terminal.wait_for("re-arm without replay", WAIT, |t| {
        t.shown("Draft re-armed") && t.inserting(text)
    });
    assert_eq!(peer.sent().len(), 1);
    terminal.send(b"\r");
    terminal.wait_for(
        "typed acceptance clears only the retried draft",
        WAIT,
        |t| peer.sent().len() == 2 && t.inserting(""),
    );
    assert!(
        peer.sent()
            .iter()
            .all(|p| p["id"] == "w1" && p["text"] == text)
    );
    quit_case(&world, &mut terminal);
}

fn clipboard_transaction(terminal: &TuiPty, kind: &str) -> Option<String> {
    let bytes = String::from_utf8_lossy(terminal.output());
    bytes.split("\x1b]5522;").skip(1).find_map(|frame| {
        let (body, _) = frame.split_once("\x1b\\")?;
        let meta = body.split(';').next()?;
        if !meta
            .split(':')
            .any(|p| p.strip_prefix("type=") == Some(kind))
        {
            return None;
        }
        meta.split(':')
            .find_map(|p| p.strip_prefix("id="))
            .map(str::to_owned)
    })
}

#[test]
fn terminal_status_follows_unselected_work_and_clears_on_disconnect_and_exit() {
    let (world, peer, mut terminal) = adversarial_world("plain", 24, 100);
    assert!(terminal.output_contains(b"\x1b]7501;?\x1b\\"));
    assert!(!terminal.output_contains(b"\x1b]7501;state="));
    terminal.send(b"\x1b]7501;?\x1b\\\x1b[?1;2c");
    let clear = b"\x1b]7501;state=clear:id=demi\x1b\\";
    let working = b"\x1b]7501;state=working:id=demi:app=demi\x1b\\";
    terminal.wait_for("initial status has no historical outcome", WAIT, |t| {
        t.output_contains(clear)
    });
    let other = |status: &str| {
        json!({"id":"w2","name":"w2","role":"worker","depth":1,
        "parentId":"w1","harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},
        "status":status,"openRequests":0})
    };
    peer.push_row(other("thinking"));
    terminal.wait_for("work in another chat", WAIT, |t| t.output_contains(working));
    assert!(addressed(&terminal, "w1"));
    peer.open_request(ScriptedPeer::text_request("A", "w2"));
    terminal.wait_for("other chat needs input", WAIT, |t| {
        t.output_contains(b"\x1b]7501;state=blocked:id=demi:app=demi:kind=question\x1b\\")
    });
    terminal.key(b" i");
    wait_shown(&mut terminal, "Inbox");
    peer.close_request("A");
    terminal.wait_for("work still active", WAIT, |t| {
        count_bytes(t.output(), working) == 2
    });
    peer.push_row(other("idle"));
    terminal.wait_for("no evidence, no Done", WAIT, |t| {
        count_bytes(t.output(), clear) == 2
    });
    assert!(!terminal.output_contains(b"\x1b]7501;state=done"));
    peer.push_row(other("thinking"));
    terminal.wait_for("new activity", WAIT, |t| {
        count_bytes(t.output(), working) == 3
    });
    peer.disconnect_first_subscriber();
    terminal.wait_for("no stale work after disconnect", WAIT, |t| {
        count_bytes(t.output(), clear) >= 3
    });
    terminal.wait_for("subscription restored", WAIT, |_| {
        peer.call_count("agents.list") >= 2
    });
    peer.push_row(other("thinking"));
    terminal.wait_for("fresh activity after reconnect", WAIT, |t| {
        count_bytes(t.output(), working) >= 4
    });
    let before = count_bytes(terminal.output(), clear);
    terminal.key(b"\x1b[27u");
    quit_case(&world, &mut terminal);
    assert_eq!(count_bytes(terminal.output(), clear), before + 1);
}

#[test]
fn returning_from_an_editor_does_not_replay_the_previous_leases_enter() {
    let (world, peer, mut terminal) = adversarial_world("plain", 24, 120);
    terminal.key(b"iunsent");
    wait_shown(&mut terminal, "unsent");
    terminal.send(b"\x07\r");
    terminal.wait_for("fresh probe after editor", WAIT, |t| {
        count_bytes(t.output(), b"\x1b[?5522$p") == 2 && t.shown("unsent")
    });
    terminal.key(b"x");
    wait_shown(&mut terminal, "unsentx");
    assert!(peer.sent().is_empty());
    quit_case(&world, &mut terminal);
}

#[test]
fn silent_ssh_terminal_gets_nothing_until_an_explicit_editor_yank() {
    let world = World::socket_only();
    let peer = ScriptedPeer::start(&world, "plain");
    let mut terminal = TuiPty::spawn(
        &world,
        28,
        54,
        &[
            ("TERM", "xterm-256color"),
            ("SSH_CONNECTION", "192.0.2.9 49152 192.0.2.10 22"),
        ],
    );
    terminal.wait_for("owner chat", WAIT, |t| addressed(t, "w1"));
    assert!(terminal.output_contains(b"\x1b[?5522$p"));
    terminal.send(b"i");
    terminal.paste("café 界\nsecond".as_bytes());
    wait_shown(&mut terminal, "second");
    terminal.collect(Duration::from_millis(2100)); // No replies, even to DA1.
    assert!(!terminal.output_contains(b"\x1b]52;"));
    terminal.send(b"\x1b[27u%y");
    wait_shown(&mut terminal, "Copy sent · unconfirmed");
    assert!(!terminal.shown("Copied to clipboard"));
    assert!(peer.sent().is_empty());
    quit_case(&world, &mut terminal);
    // The editor includes the selected final line ending.
    assert!(terminal.output_contains(b"\x1b]52;c;Y2Fmw6kg55WMCnNlY29uZAo=\x07"));
    assert_eq!(count_bytes(terminal.output(), b"\x1b]52;"), 1);
    assert!(!terminal.output_contains(b"\x1b]5522;"));
}

#[test]
fn editor_yank_accepts_fresh_presses_but_not_reported_repeats() {
    let (world, peer, mut terminal) = adversarial_world("plain", 24, 120);
    terminal.send(b"\x1b[?5522;0$yihello\x1b[27u");
    for count in 1..=2 {
        terminal.send(b"%\x1b[121;1:1u\x1b[121;1:2u\x1b[121;1:3u");
        terminal.wait_for("editor yank delivered", WAIT, |t| {
            count_bytes(t.output(), b"\x1b]52;c;aGVsbG8K\x07") >= count
        });
    }
    assert!(peer.sent().is_empty());
    quit_case(&world, &mut terminal);
    assert_eq!(count_bytes(terminal.output(), b"\x1b]52;"), 2);
}

#[test]
fn assistant_copy_is_bound_to_the_terminal_that_requested_it() {
    for handoff in [false, true] {
        let (world, peer, mut terminal) = adversarial_world("spinner", 24, 120);
        terminal.send(b"\x1b[?5522;0$yi/copy");
        wait_shown(&mut terminal, "/copy");
        terminal.send(b"\r");
        terminal.wait_for("assistant text requested", WAIT, |_| {
            peer.controls().len() == 1
        });
        assert_eq!(peer.controls()[0]["action"]["kind"], "copy_assistant_text");
        if handoff {
            terminal.send(b"\x07");
            terminal.wait_for("editor handed back the terminal", WAIT, |t| {
                count_bytes(t.output(), b"\x1b[?5522$p") == 2
            });
            terminal.send(b"\x1b[?5522;0$y");
        }
        assert!(!terminal.output_contains(b"\x1b]52;"));
        peer.release_control(0);
        let expected = if handoff {
            "Copy canceled"
        } else {
            "Copy sent · unconfirmed"
        };
        wait_shown(&mut terminal, expected);
        assert!(peer.sent().is_empty());
        quit_case(&world, &mut terminal);
        assert_eq!(
            count_bytes(terminal.output(), b"\x1b]52;"),
            usize::from(!handoff)
        );
        assert_eq!(
            terminal.output_contains(b"\x1b]52;c;cmVzcG9uc2U=\x07"),
            !handoff
        );
        assert!(!terminal.output_contains(b"\x1b]5522;"));
    }
}

#[test]
fn early_yank_waits_for_5522_and_never_falls_back_after_a_write() {
    let (world, peer, mut terminal) = adversarial_world("plain", 24, 120);
    terminal.send(b"ihello\x1b[27u%y");
    wait_shown(&mut terminal, "Copying…");
    assert!(!terminal.output_contains(b"\x1b]5522;"));
    terminal.send(b"\x1b[?5522;2$y");
    terminal.wait_for("one tracked yank", WAIT, |t| {
        clipboard_transaction(t, "write").is_some()
    });
    let id = clipboard_transaction(&terminal, "write").unwrap();
    assert!(terminal.output_contains(b"\x1b]5522;type=wdata:mime=dGV4dC9wbGFpbg==;aGVsbG8K\x1b\\"));
    terminal.send(format!("\x1b]5522;type=write:status=EPERM:id={id}\x1b\\").as_bytes());
    wait_shown(&mut terminal, "clipboard access was denied");
    terminal.key(format!("\x1b]5522;type=write:status=DONE:id={id}\x1b\\").as_bytes());
    assert!(!terminal.shown("Copied to clipboard"));
    // A new deliberate yank still uses 5522. Leave it unanswered.
    terminal.send(b"%y");
    wait_shown(&mut terminal, "Clipboard unconfirmed · timed out");
    assert!(terminal.shown("hello") && peer.sent().is_empty());
    quit_case(&world, &mut terminal);
    assert_eq!(count_bytes(terminal.output(), b"type=write:"), 2);
    assert!(!terminal.output_contains(b"\x1b]52;"));
}

#[test]
fn pending_yank_is_retired_before_handoff_and_never_replayed() {
    let (world, peer, mut terminal) = adversarial_world("plain", 28, 54);
    terminal.send(b"iold draft\x1b[27u%y");
    wait_shown(&mut terminal, "Copying…");
    terminal.send(b"\x07");
    terminal.wait_for("editor returned to a fresh probe", WAIT, |t| {
        count_bytes(t.output(), b"\x1b[?5522$p") == 2 && t.shown("old draft")
    });
    terminal.key(b"\x1b[?5522;0$y");
    assert!(!terminal.output_contains(b"\x1b]52;"));
    terminal.send(b"i\x1b[200~new \x1b[201~\x1b[27u%y");
    wait_shown(&mut terminal, "Copy sent · unconfirmed");
    assert!(peer.sent().is_empty());
    quit_case(&world, &mut terminal);
    assert_eq!(count_bytes(terminal.output(), b"\x1b]52;"), 1);
    assert!(!terminal.output_contains(b"\x1b]5522;"));
}

#[test]
fn osc52_issue_yank_is_not_a_receipt() {
    let (world, _peer, mut terminal) = adversarial_world("issue-triage", 22, 40);
    terminal.send(b"\x1b[?5522;0$yiprivate draft\x1b[27u\r l");
    wait_shown(&mut terminal, "diagnostic 1");
    assert!(!terminal.output_contains(b"\x1b]52;"));
    terminal.send(b"y");
    wait_shown(&mut terminal, "Copy sent · unconfirmed");
    assert!(!terminal.shown("Body copied"));
    assert!(terminal.shown("diagnostic 1"));
    quit_case(&world, &mut terminal);
    assert_eq!(count_bytes(terminal.output(), b"\x1b]52;"), 1);
    assert!(!terminal.output_contains(b"\x1b]5522;"));
}

#[test]
fn ambiguous_relay_does_not_initiate_clipboard_drop_or_alerts() {
    let world = World::socket_only();
    let peer = ScriptedPeer::start(&world, "plain");
    let mut terminal = TuiPty::spawn(&world, 22, 54, &[("ZMX_SESSION", "outer")]);
    terminal.wait_for("owner chat", WAIT, |t| addressed(t, "w1"));
    terminal.send(b"\x1b[?5522;2$yi");
    terminal.paste(b"/client/path");
    terminal.send(
        concat!(
            "\x1b]5522;type=read:status=OK:pw=dGVzdA==\x1b\\",
            "\x1b]5522;type=read:status=DATA:mime=Lg==:pw=dGVzdA==;dGV4dC9wbGFpbgo=\x1b\\",
            "\x1b]5522;type=read:status=DONE:pw=dGVzdA==\x1b\\",
            " literal",
        )
        .as_bytes(),
    );
    wait_shown(&mut terminal, "/client/path literal");
    terminal.send(b"\x1b[27u%y");
    wait_shown(&mut terminal, "Clipboard unavailable: terminal route");
    for prefix in [
        &b"\x1b[?5522"[..],
        b"\x1b]5522;",
        b"\x1b]72;",
        b"\x1b]99;",
        b"\x1b]52;",
    ] {
        assert!(!terminal.output_contains(prefix));
    }
    assert!(peer.sent().is_empty());
    quit_case(&world, &mut terminal);
}

#[test]
fn osc_paste_is_grant_scoped_and_never_submits() {
    let (world, peer, mut terminal) = adversarial_world("plain", 24, 120);
    assert!(terminal.output_contains(b"\x1b[?5522$p"));
    assert!(!terminal.output_contains(b"\x1b]5522;"));
    terminal.send(b"\x1b[?5522;2$yi");
    terminal.wait_for("paste enabled only in Insert", WAIT, |t| {
        t.output_contains(b"\x1b[?5522h")
    });
    terminal.paste(b"typed ");
    assert!(clipboard_transaction(&terminal, "read").is_none());
    terminal.send(
        concat!(
            "\x1b]5522;type=read:status=OK:pw=dGVzdA==\x1b\\",
            "\x1b]5522;type=read:status=DATA:mime=Lg==:pw=dGVzdA==;dGV4dC9wbGFpbgo=\x1b\\",
            "\x1b]5522;type=read:status=DONE:pw=dGVzdA==\x1b\\",
        )
        .as_bytes(),
    );
    terminal.wait_for("single grant redemption", WAIT, |t| {
        clipboard_transaction(t, "read").is_some()
    });
    let id = clipboard_transaction(&terminal, "read").unwrap();
    let answer = format!(
        "\x1b]5522;type=read:status=OK:id={id}\x1b\\\x1b]5522;type=read:status=DATA:mime=dGV4dC9wbGFpbg==:id={id};bGl0ZXJhbCBwYXN0ZQ==\x1b\\\x1b]5522;type=read:status=DONE:id={id}\x1b\\"
    );
    terminal.send(answer.as_bytes());
    wait_shown(&mut terminal, "typed literal paste");
    terminal.key(answer.as_bytes());
    assert_eq!(count_bytes(terminal.output(), b"type=read"), 1);
    assert!(!terminal.shown("pasteliteral"));
    assert!(peer.sent().is_empty());
    terminal.send(b"\x1b[27u");
    terminal.wait_for("paste disarmed", WAIT, |t| {
        t.output_contains(b"\x1b[?5522l")
    });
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
        terminal.send(b"\x1b[?5522;2$y");
        // Each issue comes from a distinct, deliberate submission, not
        // repeated Enter on the same unconfirmed text.
        terminal.send(b"i");
        for count in 1..=4 {
            if count > 1 {
                terminal.send(b"%di");
            }
            terminal.send(format!("private owner draft {count}\x1b[27u\r l").as_bytes());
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
                && !paint.contains("? keys")
                && !paint.contains("Space commands")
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
        wait_shown(&mut terminal, "Copying Body");
        let id = clipboard_transaction(&terminal, "write").unwrap();
        terminal.key(b"\x1b]5522;type=write:status=DONE:id=stale\x1b\\");
        assert!(!terminal.shown("Body copied"));
        terminal.send(format!("\x1b]5522;type=write:status=DONE:id={id}\x1b\\").as_bytes());
        wait_shown(&mut terminal, "Body copied");
        assert_eq!(count_bytes(terminal.output(), b"type=write:"), 1);
        assert!(!terminal.output_contains(b"\x1b]52;"));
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
        assert_eq!(
            peer.sent()
                .iter()
                .map(|entry| entry["text"].as_str().unwrap())
                .collect::<Vec<_>>(),
            (1..=4)
                .map(|n| format!("private owner draft {n}"))
                .collect::<Vec<_>>(),
            "only the four deliberately edited drafts were sent"
        );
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
    late_panel_journey(b" ba", "Agent board · pull-only");
}

fn late_panel_journey(open: &[u8], title: &str) {
    let (world, peer, mut terminal) = adversarial_world("feedback-panel-late", 24, 80);
    terminal.key(b"i/panel\x1b[27u\r");
    wait_shown(&mut terminal, "Will run once loaded if unchanged");
    terminal.key(open);
    let opens_board = open == b" ba";
    let exact_surface = |t: &TuiPty| t.shown(title) && (!opens_board || t.shown("Parent ID: w1"));
    terminal.wait_for("requested reader owns the keys", WAIT, exact_surface);
    // Hydration follows the catalog completion. Don't test an earlier frame
    // while the worker is still waiting on the deliberately delayed response.
    assert_eq!(peer.call_count("transcript.get"), 0);
    peer.release();
    terminal.wait_for("catalog completed behind the visible surface", WAIT, |t| {
        peer.call_count("transcript.get") > 0 && exact_surface(t)
    });
    if opens_board {
        wait_shown(&mut terminal, "No threads in this agent board.");
        assert_eq!(peer.call_count("boards.threads"), 1);
    }
    // The same Esc must leave the visible surface (not an invisible panel).
    terminal.key(pty::ESC);
    terminal.wait_for("back to the retained panel draft", WAIT, |t| {
        addressed(t, "w1") && t.shown("/panel") && !t.shown(title)
    });
    let catalogs = peer.call_count("agents.commands");
    // Board returns to Transcript. Issue details restores the normal editor.
    // For both, Enter in the composer may now use the cached native command;
    // the fixture has no live route, so the panel itself reports that fact.
    if opens_board {
        terminal.key(b"i");
    }
    terminal.key(b"\r");
    wait_shown(&mut terminal, "Native panel unavailable");
    assert_eq!(peer.call_count("agents.commands"), catalogs);
    assert!(peer.sent().is_empty());
    terminal.key(pty::ESC);
    quit_case(&world, &mut terminal);
}

fn chat_mode(terminal: &TuiPty, mode: &str) -> bool {
    terminal
        .screen_rows()
        .iter()
        .any(|row| row.starts_with("To ") && row.split_whitespace().last() == Some(mode))
}

fn composer_rule_cells<'a>(terminal: &'a TuiPty, activity: &str) -> Option<Vec<&'a Cell>> {
    // These journeys have a one-line editor and no held/queued rows. Read
    // its rule, never the similar separator below the chat header.
    let rows = terminal.screen_rows();
    let row = rows.len().checked_sub(3)?;
    let prefix = if activity.is_empty() {
        String::new()
    } else {
        format!(" {activity} ")
    };
    let width = rows[row]
        .strip_prefix(&prefix)?
        .chars()
        .take_while(|ch| matches!(ch, '─' | '·' | '•' | '●'))
        .count();
    let start = prefix.width();
    (width >= 4).then(|| {
        (start..start + width)
            .map(|x| terminal.cell(row, x).expect("painted rule cell"))
            .collect()
    })
}

fn echo_frame(cells: &[&Cell], border: Color, ink: Color, bold: bool) -> Option<String> {
    if cells.iter().all(|c| c.contents() == "─") {
        return None;
    }
    assert!(cells.len() >= 7);
    let mut frame = String::new();
    for (i, cell) in cells.iter().enumerate() {
        let glyph = cell.contents();
        if i < 7 {
            assert!(matches!(glyph, "·" | "•" | "●"), "echo cell {i}: {glyph}");
            assert_eq!((cell.fgcolor(), cell.bold()), (ink, bold), "echo cell {i}");
            frame.push_str(glyph);
        } else {
            assert_eq!(
                (glyph, cell.fgcolor(), cell.bold()),
                ("─", border, false),
                "rule cell {i}"
            );
        }
        assert!(
            !cell.is_wide() && !cell.is_wide_continuation(),
            "rule cell {i}"
        );
    }
    assert!(frame.chars().eq(frame.chars().rev()), "echo frame: {frame}");
    Some(frame)
}

fn static_rule(terminal: &TuiPty, activity: &str) -> bool {
    composer_rule_cells(terminal, activity).is_some_and(|cells| {
        cells
            .iter()
            .all(|cell| cell.contents() == "─" && cell.fgcolor() == cells[0].fgcolor())
    })
}

fn animates(terminal: &mut TuiPty, peer: &ScriptedPeer, activity: &str, message: &str) {
    terminal.wait_for("working composer rule", Duration::from_secs(8), |t| {
        composer_rule_cells(t, activity)
            .is_some_and(|cells| echo_frame(&cells, Color::Idx(2), Color::Default, true).is_some())
            && (message.is_empty() || t.shown(message))
    });
    let writes = peer.writes_len();
    let end = Instant::now() + Duration::from_millis(450);
    let mut frames = std::collections::HashSet::new();
    while Instant::now() < end {
        terminal.collect(Duration::from_millis(30));
        let cells = composer_rule_cells(terminal, activity).unwrap_or_else(|| {
            panic!(
                "working rule for {activity:?} vanished:\n{}",
                terminal.screen()
            )
        });
        assert!(
            message.is_empty() || terminal.shown(message),
            "{}",
            terminal.screen()
        );
        let frame = echo_frame(&cells, Color::Idx(2), Color::Default, true).unwrap_or_else(|| {
            panic!(
                "working rule {activity:?} has no echo:\n{}",
                terminal.screen()
            )
        });
        frames.insert(frame);
    }
    assert!(frames.len() >= 2, "composer echo did not advance");
    assert_eq!(
        peer.writes_len(),
        writes,
        "daemon wrote during animation sample"
    );
}

fn stopped(terminal: &mut TuiPty, rule: &str, message: &str) {
    terminal.wait_for("static composer rule", Duration::from_secs(8), |t| {
        t.shown(message) && static_rule(t, rule)
    });
}

// Sample real silence on pending Send, unrelated work and a return to idle,
// not every label change. App tests cover the tick deadline.
fn stays_stopped(terminal: &mut TuiPty, rule: &str, message: &str) {
    stopped(terminal, rule, message);
    terminal.collect(Duration::from_millis(150));
    assert!(static_rule(terminal, rule), "{}", terminal.screen());
    assert!(
        terminal.quiet(Duration::from_millis(350)),
        "idle composer kept redrawing"
    );
}

#[test]
fn composer_echo_uses_the_full_unlabeled_rule_with_distinct_normal_and_insert_ink() {
    for width in [28, 54, 120] {
        let (world, peer, mut terminal) = adversarial_world("spinner", 28, width);
        peer.push_row(json!({"id":"w1","name":"w1","role":"director","depth":0,"harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"thinking","openRequests":0}));
        for (key, mode, border, ink, bold) in [
            (
                b"i".as_slice(),
                "INSERT",
                Color::Idx(2),
                Color::Default,
                true,
            ),
            (pty::ESC, "NORMAL", Color::Idx(6), Color::Idx(2), false),
        ] {
            terminal.send(key);
            terminal.wait_for(
                "two anchored echo frames in the focused composer mode",
                WAIT,
                {
                    let mut first = None;
                    move |t| {
                        if t.footer().split_whitespace().next() != Some(mode) {
                            return false;
                        }
                        let Some(cells) = composer_rule_cells(t, "") else {
                            return false;
                        };
                        assert_eq!(cells.len(), usize::from(width));
                        let Some(frame) = echo_frame(&cells, border, ink, bold) else {
                            return false;
                        };
                        first.get_or_insert_with(|| frame.clone()) != &frame
                    }
                },
            );
        }
        assert!(peer.sent().is_empty() && peer.interrupts().is_empty());
        quit_case(&world, &mut terminal);
    }
}

#[test]
fn composer_echo_follows_the_open_chat_while_deep_work_continues() {
    for (rows, cols) in [(24, 120), (28, 54), (22, 40)] {
        let mut world = World::for_tui();
        let gate = world.pi_gate("keep Deep working across chat switches");
        let mut exchange = common::pi_text_exchange("investigate", "finished");
        exchange["emit"]
            .as_array_mut()
            .unwrap()
            .insert(2, json!({"wait":gate.path()}));
        world.expect_case("worker", vec![exchange]);
        world.start_daemon(&[]);
        let mut owner = world.client();
        let director = common::ensure_director(&mut owner);
        let spawn = |parent: &str, name: &str| {
            let id = world.agent_client(parent).id(
                "agents.spawn",
                json!({"role":"worker", "cwd":world.path("work"), "name":name}),
            );
            world.idle(name);
            id
        };
        let lead = spawn(&director, "Lead");
        spawn(&director, "Other");
        let branch = spawn(&lead, "Branch");
        let take = owner.ok(
            "project.takeQuiet",
            json!({"directorId":director,"leadId":lead,"expectedRevision":0,
                "operationId":"01M9TH7A28JVDZ30P89K9R7501"}),
        );
        assert_eq!(take["disposition"]["status"], "applied");
        let deep = world.agent_client(&branch).id(
            "agents.spawn",
            json!({"role":"worker", "cwd":world.path("work"), "name":"Deep", "task":"investigate"}),
        );
        let release = gate.wait_for_peer();
        let result = format!(
            "<agent-result id=\"{deep}\" name=\"Deep\" turn=\"1\" status=\"done\">\nfinished\n</agent-result>"
        );
        world.expect_case(
            "worker",
            vec![pi_reply(
                json!({"type":"prompt","message":result,"streamingBehavior":"followUp"}),
                json!({"disposition":"handled"}),
            )],
        );
        let mut tui = TuiPty::spawn(&world, rows, cols, &[]);
        let moving = |tui: &mut TuiPty, recipient| {
            let mut first = None;
            tui.wait_for("Deep animates the selected branch", WAIT, |t| {
                if !chat_addressed_to(t, recipient) {
                    return false;
                }
                let Some(cells) = composer_rule_cells(t, "Deep thinking") else {
                    return false;
                };
                let Some(frame) = echo_frame(&cells, Color::Default, Color::Idx(2), false) else {
                    return false;
                };
                first.get_or_insert_with(|| frame.clone()) != &frame
            });
        };
        moving(&mut tui, "director");
        tui.key(b"\t\t\r");
        wait_shown(&mut tui, "▸ Lead");
        assert!(!tui.shown("Deep"), "the working branch starts folded");
        tui.key(b"jj\r");
        wait_shown(&mut tui, "Other / Overview");
        tui.key(b" pl");
        wait_chat_state(&mut tui, "Other", "idle");
        stopped(&mut tui, "", "To Other");
        // Let the new transcript settle. An out-of-scope animation would
        // keep writing to the PTY even if its glyphs weren't drawn.
        let deadline = Instant::now() + WAIT;
        while !tui.quiet(Duration::from_millis(350)) {
            assert!(Instant::now() < deadline, "idle sibling kept redrawing");
        }
        assert!(static_rule(&tui, ""));
        tui.key(b" w");
        wait_shown(&mut tui, "▸ Lead");
        tui.key(b"k\r");
        wait_shown(&mut tui, "Lead / Overview");
        tui.key(b" pl");
        moving(&mut tui, "Lead");
        release.release();
        owner.idle(&deep);
        stopped(&mut tui, "", "To Lead");
        tui.quit();
    }
}

#[test]
fn composer_echo_animates_for_confirmed_tree_work_not_pending_requests() {
    let (world, peer, mut terminal) = adversarial_world("spinner", 28, 110);
    terminal.wait_for("command catalog", Duration::from_secs(8), |_| {
        peer.call_count("agents.commands") > 0
    });
    // Observe both startup reads before Send without fabricating a report
    // as a synchronization signal. Opening Updates must not read legacy New.
    terminal.wait_for("startup chat state applied", WAIT, |t| chat_mode(t, "All"));
    terminal.key(b" u");
    wait_shown(&mut terminal, "No new reports.");
    terminal.key(pty::ESC);
    terminal.wait_for("back to the loaded conversation", WAIT, |t| {
        !t.shown("No new reports.") && chat_mode(t, "All")
    });
    assert_eq!(peer.call_count("project.newLeadReplies"), 0);
    assert_eq!(peer.call_count("project.seeLeadReplies"), 0);
    terminal.send(b"ioriginal\r");
    terminal.wait_for("send received", Duration::from_secs(8), |_| {
        peer.sent().len() == 1
    });
    stays_stopped(&mut terminal, "Sending to w1…", "Sending to w1…");
    terminal.send(b" edited while waiting");
    wait_shown(&mut terminal, "original edited while waiting");
    assert_eq!(peer.sent().len(), 1);
    peer.push_row(json!({"id":"w1","name":"w1","role":"director","depth":0,"harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"thinking","openRequests":0,"extensionStatus":{"mcp":"MCP ready: 2 servers"}}));
    terminal.wait_for(
        "confirmed thinking and selected MCP status arrive during Send",
        WAIT,
        |t| t.shown("· thinking") && t.footer().ends_with("MCP ready: 2 servers"),
    );
    animates(
        &mut terminal,
        &peer,
        "Sending to w1…",
        "original edited while waiting",
    );
    peer.release();
    // The thinking row queued a chat-state read behind the pending Send.
    // Gone progress alone does not mean the peer has finished that read.
    terminal.wait_for("turn remains active after the chat refresh", WAIT, |t| {
        t.current_chat_telemetry()
            .is_some_and(|row| row.contains("· thinking"))
            && composer_rule_cells(t, "").is_some()
            && !t.shown("Sending to w1")
            && chat_mode(t, "Quiet")
    });
    assert!(!terminal.footer().contains("Message accepted"));
    animates(&mut terminal, &peer, "", "");
    assert!(terminal.shown("original edited while waiting"));
    terminal.send(b"\x03");
    terminal.wait_for("interrupt pending", Duration::from_secs(8), |_| {
        peer.interrupts().len() == 1
    });
    assert_eq!(peer.interrupts()[0]["id"], "w1");
    animates(&mut terminal, &peer, "", "Interrupting w1");
    peer.release_interrupt();
    terminal.wait_for("All presentation refreshed after Interrupt", WAIT, |t| {
        chat_mode(t, "All")
    });
    wait_chat_state(&mut terminal, "w1", "idle");
    stopped(&mut terminal, "", "Interrupt requested for w1");
    assert!(terminal.shown("original edited while waiting"));
    peer.push_row(json!({"id":"w2","name":"w2","role":"director","depth":0,"harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"thinking","openRequests":0}));
    stays_stopped(&mut terminal, "", "Interrupt requested for w1");

    let mut deep = json!({"id":"deep","name":"deep","role":"worker","depth":2,"parentId":"lead","harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"tool","openRequests":0});
    peer.push_row(deep.clone());
    animates(
        &mut terminal,
        &peer,
        "deep tool",
        "Interrupt requested for w1",
    );
    deep["status"] = json!("idle");
    peer.push_row(deep);
    stays_stopped(&mut terminal, "", "Interrupt requested for w1");

    terminal.send(b"\x1b[27u%vdi/name Spinner journey\r");
    terminal.wait_for("session-name control", Duration::from_secs(8), |_| {
        peer.controls().len() == 1
    });
    assert_eq!(
        peer.controls()[0]["action"],
        json!({"kind":"set_session_name","data":{"name":"Spinner journey"}})
    );
    stopped(&mut terminal, "", "Updating w1's session name");
    peer.release_control(0);
    stopped(
        &mut terminal,
        "",
        "Updated w1's session name to Spinner journey",
    );
    terminal.send(b"/name Rejected\r");
    terminal.wait_for("second control", Duration::from_secs(8), |_| {
        peer.controls().len() == 2
    });
    stopped(&mut terminal, "", "Updating w1's session name");
    assert!(!terminal.shown("/name Rejected"));
    peer.release_control(1);
    stopped(&mut terminal, "", "Name w1 not confirmed");
    assert!(!terminal.shown("/name Rejected"));
    terminal.key(b"\x1b[27u\x1b[27u ak");
    wait_shown(&mut terminal, "Kill w1?");
    terminal.key(pty::ESC);
    terminal.wait_for("cancelled Kill returns to static composer", WAIT, |t| {
        !t.shown("Kill w1?") && static_rule(t, "")
    });
    assert!(!peer.calls().iter().any(|call| call == "agents.stop"));
    assert_eq!(peer.sent().len(), 1);
    assert_eq!(peer.controls().len(), 2);
    quit_case(&world, &mut terminal);
}

#[test]
fn inbox_close_freezes_its_draft_and_external_editor_redraws_after_switching() {
    let (world, peer, mut terminal) = adversarial_world("inbox", 28, 110);
    terminal.key(b"iordinary prompt draft");
    terminal.key(b"\x1b[27u\x1b[27u");
    wait_shown(&mut terminal, "ordinary prompt draft");
    let prompt_row = terminal
        .screen_rows()
        .iter()
        .position(|row| row.trim_end() == "ordinary prompt draft")
        .expect("ordinary composer draft row before opening Inbox");
    terminal.send(b" i");
    terminal.wait_for(
        "Inbox owns the entire pane without a chat draft footer",
        WAIT,
        |t| {
            t.shown("Enter review")
                && !t.shown("Draft held · w1")
                && !t.shown("ordinary prompt draft")
                && !addressed(t, "w1")
        },
    );
    let y = terminal
        .screen_rows()
        .iter()
        .position(|row| row.starts_with("› w1 "))
        .expect("first request selected")
        + 1;
    terminal.key(format!("\x1b[<0;2;{y}M\x1b[<0;2;{y}m").as_bytes());
    assert!(desk_selected(&terminal, "w1") && terminal.shown("Enter review"));
    terminal.send(format!("\x1b[<65;2;{y}M").as_bytes());
    terminal.wait_for("wheel highlights B without opening its form", WAIT, |t| {
        desk_selected(t, "w2") && t.shown("Enter review") && !t.shown("default-B")
    });
    assert!(peer.responses().is_empty());
    terminal.send(format!("\x1b[<64;2;{y}M").as_bytes());
    terminal.wait_for("wheel returns to A without opening its form", WAIT, |t| {
        desk_selected(t, "w1") && t.shown("Enter review") && !t.shown("default-A")
    });
    terminal.key(b"\r");
    terminal.wait_for("first request form", Duration::from_secs(8), |t| {
        t.shown("Compose reply A")
            && t.shown("From w1 · A")
            && !t.shown("Draft held · w1")
            && !t.shown("ordinary prompt draft")
    });
    terminal.key(b"\x1b[27u\x1b[27u");
    terminal.wait_for(
        "Escape returns to the Inbox list",
        Duration::from_secs(8),
        |t| {
            t.shown("Inbox")
                && t.shown("Compose reply B")
                && !t.shown("Draft held · w1")
                && !t.shown("ordinary prompt draft")
        },
    );
    // A click at the old chat-composer coordinates cannot leave Inbox
    // or restore stale chat focus. Esc returns to the exact chat and draft.
    let click_prompt = format!("\x1b[<0;3;{}M\x1b[<0;3;{}m", prompt_row + 1, prompt_row + 1);
    terminal.key(click_prompt.as_bytes());
    assert!(
        terminal.shown("Inbox")
            && !terminal.shown("Draft held · w1")
            && !addressed(&terminal, "w1")
    );
    assert!(peer.sent().is_empty() && peer.responses().is_empty());
    terminal.send(pty::ESC);
    terminal.wait_for("Esc restores the exact ordinary chat draft", WAIT, |t| {
        addressed(t, "w1")
            && t.screen_rows()
                .iter()
                .any(|row| row.trim_end() == "ordinary prompt draft")
            && !t.shown("Compose reply A")
    });
    terminal.send(b" i");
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
    terminal.send(b"\x1b[27u\x1b[27u");
    terminal.wait_for("back to list with A's draft held", WAIT, |t| {
        t.shown("Enter review") && desk_selected(t, "w1")
    });
    terminal.send(format!("\x1b[<65;2;{y}M").as_bytes());
    terminal.wait_for("wheel away from A", WAIT, |t| desk_selected(t, "w2"));
    terminal.send(format!("\x1b[<64;2;{y}M").as_bytes());
    terminal.wait_for("wheel back to A", WAIT, |t| desk_selected(t, "w1"));
    terminal.send(b"\r");
    wait_shown(&mut terminal, "default-A DRAFT FOR A");
    assert!(peer.responses().is_empty());
    peer.close_request("A");
    terminal.wait_for(
        "read-only close receipt keeps the originating text",
        WAIT,
        |t| {
            t.shown("Already answered")
                && t.shown("default-A DRAFT FOR A")
                && !t.shown("Draft held · w1")
                && !t.shown("ordinary prompt draft")
                && !t.shown("Compose reply B")
        },
    );
    terminal.key(b"\r");
    assert!(peer.responses().is_empty());
    terminal.key(b"\x1b[27u\r");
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
    // The keyboard can prove a distinct Enter press with a CSI-u release.
    // Answer the same unedited default, without a fixed delay after opening.
    terminal.send(b"\x1b[13;1:3u\x1b[13;1:1u");
    terminal.wait_for("response recorded", Duration::from_secs(8), |_| {
        peer.responses().len() == 1
    });
    assert_eq!(peer.responses()[0]["requestId"], "B");
    assert_eq!(
        peer.responses()[0]["response"]["response"]["content"]["answer"],
        "default-B"
    );
    terminal.wait_for("accepted response", Duration::from_secs(8), |t| {
        t.shown("Receipt") && t.shown("Answer accepted") && !t.shown("Action pending")
    });
    terminal.key(b"\r");
    assert_eq!(peer.responses().len(), 1);
    quit_case(&world, &mut terminal);
    assert_titles(&terminal, &["demi", "", "demi", ""]);
}

#[test]
fn inbox_array_accepts_actual_checked_values_using_phone_width_and_physical_keys() {
    let (world, peer, mut terminal) = adversarial_world("forms", 28, 54);
    peer.open_request(json!({
        "id":"array", "agentId":"w2", "createdAt":1, "nativeId":"array",
        "body":{"kind":"elicitation","request":{
            "mode":"form", "sessionId":"s", "message":"Which builds should run?",
            "requestedSchema":{"type":"object","properties":{"answer":{
                "type":"array", "items":{"anyOf":[{"const":"mac","title":"macOS"},{"const":"linux","title":"Linux"}]},
                "default":["mac"], "minItems":1
            }}}
        }}
    }));
    wait_shown(&mut terminal, "Inbox 1");
    terminal.send(b" i");
    terminal.wait_for("array request appears in the Inbox list", WAIT, |t| {
        t.shown("From w2 · array") && t.shown("Enter review")
    });
    // One legacy key burst opens the request but is not answer consent,
    // even though the default selection already satisfies minItems.
    terminal.send(b"\r\r\r");
    wait_shown(&mut terminal, "Pause or release Enter, then answer.");
    assert!(terminal.shown("From w2 · array") && terminal.shown("[x] macOS"));
    assert!(peer.responses().is_empty());
    terminal.key(b"?");
    wait_shown(&mut terminal, "? · Inbox request");
    assert!(!terminal.shown("Space commands"));
    terminal.key(b" ");
    wait_shown(&mut terminal, "[x] macOS");
    assert!(!terminal.shown("Space · Leader"));
    terminal.key(b"\x1b[B ");
    wait_shown(&mut terminal, "[x] Linux");
    assert!(peer.responses().is_empty());
    terminal.key(b"\r");
    wait_shown(&mut terminal, "Answer accepted");
    assert_eq!(peer.responses().len(), 1);
    assert_eq!(peer.responses()[0]["requestId"], "array");
    assert_eq!(
        peer.responses()[0]["response"]["response"]["content"]["answer"],
        json!(["mac", "linux"])
    );
    terminal.key(b"\r");
    assert_eq!(peer.responses().len(), 1);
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
        t.shown("Receipt")
            && t.shown("Declined · no answer")
            && t.shown("From w2 · B")
            && !t.shown("Action pending")
    });
    quit_case(&world, &mut terminal);
}

#[test]
fn repeat_only_arrows_move_between_inbox_drafts_without_answering() {
    let (world, peer, mut terminal) = adversarial_world("inbox", 28, 54);
    terminal.send(b"iCHAT\x1b[27u\x1b[27u i");
    wait_shown(&mut terminal, "Enter review");
    terminal.send(b"\x1b[1;1:2B");
    terminal.wait_for("Down highlights B", WAIT, |t| desk_selected(t, "w2"));
    terminal.send(b"\x1b[1;1:2A\r");
    wait_shown(&mut terminal, "default-A");
    terminal.send(b"!\x1b[1;3:3C\x1b[1;3:2C\x1b[1;3:2C");
    wait_shown(&mut terminal, "default-B");
    terminal.send(b"X\x1b[1;1:2D-\x1b[1;1:2CY");
    wait_shown(&mut terminal, "default-B-XY");
    terminal.send(b"\x1b[1;3:2D");
    wait_shown(&mut terminal, "default-A!");
    // No releases: after a second of quiet a second Alt+Left tap
    // wraps back to B. Neither the first burst nor this tap answers.
    terminal.collect(Duration::from_millis(1100));
    terminal.send(b"\x1b[1;3:2D");
    wait_shown(&mut terminal, "default-B-XY");
    terminal.send(b"\x1b[27u\x1b[27u\x1b[27u");
    terminal.wait_for("return to unsent chat", WAIT, |t| {
        t.shown("CHAT") && addressed(t, "w1")
    });
    assert!(peer.responses().is_empty() && peer.sent().is_empty());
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
        |t| t.shown("?efault-B") && !t.shown("? · Inbox request"),
    );
    assert!(peer.sent().is_empty() && peer.responses().is_empty());
    quit_case(&world, &mut terminal);
}

#[test]
fn contextual_help_frames_local_keys_and_opens_space_at_supported_sizes() {
    for (width, height) in [(40, 22), (54, 28), (120, 24)] {
        let (world, peer, mut terminal) = adversarial_world("push", height, width);
        terminal.wait_for("live transcript feed", WAIT, |_| {
            peer.call_count("events.subscribe") == 1
        });
        let update = json!({"sessionUpdate":"agent_message_chunk","messageId":"busy",
            "content":{"type":"text","text": (1..=20).map(|n| format!("\nCheck {n:02}: expected output, no pending changes")).collect::<String>()}});
        peer.add_entry(json!({"at":1,"update":update}));
        peer.event(json!("w1"), json!({"type":"update","data":update}));
        wait_shown(&mut terminal, "Check 20:");
        terminal.key(b"idraft-to-keep\x1b[27u");
        wait_shown(&mut terminal, "draft-to-keep");
        terminal.key(b"?");
        wait_shown(&mut terminal, "? · Composer");
        let rows = terminal.screen_rows();
        let (top, (before_left, _)) = rows
            .iter()
            .enumerate()
            .find_map(|(y, row)| row.split_once('┏').map(|edges| (y, edges)))
            .expect("top of help frame");
        let left = before_left.width();
        let right = rows[top].split_once('┓').unwrap().0.width();
        let bottom = rows.iter().position(|row| row.contains('┗')).unwrap();
        for (row, col, glyph) in [
            (top, left, "┏"),
            (top, right, "┓"),
            (bottom, left, "┗"),
            (bottom, right, "┛"),
        ] {
            let cell = terminal.cell(row, col).unwrap();
            assert_eq!(cell.contents(), glyph);
            assert_eq!(cell.fgcolor(), Color::Idx(6));
        }
        for y in top + 1..bottom {
            assert_eq!(terminal.cell(y, left).unwrap().contents(), "┃");
            assert_eq!(terminal.cell(y, right).unwrap().contents(), "┃");
        }
        let (y, verb) = rows
            .iter()
            .enumerate()
            .find_map(|(y, row)| {
                row.split_once("Editor Select")
                    .map(|(prefix, _)| (y, prefix.width()))
            })
            .unwrap();
        let key = terminal.cell(y, left + 2).unwrap();
        assert_eq!(key.contents(), "v");
        assert_eq!(key.fgcolor(), Color::Idx(6));
        assert_eq!(terminal.cell(y, verb).unwrap().fgcolor(), Color::Default);
        // Padding after the heading must replace the busy transcript with
        // default-background cells, not just paint shortcut text over it.
        for x in left + 1..right {
            let cell = terminal.cell(top + 2, x).unwrap();
            assert!(cell.contents().trim().is_empty());
            assert_eq!(cell.bgcolor(), Color::Default);
        }
        let popup = rows[top + 1..bottom]
            .iter()
            .map(|row| row.split('┃').nth(1).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        for wanted in [
            "Editor Select",
            "Follow-up",
            "Stash / restore",
            "Esc back · Space commands",
        ] {
            assert!(popup.contains(wanted), "{width}x{height}: {popup}");
        }
        for omitted in [
            "Enter Insert",
            "Recall your queue",
            "Open commands",
            "Space c s",
            "Space v",
            "Same stash",
        ] {
            assert!(!popup.contains(omitted), "{width}x{height}: {popup}");
        }
        assert_eq!(popup.matches("Space").count(), 1);
        terminal.key(b" ");
        wait_shown(&mut terminal, "Space · Leader");
        assert!(!terminal.shown("? · Composer"));
        terminal.key(b"c");
        terminal.wait_for("usual Chat submenu", WAIT, |t| {
            t.shown("Space c · Chat") && t.shown("s  Stash / restore")
        });
        terminal.key(pty::ESC);
        wait_shown(&mut terminal, "draft-to-keep");
        assert!(addressed(&terminal, "w1") && terminal.footer().contains("NORMAL"));
        assert!(peer.sent().is_empty() && peer.responses().is_empty());
        quit_case(&world, &mut terminal);
    }
}

#[test]
fn compact_help_scrolls_with_terminal_wheel_and_returns_to_the_draft() {
    let (world, peer, mut terminal) = adversarial_world("help-mouse", 15, 36);
    terminal.key(b"idraft-to-keep\x1b[27u?");
    wait_shown(&mut terminal, "? · Composer");
    assert!(terminal.shown("Editor Select"), "{}", terminal.screen());
    // The one-based SGR coordinates use the left border as the wheel target.
    // Wheel outside that frame, and drags inside it, must not scroll help.
    let initial = terminal.screen_rows();
    terminal.key(b"\x1b[<65;1;7M");
    assert_eq!(terminal.screen_rows(), initial);
    terminal.key(b"\x1b[<65;2;7M");
    terminal.wait_for("help content moved up", WAIT, |t| {
        t.shown("? · Composer") && !t.shown("Editor Select") && t.shown("Complete / or @")
    });
    let after_wheel = terminal.screen_rows();
    terminal.key(b"\x1b[<0;9;7M\x1b[<32;9;10M\x1b[<0;9;10m");
    assert_eq!(
        terminal.screen_rows(),
        after_wheel,
        "left drag isn't a wheel"
    );
    terminal.key(b"\x1b[<64;2;7M");
    wait_shown(&mut terminal, "Editor Select");
    terminal.key(b"j");
    terminal.wait_for("j scrolls help by a row", WAIT, |t| {
        !t.shown("Editor Select") && t.shown("Edit in $EDITOR")
    });
    terminal.key(b"k");
    wait_shown(&mut terminal, "Editor Select");
    terminal.key(pty::ESC);
    wait_shown(&mut terminal, "draft-to-keep");
    assert!(!terminal.shown("? · Composer") && terminal.footer().contains("NORMAL"));
    assert!(peer.sent().is_empty() && peer.responses().is_empty());
    quit_case(&world, &mut terminal);
}

#[test]
fn compact_directors_page_and_desk_wheel_keep_the_chat_until_explicit_selection() {
    let (world, peer, mut terminal) = adversarial_world("mobile-wheel", 15, 36);
    terminal.key(b"idraft-under-chooser\x1b[27u");
    wait_shown(&mut terminal, "draft-under-chooser");
    terminal.key(b"p");
    assert!(terminal.shown("draft-under-chooser") && !terminal.shown("Project desk"));
    terminal.key(b"%d");
    terminal.wait_for("Normal d deletes the draft selection", WAIT, |t| {
        !t.shown("draft-under-chooser") && !t.shown("Directors")
    });
    terminal.key(b"u");
    wait_shown(&mut terminal, "draft-under-chooser");

    let wheel = |code, y| format!("\x1b[<{code};10;{y}M");
    terminal.send(b" g");
    terminal.wait_for("compact Directors page opens", WAIT, |t| {
        directors_page_visible(t) && desk_selected(t, "w1")
    });
    let rows = terminal.screen_rows();
    let first = rows
        .iter()
        .position(|row| row.starts_with("› w1 "))
        .unwrap();
    terminal.key(wheel(65, 1).as_bytes());
    assert_eq!(
        terminal.screen_rows()[first],
        rows[first],
        "header wheel is inert"
    );
    terminal.send(wheel(65, first + 1).as_bytes());
    terminal.wait_for("one step pans the overflowing list", WAIT, |t| {
        t.screen_rows()[first].starts_with("› zroot-00 ")
    });
    terminal.send(wheel(64, first + 1).as_bytes());
    terminal.wait_for("reverse wheel restores the first director", WAIT, |t| {
        t.screen_rows()[first] == rows[first]
    });
    terminal.send(pty::ESC);
    terminal.wait_for("Esc keeps original director draft", WAIT, |t| {
        !directors_page_visible(t) && addressed(t, "w1") && t.shown("draft-under-chooser")
    });

    terminal.send(b" w");
    terminal.wait_for("General selected on Desk", WAIT, |t| {
        t.shown("Project desk") && desk_selected(t, "General")
    });
    assert!(!terminal.shown("Draft held · General") && !terminal.shown("draft-under-chooser"));
    let general_y = terminal
        .screen_rows()
        .iter()
        .position(|row| row.starts_with("› General "))
        .unwrap();
    terminal.key(wheel(65, 1).as_bytes());
    assert!(desk_selected(&terminal, "General"));
    let y = general_y + 1;
    terminal.key(format!("\x1b[<0;10;{y}M\x1b[<32;11;{y}M\x1b[<0;10;{y}m").as_bytes());
    assert!(
        desk_selected(&terminal, "General"),
        "drag is not a wheel or click"
    );
    let on_desk = |t: &TuiPty, title: &str| {
        desk_selected(t, title)
            && t.shown("Project desk")
            && !t.shown("Draft held · General")
            && t.screen_rows()[0].trim_start().starts_with("w1 ▾")
    };
    terminal.send(wheel(65, y).as_bytes());
    terminal.wait_for("one report selects the first lead", WAIT, |t| {
        on_desk(t, "child-00")
    });
    let child_y = terminal
        .screen_rows()
        .iter()
        .position(|row| row.starts_with("›   child-00 "))
        .unwrap()
        + 1;
    terminal.send(format!("\x1b[<0;10;{child_y}M").as_bytes());
    terminal.send(wheel(65, y).as_bytes());
    terminal.wait_for("wheel steps during a pending press", WAIT, |t| {
        on_desk(t, "child-01")
    });
    terminal.key(format!("\x1b[<0;10;{child_y}m").as_bytes());
    assert!(
        on_desk(&terminal, "child-01"),
        "release must not open or reselect"
    );
    for i in 2..=12 {
        terminal.send(wheel(65, y).as_bytes());
        let title = format!("child-{i:02}");
        terminal.wait_for(&format!("single wheel step to {title}"), WAIT, |t| {
            on_desk(t, &title)
        });
    }
    assert!(
        !terminal.shown("  General "),
        "long list panned beyond the first row"
    );
    terminal.send(wheel(64, y).as_bytes());
    terminal.wait_for("one step back with highlight still visible", WAIT, |t| {
        on_desk(t, "child-11")
    });
    terminal.send(b"\r");
    wait_shown(&mut terminal, "child-11 / Overview");
    assert!(terminal.screen_rows()[0].trim_start().starts_with("w1 ▾"));
    terminal.send(b" pl");
    terminal.wait_for("explicit look opens the highlighted lead chat", WAIT, |t| {
        addressed(t, "child-11")
    });
    assert!(!terminal.shown("Project desk") && !terminal.shown("draft-under-chooser"));
    assert!(peer.sent().is_empty() && peer.responses().is_empty());
    quit_case(&world, &mut terminal);
}

#[test]
fn desk_wheel_moves_the_highlight_when_all_projects_fit() {
    let (world, peer, mut terminal) = adversarial_world("narrow", 28, 90);
    terminal.key(b"iheld-draft\x1b[27u");
    terminal.send(b" w");
    terminal.wait_for("short Desk list fits", WAIT, |t| {
        t.shown("Project desk") && desk_selected(t, "General") && t.shown("▸ w2 ")
    });
    let rows = terminal.screen_rows();
    let general = rows
        .iter()
        .position(|row| row.starts_with("› General "))
        .unwrap();
    let wheel = |code| format!("\x1b[<{code};10;{}M", general + 1);
    terminal.send(wheel(65).as_bytes());
    terminal.wait_for("wheel highlights only the next Desk row", WAIT, |t| {
        desk_selected(t, "solo")
            && !t.shown("Draft held · General")
            && t.screen_rows()[0].trim_start().starts_with("w1 ▾")
    });
    assert!(
        terminal.screen_rows()[general].starts_with("  General "),
        "short list didn't pan"
    );
    terminal.send(wheel(64).as_bytes());
    terminal.wait_for(
        "wheel restores first highlight without opening",
        WAIT,
        |t| {
            t.shown("Project desk")
                && desk_selected(t, "General")
                && !t.shown("Draft held · General")
        },
    );
    terminal.send(pty::ESC);
    terminal.wait_for("Esc restores the exact draft", WAIT, |t| {
        addressed(t, "w1")
            && t.screen_rows()
                .iter()
                .any(|row| row.trim_end() == "held-draft")
            && !t.shown("Project desk")
    });
    assert!(peer.sent().is_empty() && peer.responses().is_empty());
    quit_case(&world, &mut terminal);
}

#[test]
fn help_mouse_events_cannot_change_the_selected_interrupt_target() {
    let (world, peer, mut terminal) = adversarial_world("help-mouse", 28, 110);
    choose_unrooted_chat(&mut terminal, b"\x1b[B", "w2");
    terminal.key(b"?");
    wait_shown(&mut terminal, "? · Transcript");
    terminal.key(b"\x1b[<0;20;4M");
    assert!(terminal.shown("? · Transcript"));
    terminal.key(b"\x03");
    assert!(terminal.shown("? · Transcript") && peer.interrupts().is_empty());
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
        addressed(t, "w1")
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
    choose_unrooted_chat(&mut terminal, b"\x1b[B", "w2");
    terminal.wait_for("focus follows selection", Duration::from_secs(8), |t| {
        addressed(t, "w2")
            && t.current_chat_telemetry()
                .is_some_and(|row| row.contains("· thinking"))
            && peer.call_count("transcript.get") == 5
    });
    terminal.collect(Duration::from_millis(800));
    assert_eq!(peer.call_count("agents.list"), 3);
    assert_eq!(peer.call_count("requests.list"), 3);
    assert_eq!(peer.call_count("transcript.get"), 5);
    quit_case(&world, &mut terminal);
}

#[test]
fn pending_attach_keeps_pushes_flowing_and_ctrl_c_interrupts_its_wait() {
    let (world, peer, mut terminal) = adversarial_world("attach", 28, 54);
    terminal.send(b" aa");
    terminal.wait_for("attach request pending", Duration::from_secs(8), |t| {
        peer.begins().len() == 1
            && t.shown("Attach to w1: waiting for turn")
            && t.shown("Ctrl+C: interrupt w1")
    });
    peer.push_row(json!({"id":"w2","name":"w2","role":"worker","depth":0,"harness":"pi","cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"thinking","openRequests":0}));
    peer.open_request(ScriptedPeer::text_request("other-during-attach", "w2"));
    wait_shown(&mut terminal, "Inbox 1");
    assert!(terminal.shown("Attach to w1: waiting for turn") && addressed(&terminal, "w1"));
    assert_eq!(peer.call_count("agents.list"), 1);
    terminal.key(b"\x03");
    terminal.wait_for("attach interrupted", Duration::from_secs(8), |_| {
        peer.interrupts().len() == 1
    });
    assert_eq!(peer.interrupts()[0]["id"], "w1");
    terminal.wait_for("foreground command", Duration::from_secs(8), |_| {
        world.path("rt/foreground-ran").exists()
    });
    wait_shown(&mut terminal, "Pi still owns w1's writer");
    assert!(!terminal.shown("Check: attach to w1"));
    assert_eq!(peer.ends(), vec![json!({"id":"w1","leaseId":"L1"})]);
    quit_case(&world, &mut terminal);
    assert_titles(&terminal, &["demi", "", "demi", ""]);
    assert_eq!(peer.begins().len(), 1, "the chord sent one exact handoff");
    assert_eq!(peer.begins()[0]["id"], "w1");
    assert_eq!(peer.call_count("requests.respond"), 0);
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

    common::ensure_director(&mut world.client());
    world.idle("director");
    let mut terminal = TuiPty::spawn(world, 29, 144, &[]);
    terminal.wait_for("director chat bound before review", WAIT, |t| {
        chat_addressed_to(t, "director") && t.footer().contains("? keys")
    });
    choose_project_chat(&mut terminal, "review-lead");
    terminal.key(b" pe");
    wait_shown(&mut terminal, "Review for review-lead failed");
    terminal.key(b" cn");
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
    open_review_return_notice(
        &mut terminal,
        "Saved notes staged in the exact lead’s empty draft",
    );
    wait_shown(&mut terminal, "Keep this edge case.");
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
    terminal.key(b"i\r");
    wait_shown(&mut terminal, "review feedback received");
    terminal.key(pty::ESC);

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
    terminal.send(b"iexisting draft");
    terminal.wait_for("exact existing draft", WAIT, |t| {
        t.inserting("existing draft")
    });
    terminal.key(pty::ESC);
    fs::write(world.path("home/note"), "Edited note, same ID.").unwrap();
    fs::write(world.path("home/detach-again"), "").unwrap();
    open_review_return_notice(
        &mut terminal,
        "Draft unchanged; saved notes remain in tuicr",
    );
    assert!(terminal.shown("existing draft") && !terminal.shown("Edited note, same ID."));
    assert_eq!(invocations(), first_view);
    world.expect_prompt("existing draft", "draft sent");
    terminal.key(b"i\r");
    wait_shown(&mut terminal, "draft sent");
    terminal.key(pty::ESC);
    open_review_return_notice(
        &mut terminal,
        "Saved notes staged in the exact lead’s empty draft",
    );
    wait_shown(&mut terminal, "Edited note, same ID.");
    assert_eq!(invocations(), first_view);
    world.expect_prompt(
        &feedback(base, "Edited note, same ID."),
        "edited feedback received",
    );
    terminal.key(b"i\r");
    wait_shown(&mut terminal, "edited feedback received");
    terminal.key(pty::ESC);

    // A new pass starts at current trunk, not at the dispatch base.
    fs::write(world.path("home/note"), "Second pass review.").unwrap();
    open_review_return_notice(
        &mut terminal,
        "Saved notes staged in the exact lead’s empty draft",
    );
    let both = format!("{first_view}commit_id({first})..commit_id({tip})\n");
    wait_shown(&mut terminal, "Second pass review.");
    assert_eq!(invocations(), both);
    world.expect_prompt(
        &feedback(&first, "Second pass review."),
        "second feedback received",
    );
    terminal.key(b"i\r");
    wait_shown(&mut terminal, "second feedback received");
    terminal.key(pty::ESC);
    open_review_return_notice(&mut terminal, "no new notes to stage");
    assert_eq!(invocations(), both);
    assert_eq!(pi_pid(world, id, 1), pid);

    // Reopen the exact same bound file and refuse an attach race without relaunch.
    open_review_return_notice(&mut terminal, "Space p e resumes this review");
    assert_eq!(invocations().lines().count(), 3);
    fs::write(world.path("home/lose-review-on-attach"), "").unwrap();
    terminal.key(b" pe");
    wait_shown(&mut terminal, "Review viewer is no longer available");
    assert_eq!(invocations().lines().count(), 3);
    assert_eq!(recorded(), empty_head);
    world.jj(&repo, &["bookmark", "move", "main", "--to", &tip]);
    terminal.key(b" pe");
    wait_shown(&mut terminal, "No recorded unlanded");
    terminal.key(b" cn");
    wait_shown(&mut terminal, "No recorded unlanded changes");
    terminal.key(pty::ESC);
    assert_eq!(invocations().lines().count(), 3);
    quit_case(world, &mut terminal);
}

fn open_review_return_notice(terminal: &mut TuiPty, detail: &str) {
    terminal.key(b" pe");
    wait_shown(terminal, "Returned from review");
    // A return may stage text in Insert. Wait for the command boundary,
    // never infer mode from a partly painted return frame.
    terminal.key(b"\x1b[27u");
    terminal.wait_for("review draft is no longer inserting", WAIT, |t| {
        t.footer().contains("? keys") && !t.footer().contains("INSERT")
    });
    terminal.key(b" cn");
    wait_shown(terminal, "Message ·");
    wait_shown(terminal, detail);
    terminal.key(pty::ESC);
    terminal.wait_for("review notice closed", WAIT, |t| !t.shown("Message ·"));
}

#[test]
fn quitting_before_an_attach_is_dispatched_does_not_claim_a_writer_handoff() {
    let (world, peer, mut terminal) = adversarial_world("pending", 28, 110);
    terminal.key(b"ihold this send\r");
    terminal.wait_for("ordinary send observed but not acknowledged", WAIT, |t| {
        peer.sent().len() == 1 && t.shown("Sending to w1")
    });
    terminal.send(b"\x1b[27u aa");
    wait_shown(&mut terminal, "Attach to w1: queued locally");
    assert!(peer.begins().is_empty());
    terminal.key(b" q");
    wait_shown(&mut terminal, "Quit drops the unsent request.");
    terminal.key(b"\r");
    assert!(terminal.shown("Quit Demi?"), "Enter is not quit");
    wait_shown(&mut terminal, "q quit TUI");
    terminal.key(b"q");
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
fn clean_quit_is_immediate_even_when_other_work_and_requests_are_open() {
    let (world, peer, mut tui) = adversarial_world("bell", 22, 40);
    peer.push_row(json!({"id":"w2","name":"w2","role":"worker","depth":0,"harness":"pi",
        "cwd":world.runtime(),"lifecycle":{"state":"running"},"status":"thinking","openRequests":0}));
    peer.open_request(ScriptedPeer::text_request("untouched-question", "w2"));
    wait_shown(&mut tui, "Inbox 1");
    tui.send(b" q");
    assert!(tui.wait_exit(WAIT).success());
    assert!(!tui.output_contains(b"Quit Demi?"));
    assert!(peer.sent().is_empty() && peer.interrupts().is_empty());
    assert_eq!(peer.call_count("requests.respond"), 0);
    assert_eq!(peer.call_count("agents.stop"), 0);
    assert_terminal_restored(&world, &tui);
}

#[test]
fn dirty_quit_warns_and_requires_a_fresh_q_without_sending_the_draft() {
    for (height, width) in [(22, 40), (28, 54)] {
        let (world, peer, mut tui) = adversarial_world("leader", height, width);
        tui.send(b"iunsubmitted local work\x1b[27u\x1b[27u q");
        review_operation(&mut tui, "Quit Demi?", "q quit TUI");
        assert!(tui.shown("Unsaved drafts (1): w1"));
        tui.key(b"\r\x1b[113;5u\x1b[113;1:2u"); // Enter, Ctrl+q, enhanced Repeat.
        assert!(tui.shown("q quit TUI"));
        tui.key(b"unrelated text");
        wait_shown(&mut tui, "Quit disarmed");
        tui.key(b"q\r");
        assert!(tui.shown("Quit disarmed"));
        tui.send(pty::ESC);
        wait_shown(&mut tui, "unsubmitted local work");
        assert!(!tui.shown("Quit Demi?") && peer.sent().is_empty());

        // Fast distinct raw taps still work for a real warning: the event
        // loop paints the warning before processing the second q.
        tui.send(b" qq");
        assert!(tui.wait_exit(WAIT).success());
        assert!(peer.sent().is_empty());
        assert_eq!(peer.call_count("requests.respond"), 0);
        assert_terminal_restored(&world, &tui);
    }
}

#[test]
fn quit_warns_before_losing_the_exact_check_for_an_unconfirmed_project_start() {
    let (world, peer, mut tui) = adversarial_world("project-check-on-quit", 24, 70);
    tui.send(b" n");
    wait_shown(&mut tui, "Enter send");
    tui.send(b"One project opening\r");
    wait_shown(&mut tui, "Start not confirmed · no resend");
    let requests = peer.params_for("project.create");
    let operation = requests[0]["operationId"]
        .as_str()
        .expect("opaque start operation");
    assert_eq!(
        requests,
        [json!({
            "directorId":"w1", "operationId":operation, "text":"One project opening"
        })]
    );
    // This older peer has no launch-options capability. It still accepts the
    // unchanged default-only request; ambiguous status never resubmits it.
    wait_shown(&mut tui, "Enter check status");
    tui.key(b"\r");
    assert!(common::wait(|| peer.call_count("project.createStatus") == 1));
    let checks = [json!({"directorId":"w1", "operationId":operation})];
    assert_eq!(peer.params_for("project.createStatus"), checks);
    wait_shown(&mut tui, "Enter check status");

    tui.send(b" q");
    review_operation(&mut tui, "Quit Demi?", "q quit TUI");
    assert!(tui.shown("Local project start checks lost (1)."));
    tui.send(pty::ESC);
    tui.wait_for(
        "cancel retains the pending check, not a re-armed send",
        WAIT,
        |t| !t.shown("Quit Demi?") && t.shown("Enter check status") && !t.shown("Enter send"),
    );
    tui.send(b" q");
    review_operation(&mut tui, "Quit Demi?", "q quit TUI");
    tui.send(b"q");
    assert!(tui.wait_exit(WAIT).success());
    assert_eq!(peer.params_for("project.create"), requests);
    assert_eq!(peer.params_for("project.createStatus"), checks);
    assert!(peer.sent().is_empty());
    assert_terminal_restored(&world, &tui);
}

#[test]
fn retired_project_set_aside_chords_do_not_navigate_or_mutate() {
    let mut world = World::for_tui();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = common::ensure_director(&mut owner);
    let lead = world.agent_client(&root).id(
        "agents.spawn",
        json!({"role":"worker", "cwd":world.path("work"), "name":"Lead"}),
    );
    owner.idle(&lead);
    let lead_row = |t: &TuiPty| {
        t.screen_rows()
            .iter()
            .any(|row| row.trim_start_matches([' ', '›']).starts_with("Lead "))
    };
    for (height, width) in [(22, 40), (28, 54)] {
        let mut tui = TuiPty::spawn(&world, height, width, &[]);
        wait_recipient(&mut tui, "director");
        tui.send(b"iRetained General draft\x1b[27u");
        wait_shown(&mut tui, "Retained General draft");
        tui.send(b" w");
        tui.wait_for("Lead on the Desk", WAIT, |t| {
            t.shown("Project desk") && lead_row(t)
        });
        tui.send(b"j\r");
        review_operation(&mut tui, "Lead / Overview", "› Lead ");

        for suffix in *b"sf" {
            tui.send(b" p");
            wait_shown(&mut tui, "Space p · Project");
            tui.send(&[suffix]);
            let command = format!("No command for p {}", char::from(suffix));
            wait_shown(&mut tui, &command);
            assert!(!tui.shown("Desk / Set aside"));
            assert_eq!(owner.row(&lead)["lifecycle"]["state"], "running");
            tui.send(pty::ESC);
            tui.wait_for("unknown chord leaves the Overview open", WAIT, |t| {
                !t.shown("Space p · Project") && t.shown("Lead / Overview")
            });
        }

        tui.send(pty::ESC);
        tui.wait_for("Overview returns to the project list", WAIT, |t| {
            lead_row(t) && t.shown("Project desk")
        });
        tui.send(pty::ESC);
        tui.wait_for(
            "the retained draft is still addressed to General",
            WAIT,
            |t| addressed(t, "director") && t.shown("Retained General draft"),
        );
        quit_case(&world, &mut tui);
    }
}

#[test]
fn quitting_during_an_attach_wait_explains_the_retained_lease() {
    let (world, peer, mut terminal) = adversarial_world("attach-quit", 22, 40);
    terminal.send(b" aa");
    terminal.wait_for("attach starts", Duration::from_secs(8), |_| {
        !peer.begins().is_empty()
    });
    terminal.send(b" q");
    review_operation(&mut terminal, "Quit Demi?", "q quit TUI");
    terminal.send(b"q");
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
    assert!(
        row["projectAuthority"].is_null(),
        "fixture is an unrooted worker"
    );
    let workspace = PathBuf::from(row["cwd"].as_str().unwrap());
    assert!(workspace.starts_with(world.path("home/data/demi/workspaces")));
    let jj_before = world.jj(&workspace, &["status"]);
    assert!(jj_before.contains("no changes"), "{jj_before}");

    // This journey is about answering and sending, not autostart. Start the
    // director before opening the PTY so a cold writer transition doesn't
    // invalidate the first Space chord's selection snapshot.
    common::ensure_director(&mut world.client());
    world.idle("director");
    let mut tui = TuiPty::spawn_in(&world, &workspace, 28, 110);
    tui.wait_for("initial director chat and Inbox badge", WAIT, |p| {
        chat_addressed_to(p, "director") && p.shown("Inbox 1")
    });
    choose_project_chat(&mut tui, "w1");
    tui.key(b" i");
    wait_shown(&mut tui, "1 open");
    tui.send(b"\r");
    tui.wait_for("captured selection prompt", WAIT, |p| {
        p.shown("Which color?")
    });
    tui.send(b"j\r");
    tui.wait_for("answer acknowledged", WAIT, |p| {
        p.shown("Answer accepted") && !p.shown("Which color?")
    });
    world.idle("w1");
    tui.key(pty::ESC); // leave the confirmed answer receipt
    tui.wait_for("answer visible in selected transcript", WAIT, |p| {
        chat_addressed_to(p, "w1") && p.shown("thanks for choosing blue") && !p.shown("Inbox 1")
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
    common::ensure_director(&mut world.client());
    world.idle("director");
    let mut tui = TuiPty::spawn(&world, 30, columns, &[]);
    tui.wait_for("initial Inbox badge and bound director chat", WAIT, |t| {
        chat_addressed_to(t, "director") && t.shown("Inbox 1")
    });
    tui.key(b" i");
    wait_shown(&mut tui, "1 open");
    tui.send(b"\r");
    wait_shown(&mut tui, "A preview");
    tui.key(b"jj");
    wait_shown(&mut tui, "› 3. 3. Type something.");
    tui.key(b"\r");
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
    // Move away and back to distinguish a fresh selection from repeated CR.
    tui.key(b"kj");
    wait_shown(&mut tui, "› 3. 3. Type something.");
    tui.key(b"\r");
    wait_shown(&mut tui, "Type your answer:");
    assert!(!tui.shown("discard this draft"));
    tui.send(b"forest green\r");
    tui.wait_for("final answer accepted", WAIT, |t| {
        t.shown("Answer accepted") && !t.shown("Type your answer:")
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
        if chat_addressed_to(&terminal, director_name) && idle {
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
        t.inserting("") && !t.shown("Action pending")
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
    let retired_name = format!("director-retired-{}", old_id.to_ascii_lowercase());
    assert_eq!(retired["name"], retired_name);
    let child = rows.iter().find(|row| row["id"] == child_id).unwrap();
    assert_eq!(child["parentId"], new["id"]);
    assert_eq!(child["depth"], 1);
    assert!(
        world
            .ok(&["data", "transcript", &old_id])
            .contains("director reply")
    );
    terminal.wait_for("replacement director chat", WAIT, |t| {
        chat_addressed_to(t, director_name) && !t.shown("director reply")
    });
    terminal.key(&[pty::ESC, pty::ESC].concat());
    terminal.key(b" w");
    let is_retired = |row: &str| {
        let Some((label, status)) = row.trim().trim_start_matches(['›', ' ']).split_once("  ")
        else {
            return false;
        };
        if !status
            .split_whitespace()
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("stopped"))
        {
            return false;
        }
        // The Desk may preserve a differing middle segment instead of the
        // whole "director" prefix. A tag is display only; the wide chat
        // header below must still show the actual archive ID in its name.
        label == retired_name
            || label.rsplit_once(" #").is_some_and(|(short, tag)| {
                let mut rest = retired_name.as_str();
                short
                    .split_once('…')
                    .is_some_and(|(head, _)| !head.is_empty() && retired_name.starts_with(head))
                    && !tag.is_empty()
                    && short.split('…').filter(|s| !s.is_empty()).all(|s| {
                        rest.split_once(s).is_some_and(|(_, tail)| {
                            rest = tail;
                            true
                        })
                    })
            })
    };
    terminal.wait_for("one stopped director archive in the Desk", WAIT, |t| {
        t.shown("› General") && t.screen_rows().iter().filter(|r| is_retired(r)).count() == 1
    });
    terminal.key(b"jj"); // General, the reparented child, then the unrooted archive
    terminal.wait_for("archived director highlighted", WAIT, |t| {
        t.screen_rows()
            .iter()
            .any(|r| r.starts_with('›') && is_retired(r))
    });
    terminal.key(b"\r");
    terminal.wait_for("exact archived director address and history", WAIT, |t| {
        chat_addressed_to(t, &retired_name) && t.shown("director reply")
    });
    terminal.quit();
    assert_terminal_restored(&world, &terminal);
    assert_titles(&terminal, &["demi", ""]);
}

fn chat_addressed_to(tui: &TuiPty, name: &str) -> bool {
    let exact = format!("To {name}");
    tui.screen_rows()
        .get(1)
        .is_some_and(|row| row.trim_end() == exact || row.starts_with(&format!("{exact}  ")))
}

fn take_project_from_chat(world: &World, tui: &mut TuiPty, lead: &str) {
    let row = world.row(lead);
    assert_eq!(row["projectAuthority"]["handler"], "director");
    assert_eq!(row["projectAuthority"]["revision"], 0);
    tui.wait_for("addressed project chat", WAIT, |t| {
        chat_addressed_to(t, lead)
    });
    tui.key(b" p");
    tui.wait_for("project command offers Take over", WAIT, |t| {
        t.shown("Take over") && !t.shown("Hand back")
    });
    assert_eq!(world.row(lead)["projectAuthority"], row["projectAuthority"]);
    tui.key(b"h");
    tui.wait_for("same project chat after immediate takeover", WAIT, |t| {
        chat_addressed_to(t, lead) && t.shown(&format!("Took over {lead}."))
    });
    let state = world
        .client()
        .ok("project.authority", json!({"leadId":row["id"]}));
    assert_eq!(state["authority"]["leadId"], row["id"]);
    assert_eq!(state["authority"]["directorId"], row["parentId"]);
    assert_eq!(state["authority"]["revision"], 1);
    assert_eq!(state["authority"]["handler"], "owner");
}

fn directors_page_visible(tui: &TuiPty) -> bool {
    tui.shown("n New director") && !tui.screen_rows().iter().any(|row| row.starts_with("To "))
}

fn pick_director(tui: &mut TuiPty, step: &[u8], name: &str) {
    tui.key(b" g");
    tui.wait_for("Directors page opens", WAIT, directors_page_visible);
    if !step.is_empty() {
        tui.key(step);
    }
    tui.wait_for(&format!("{name} selected on Directors page"), WAIT, |t| {
        directors_page_visible(t) && desk_selected(t, name)
    });
    tui.key(b"\r");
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
    let nested_result_prompt = format!(
        "<agent-result id=\"{nested}\" name=\"Nested\" turn=\"1\" status=\"done\" prompted_by=\"owner\" prompt=\"Nested instruction\">\nNested reply\n</agent-result>"
    );
    let mut nested_result_exchange =
        common::pi_text_exchange(&nested_result_prompt, "Nested task complete");
    nested_result_exchange["expect"]["streamingBehavior"] = json!("followUp");
    world.expect_case("worker", vec![nested_result_exchange]);
    let mut terminal = TuiPty::spawn(&world, 28, cols, &[]);
    terminal.wait_for("director transcript ready", WAIT, |t| {
        chat_addressed_to(t, "director")
    });
    assert!(
        !terminal.shown("Agents") && !terminal.shown("Threads"),
        "the header must not reserve a permanent sidebar:\n{}",
        terminal.screen()
    );
    terminal.send(b"iAgenda draft");
    wait_shown(&mut terminal, "Agenda draft");

    terminal.key(&[pty::ESC, pty::ESC].concat());
    pick_director(&mut terminal, b"j", "zz-Peer");
    terminal.wait_for("peer director selected", WAIT, |t| {
        chat_addressed_to(t, "zz-Peer") && !t.shown("Agenda draft")
    });
    pick_director(&mut terminal, b"k", "director");
    terminal.wait_for("primary director restored", WAIT, |t| {
        chat_addressed_to(t, "director") && t.shown("Agenda draft")
    });

    terminal.key(b" w");
    terminal.wait_for("Project Desk", WAIT, |t| {
        t.shown("Project desk") && t.shown("› General") && t.shown("▸ Lead")
    });
    terminal.key(b"j");
    wait_shown(&mut terminal, "› ▸ Lead");
    terminal.key(b"\r");
    wait_shown(&mut terminal, "Lead / Overview");
    terminal.key(b" pl");
    terminal.wait_for("Lead selected without the director draft", WAIT, |t| {
        chat_addressed_to(t, "Lead") && !t.shown("Agenda draft") && !t.shown("/ Overview")
    });
    assert!(
        !world
            .ok(&["data", "transcript", "director"])
            .contains("Lead instruction")
    );

    take_project_from_chat(&world, &mut terminal, "Lead");
    terminal.send(b"iLead instruction\r");
    terminal.wait_for("lead-only response", WAIT, |t| {
        chat_addressed_to(t, "Lead") && t.shown("Lead reply")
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

    // The same Desk expands the exact branch to reveal its deeper recipient.
    terminal.key(b"\x1b[27u\x1b[27u w");
    terminal.wait_for("collapsed Lead branch", WAIT, |t| {
        t.shown("Project desk") && t.shown("› ▸ Lead") && !t.shown("Nested")
    });
    terminal.key(b"\x1b[C");
    terminal.wait_for("nested project row", WAIT, |t| {
        t.shown("› ▾ Lead") && t.shown("└ Nested")
    });
    terminal.key(b"j");
    terminal.wait_for("Nested highlighted", WAIT, |t| {
        t.screen_rows()
            .iter()
            .any(|r| r.starts_with('›') && r.contains("└ Nested"))
    });
    terminal.key(b"\r");
    terminal.wait_for("deep agent selected from the Desk", WAIT, |t| {
        chat_addressed_to(t, "Nested") && !t.shown("Agenda draft") && !t.shown("Project desk")
    });
    terminal.send(b"iNested instruction\r");
    terminal.wait_for("nested-only response", WAIT, |t| {
        chat_addressed_to(t, "Nested") && t.shown("Nested reply")
    });
    let nested_transcript = world.ok(&["data", "transcript", "Nested"]);
    assert!(
        nested_transcript.contains("Nested instruction")
            && nested_transcript.contains("Nested reply"),
        "{nested_transcript}"
    );
    // The child result still reaches its own lead; the lead's private summary
    // does not flow onward to the director while the owner handles the project.
    assert!(common::wait(|| {
        world
            .ok(&["data", "transcript", &lead])
            .contains("Nested task complete")
    }));
    world.idle("Lead");

    // General selects the actual director and restores its independent draft.
    terminal.key(b"\x1b[27u\x1b[27u w");
    wait_shown(&mut terminal, "› ▾ Lead");
    terminal.key(b"k");
    wait_shown(&mut terminal, "› General");
    terminal.key(b"\r");
    terminal.wait_for("General and the director draft restored", WAIT, |t| {
        chat_addressed_to(t, "director") && t.shown("Agenda draft") && !t.shown("Project desk")
    });

    pick_director(&mut terminal, b"j", "zz-Peer");
    terminal.wait_for("second root chooser selected", WAIT, |t| {
        chat_addressed_to(t, "zz-Peer") && !t.shown("Agenda draft")
    });
    pick_director(&mut terminal, b"k", "director");
    terminal.wait_for("director draft survives root switching", WAIT, |t| {
        chat_addressed_to(t, "director") && t.shown("Agenda draft")
    });
    let director_transcript = world.ok(&["data", "transcript", &director]);
    assert!(
        !director_transcript.contains("Lead reply")
            && !director_transcript.contains("Nested task complete")
    );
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
fn tui_director_chooser_opens_existing_general_and_keeps_descendant_drafts() {
    let mut world = World::for_tui();
    let repo = world.init_repo("RailRepo", "seed", "rail", true);
    world.scripted_role(
        "director",
        json!({
            "reusable": common::pi_telemetry(),
            "cases": [
                [common::pi_text_exchange("General request", "General reply")],
                [common::pi_text_exchange("Peer request", "Peer reply")],
            ],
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
        chat_addressed_to(t, "director")
    });
    tui.send(b"iGeneral request\r");
    wait_shown(&mut tui, "General reply");
    tui.send(b"General draft");
    wait_shown(&mut tui, "General draft");
    tui.key(pty::ESC);
    choose_project_chat(&mut tui, "rail-child");
    tui.send(b"iDescendant draft");
    tui.wait_for("descendant selected with an unsent draft", WAIT, |t| {
        chat_addressed_to(t, "rail-child") && t.inserting("Descendant draft")
    });

    tui.send(&[pty::ESC, b" br"].concat());
    tui.wait_for("repository boards open without a sidebar", WAIT, |t| {
        t.shown("Repository boards · pull-only") && t.shown("/RailRepo")
    });
    tui.send(pty::ESC);
    let descendant_restored = |t: &TuiPty| {
        chat_addressed_to(t, "rail-child") && t.shown("Descendant draft") && !t.shown("Peer draft")
    };
    tui.wait_for(
        "closing repository boards restores the chat and unsent draft",
        WAIT,
        descendant_restored,
    );
    // Tap the named director control in the descendant's header.
    let before = tui.output().len();
    assert!(tui.screen_rows()[0].starts_with(" director ▾"));
    tui.send(b"\x1b[<0;2;1M\x1b[<0;2;1m");
    tui.wait_for(
        "Directors page preserves the current root selection",
        WAIT,
        |t| {
            directors_page_visible(t)
                && desk_selected(t, "director")
                && !t.shown("Descendant draft")
        },
    );
    assert_eq!(count_bytes(&tui.output()[before..], b"\x1b[=15u"), 1);
    tui.key(b"\x1b[110;1:2u\x1b[13;1:2u");
    assert!(directors_page_visible(&tui) && !tui.shown("Create peer director"));
    tui.key(pty::ESC);
    tui.wait_for("cancel keeps the descendant chat", WAIT, |t| {
        !directors_page_visible(t) && descendant_restored(t)
    });
    let general_restored = |t: &TuiPty| {
        chat_addressed_to(t, "director")
            && t.screen_rows()[0].contains("General ▾")
            && t.shown("General reply")
            && t.shown("General draft")
            && !t.shown("Descendant draft")
    };
    pick_director(&mut tui, b"", "director");
    tui.wait_for(
        "Enter on the current director opens General",
        WAIT,
        general_restored,
    );
    choose_project_chat(&mut tui, "rail-child");
    tui.wait_for("reopen the lead and its draft", WAIT, descendant_restored);

    tui.key(b" g");
    tui.wait_for(
        "Directors page opens for new director",
        WAIT,
        directors_page_visible,
    );
    tui.key(b"n");
    tui.wait_for("New director opens the existing name form", WAIT, |t| {
        t.shown("Create peer director") && t.shown("Name:")
    });
    tui.send(b"z-Peer\t");
    tui.wait_for("optional workspace picker opens", WAIT, |t| {
        t.shown("Repository associations: none") && t.shown("[ ]") && t.shown("/RailRepo")
    });
    tui.send(b" ");
    wait_shown(&mut tui, "1 selected");
    tui.send(b"\r");
    tui.wait_for("new peer selected", WAIT, |t| {
        chat_addressed_to(t, "z-Peer") && !t.shown("Descendant draft")
    });
    let peer = world.idle("z-Peer");
    let mut peer_client = world.agent_client(peer["id"].as_str().unwrap());
    let boards = peer_client.ok("boards.repos", json!({}));
    assert_eq!(boards[0]["repoRoot"], json!(repo.canonicalize().unwrap()));
    tui.send(b"iPeer request\r");
    wait_shown(&mut tui, "Peer reply");
    tui.send(b"Peer draft");
    wait_shown(&mut tui, "Peer draft");

    // Switching back to a director with a previously visited descendant
    // opens that director's General, not the descendant.
    tui.key(pty::ESC);
    pick_director(&mut tui, b"k", "director");
    tui.wait_for(
        "switching roots opens primary General",
        WAIT,
        general_restored,
    );
    pick_director(&mut tui, b"j", "z-Peer");
    tui.wait_for(
        "peer chooser restores its transcript and draft",
        WAIT,
        |t| {
            chat_addressed_to(t, "z-Peer")
                && t.shown("Peer draft")
                && t.shown("Peer reply")
                && !t.shown("Descendant draft")
        },
    );
    // Click the other director's actual painted row with Desk underneath.
    tui.key(b" w");
    wait_shown(&mut tui, "Project desk");
    tui.key(b" g");
    tui.wait_for(
        "Directors page opens from Desk",
        WAIT,
        directors_page_visible,
    );
    tui.key(b"k");
    for (rows, cols) in [(22, 40), (28, 54), (24, 120)] {
        tui.resize(rows, cols);
        tui.wait_for("highlight and footer follow a live resize", WAIT, |t| {
            let grid = t.screen_rows();
            let footer = &grid[usize::from(rows - 2)];
            grid[0].starts_with(" z-Peer ▾   Directors ▾")
                && desk_selected(t, "director")
                && footer.starts_with("n New director  Enter open")
                && footer.ends_with(if cols < 48 { "Esc" } else { "Esc back" })
        });
    }
    tui.key(pty::ESC);
    tui.wait_for("back to the same Desk", WAIT, |t| {
        t.shown("Project desk") && desk_selected(t, "General")
    });
    tui.key(b" g");
    tui.wait_for("reopening highlights the current director", WAIT, |t| {
        directors_page_visible(t) && desk_selected(t, "z-Peer")
    });
    let new_y = tui
        .screen_rows()
        .iter()
        .position(|line| line.starts_with("n New director"))
        .unwrap()
        + 1;
    tui.send(format!("\x1b[<0;4;{new_y}M\x1b[<0;4;{new_y}m").as_bytes());
    wait_shown(&mut tui, "Create peer director");
    tui.key(pty::ESC);
    tui.wait_for("cancel New returns to the originating Desk", WAIT, |t| {
        t.shown("Project desk") && !t.shown("Create peer director") && desk_selected(t, "General")
    });
    tui.key(b" g");
    tui.wait_for("Directors after cancel", WAIT, directors_page_visible);
    let y = tui
        .screen_rows()
        .iter()
        .position(|line| line.starts_with("  director "))
        .unwrap()
        + 1;
    tui.send(format!("\x1b[<0;3;{y}M\x1b[<0;3;{y}m").as_bytes());
    tui.wait_for(
        "one complete row click opens the director's General",
        WAIT,
        general_restored,
    );
    choose_project_chat(&mut tui, "rail-child");
    tui.wait_for(
        "the descendant draft remains in its own chat",
        WAIT,
        descendant_restored,
    );

    tui.send(b" z");
    wait_shown(&mut tui, "No command for Space z");
    assert!(!tui.footer().contains("No command for Space z"));
    tui.key(pty::ESC); // invalid chord leaves the command menu open
    tui.wait_for(
        "command menu closes without editing draft",
        WAIT,
        descendant_restored,
    );
    tui.send(b" cn");
    wait_shown(&mut tui, "Message ·");
    tui.key(b" q");
    assert!(!tui.shown("Quit Demi?"));
    tui.send(pty::ESC);
    tui.wait_for("message closes without editing the draft", WAIT, |t| {
        !t.shown("Message ·") && descendant_restored(t)
    });
    tui.send(b" q");
    wait_shown(&mut tui, "Quit Demi?");
    tui.key(b"\x1b[113;1:2u");
    assert!(tui.shown("Quit Demi?"), "repeat must not confirm quit");
    tui.send(pty::ESC);
    tui.wait_for("quit cancels without editing the draft", WAIT, |t| {
        !t.shown("Quit Demi?") && descendant_restored(t)
    });
    quit_case(&world, &mut tui);
}

#[test]
fn clipped_notice_can_be_read_and_dismissed_without_losing_the_drafts() {
    let world = World::for_tui();
    let mut tui = TuiPty::spawn(&world, 22, 40, &[]);
    wait_shown(&mut tui, "To director");
    tui.send(b"ifirst draft\x1b[27u cs");
    wait_shown(&mut tui, "Draft stashed");
    tui.send(b"isecond draft\x1b[27u cs");
    wait_shown(&mut tui, "Warning: Both drafts kept");
    assert!(!tui.shown("empty editor"));
    tui.send(b" l");
    wait_shown(&mut tui, "Issue details · 1/1");
    assert!(tui.shown("an empty editor"));
    tui.send(b"d");
    wait_shown(&mut tui, "No unresolved reminders");
    tui.send(pty::ESC);
    wait_shown(&mut tui, "second draft");
    assert!(tui.shown("● Stashed"));
    // The same clipped banner can still be on screen after dismissal.
    tui.send(b" l");
    wait_shown(&mut tui, "No unresolved reminders");
    quit_case(&world, &mut tui);
}

#[test]
fn unavailable_model_picker_leaves_readable_issue_details() {
    let world = World::for_tui();
    let mut terminal = TuiPty::spawn(&world, 24, 120, &[]);
    terminal.wait_for("director idle", WAIT, |t| {
        addressed_to(t, "director")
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
        addressed_to(t, "director")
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
    terminal.wait_for("unconfirmed send retains draft", WAIT, |t| {
        t.shown("currently compacting") && t.inserting("preserved draft")
    });
    let draft_writes = || {
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|line| {
                line.contains("\"type\":\"prompt\"")
                    && line.contains("\"message\":\"preserved draft\"")
            })
            .count()
    };
    assert_eq!(draft_writes(), 1);
    terminal.send(b"\r");
    review_operation(&mut terminal, "Send unconfirmed", "r re-arm");
    wait_shown(&mut terminal, "preserved draft");
    assert_eq!(draft_writes(), 1, "inspection did not retry the Send");
    terminal.send(b"r");
    terminal.wait_for("re-armed, unchanged composer draft", WAIT, |t| {
        t.shown("Draft re-armed") && t.inserting("preserved draft")
    });
    assert_eq!(draft_writes(), 1, "re-arming did not retry the Send");
    terminal.send(b"\r");
    terminal.wait_for("retained draft is sent", Duration::from_secs(12), |t| {
        t.shown("draft accepted") && !t.shown("Action pending") && t.inserting("")
    });
    assert_eq!(draft_writes(), 2, "separate Enter is the only retry");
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

    let scope = json!({"models":[
        {"provider":"fake","id":"fake-1","name":"Fake Model One"},
        {"provider":"openai","id":"gpt-6-base","name":"Base"},
        {"provider":"openai","id":"gpt-6-sol","name":"Sol"}
    ],"currentModel":"fake/fake-1"});
    terminal.send(b"/model\r");
    let query = bridge.line().expect("bare model query");
    bridge.ok(
        "bridge.modelScopeReply",
        json!({"token":query["params"]["token"],"scope":scope}),
    );
    wait_shown(&mut terminal, "Type to filter");
    terminal.send(b"s");
    wait_shown(&mut terminal, "› openai/gpt-6-sol");
    terminal.key(pty::ESC);
    terminal.wait_for("model filter retained on Escape", WAIT, |t| {
        t.inserting("/model s")
    });
    terminal.send(&[pty::ESC, b"%di"].concat());

    // Send the full sequence before the bridge replies: the query must work
    // even when the keystrokes following Space beat model discovery.
    terminal.send(b"/model s");
    let query = bridge.line().expect("scoped model query");
    assert_eq!(query["method"], "bridge.modelScope");
    let token = &query["params"]["token"];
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
    wait_recipient(&mut tui, "director");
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
    tui.send(b" ad");
    review_operation(&mut tui, "Delete agent?", "Enter/k");
    wait_shown(&mut tui, "parked-delete · parked");
    tui.key(b"\r");
    wait_shown(&mut tui, "Deleted parked-delete.");
    tui.key(b"\x1b[27u");
    assert!(!world.rows().iter().any(|r| r["name"] == "parked-delete"));
    assert_eq!(world.row("director")["status"], "compacting");
    // Unrooted worker chats have no General. Return via the exact director;
    // the two visits must not retarget either /compact or the next Send.
    tui.send(b" g");
    wait_shown(&mut tui, "Directors");
    tui.send(b"\r");
    wait_recipient(&mut tui, "director");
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
        t.shown(" · idle")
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
    wait_recipient(&mut tui, "director");
    wait_shown(&mut tui, "Also queued: 1 from agents");
    assert!(!tui.shown("alt+↑ to edit your queued messages"));
    tui.send(b"i/compact\r");
    let release = gate.wait_for_peer();
    tui.wait_for("compact is active", WAIT, |t| t.shown(" · compacting"));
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

// CSI 1;<modifiers>:<event>A. Some terminals omit the initial Press.
const ALT_UP_HELD: &[u8] = b"\x1b[1;3:1A\x1b[1;3:2A\x1b[1;3:2A\x1b[1;3:3A";
const ALT_UP_REPEATS: &[u8] = b"\x1b[1;3:2A\x1b[1;3:2A";
const ALT_UP_CASES: [(&str, &str, &[u8]); 4] = [
    ("INSERT", "press then repeat", ALT_UP_HELD),
    ("NORMAL", "press then repeat", ALT_UP_HELD),
    ("INSERT", "repeat only", ALT_UP_REPEATS),
    ("NORMAL", "repeat only", ALT_UP_REPEATS),
];

fn alt_up_negative_control(tui: &mut TuiPty, mode: &str) {
    let in_mode = |t: &TuiPty| t.footer().split_whitespace().next() == Some(mode);
    tui.send(b"iLocal draft");
    if mode == "NORMAL" {
        tui.send(b"\x1b[27u");
    }
    tui.wait_for("draft in the requested mode", WAIT, |t| {
        in_mode(t)
            && t.screen_rows()
                .iter()
                .any(|r| r.trim_end() == "Local draft")
    });
    // Standalone release, extra modifier, then a real hold with Ctrl
    // released before Up. None is a fresh Alt+Up.
    tui.send(b"\x1b[1;3:3A\x1b[1;7:2A\x1b[1;7:3A\x1b[1;7:1A\x1b[1;3:2A\x1b[1;1:3A");
    // A subsequent visible edit fences the prior PTY input, not just its write.
    tui.send(if mode == "NORMAL" {
        b"\x1b[Fa!\x1b[27u"
    } else {
        b"\x1b[F!"
    });
    tui.wait_for(
        "draft stays editable after the negative controls",
        WAIT,
        |t| {
            in_mode(t)
                && t.screen_rows()
                    .iter()
                    .any(|r| r.trim_end() == "Local draft!")
        },
    );
}

fn restored_above_draft(tui: &TuiPty, text: &str) -> bool {
    tui.screen_rows().windows(3).any(|rows| {
        rows.iter()
            .map(|row| row.trim_end())
            .eq([text, "", "Local draft!"])
    })
}

#[test]
fn tui_alt_up_repeat_takes_back_running_native_steer() {
    const STEER: &str = "Owner steer still queued";
    const HINT: &str = "alt+↑ to edit your queued messages";
    for (mode, case, input) in ALT_UP_CASES {
        let mut world = World::for_tui();
        let gate = world.pi_gate("keep the director's current turn running");
        let mut turn = common::pi_text_exchange("Start a long turn", "Long turn completed");
        turn["emit"]
            .as_array_mut()
            .unwrap()
            .insert(3, json!({"wait":gate.path()}));
        world.expect_case("director", vec![
            turn,
            json!({"expect":{"type":"prompt","message":STEER,"streamingBehavior":"steer"},"emit":[
                {"record":{"type":"queue_update","steering":[STEER],"followUp":[]}},
                {"reply":{"success":true,"data":{"disposition":"queued"}}}
            ]}),
            json!({"expect":{"type":"clear_queue"},"emit":[
                {"record":{"type":"queue_update","steering":[],"followUp":[]}},
                {"reply":{"success":true,"data":{"steering":[STEER],"followUp":[]}}}
            ]}),
        ]);
        world.start_daemon(&[]);
        let mut owner = world.client();
        let director = common::ensure_director(&mut owner);
        owner.ok(
            "agents.send",
            json!({"id":director,"text":"Start a long turn"}),
        );
        let release = gate.wait_for_peer();
        owner.until(&director, "director working", |r| r["status"] == "thinking");
        owner.ok(
            "agents.send",
            json!({"id":director,"text":STEER,"mode":"steer"}),
        );
        let queued = owner.until(&director, "owner's native steering identified", |r| {
            r["queued"][0]["text"] == STEER && r["queued"][0]["origin"] == "human"
        })["queued"]
            .clone();
        assert_eq!(queued[0]["followUp"], false);

        let journal =
            || fs::read_to_string(world.agent_dir(&director).join("events.1.log")).unwrap();
        let mut tui = TuiPty::spawn(&world, 26, 100, &[]);
        wait_recipient(&mut tui, "director");
        wait_shown(&mut tui, HINT);
        alt_up_negative_control(&mut tui, mode);
        assert!(
            tui.shown(HINT) && !tui.shown("Taking back"),
            "{mode}:\n{}",
            tui.screen()
        );
        assert_eq!(owner.row(&director)["queued"], queued);
        assert!(!journal().contains("\"type\":\"clear_queue\""));

        tui.send(input);
        tui.wait_for(
            &format!("{mode} {case}: one confirmed take-back ahead of the newer draft"),
            WAIT,
            |t| {
                !t.shown(HINT)
                    && restored_above_draft(t, STEER)
                    && t.shown("1 queued message(s) returned to director's draft")
            },
        );
        assert!(owner.row(&director)["queued"].is_null());
        assert_eq!(owner.row(&director)["status"], "thinking");
        release.release();
        wait_shown(&mut tui, "Long turn completed");
        assert!(restored_above_draft(&tui, STEER));
        let journal = journal();
        assert_eq!(journal.matches("\"type\":\"clear_queue\"").count(), 1);
        assert_eq!(journal.matches("\"type\":\"prompt\"").count(), 2);
        assert!(!journal.contains("\"type\":\"abort\""));
        tui.expect_signal_exit(Signal::SIGTERM);
    }
}

#[test]
fn tui_alt_up_repeat_recovers_dormant_owner_project_input() {
    const OPENING: &str = "Review the held opening";
    const HINT: &str = "Held by Demi: 1 · Alt+↑ recover";
    for (mode, case, input) in ALT_UP_CASES {
        let mut world = World::for_tui();
        world.config("[limits]\nmax_running = 1\n");
        let gate = world.pi_gate("occupy the only worker slot");
        let mut turn = common::pi_text_exchange("Occupy the slot", "Slot released");
        turn["emit"]
            .as_array_mut()
            .unwrap()
            .insert(3, json!({"wait":gate.path()}));
        world.expect_case("worker", vec![turn]);
        world.start_daemon(&[]);
        let mut owner = world.client();
        let director = common::ensure_director(&mut owner);
        let holder = owner.spawn_named(&world.path("work"), "Occupy the slot", "Slot holder");
        let release = gate.wait_for_peer();
        let receipt = owner.ok(
            "project.create",
            json!({
                "directorId":director,"operationId":"01M9TH7A28JVDZ30P89K9R0042","text":OPENING
            }),
        );
        let lead = receipt["leadId"].as_str().unwrap();
        let name = receipt["name"].as_str().unwrap();
        assert_eq!(owner.row(lead)["lifecycle"]["state"], "queued");
        owner.ok("agents.stop", json!({"id":lead,"mode":"park"}));
        let parked = owner.row(lead);
        let batch = &parked["heldRecovery"];
        assert!(batch.is_string());
        assert_eq!(parked["held"], 1);
        assert_eq!(parked["projectAuthority"]["handler"], "owner");

        let mut tui = TuiPty::spawn(&world, 26, 100, &[]);
        wait_recipient(&mut tui, "director");
        choose_project_chat(&mut tui, name);
        wait_shown(&mut tui, HINT);
        alt_up_negative_control(&mut tui, mode);
        assert!(tui.shown(HINT), "{mode}:\n{}", tui.screen());
        assert!(!restored_above_draft(&tui, OPENING));
        assert_eq!(&owner.row(lead)["heldRecovery"], batch);

        tui.send(input);
        tui.wait_for(
            &format!("{mode} {case}: held opening recovered ahead of the newer draft"),
            WAIT,
            |t| {
                addressed_to(t, name)
                    && !t.shown(HINT)
                    && restored_above_draft(t, OPENING)
                    && t.shown("1 held message(s) returned")
            },
        );
        release.release();
        owner.idle(&holder);
        let recovered = owner.row(lead);
        assert_eq!(recovered["lifecycle"]["state"], "parked");
        assert!(recovered["held"].is_null() && recovered["heldRecovery"].is_null());
        assert_eq!(
            recovered["lastHeldRecovery"]["expectedHeldRecovery"],
            *batch
        );
        assert!(!world.agent_dir(lead).join("events.1.log").exists());
        tui.expect_signal_exit(Signal::SIGTERM);
    }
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
    wait_recipient(&mut terminal, "director");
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
    quit_case(&world, &mut terminal);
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
        addressed_to(t, "director")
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

fn addressed_to(terminal: &TuiPty, name: &str) -> bool {
    let address = format!("To {name}");
    terminal.screen_rows().iter().any(|row| {
        row.strip_prefix(&address)
            .is_some_and(|rest| rest.trim().is_empty() || rest.starts_with("  "))
    })
}

fn wait_recipient(terminal: &mut TuiPty, name: &str) {
    // Restoring the address can precede the authoritative snapshot. Wait
    // for current session telemetry before using a scope-checked command.
    terminal.wait_for(&format!("current address To {name}"), WAIT, |t| {
        addressed_to(t, name) && t.current_chat_telemetry().is_some()
    });
}

fn wait_chat_state(terminal: &mut TuiPty, name: &str, state: &str) {
    let label = format!("· {state}");
    terminal.wait_for(&format!("{name} {state}"), WAIT, |t| {
        addressed_to(t, name)
            && t.current_chat_telemetry()
                .is_some_and(|row| row.contains(&label))
    });
}

fn review_operation(terminal: &mut TuiPty, title: &str, action: &str) {
    terminal.wait_for(&format!("{title} with {action}"), WAIT, |t| {
        t.shown(title) && t.shown(action) && t.shown("Esc")
    });
}

fn choose_project_chat(terminal: &mut TuiPty, name: &str) {
    // Pick the exact painted Desk entry, independent of list order. An
    // unrooted worker opens its chat; a direct lead opens its overview first.
    let matches_row = |row: &str| {
        row.strip_prefix(['›', ' '])
            .and_then(|row| row.strip_prefix(' '))
            .map(|row| row.strip_prefix(['▸', '▾']).unwrap_or(row).trim_start())
            .and_then(|row| row.strip_prefix(name))
            .is_some_and(|after| {
                after.trim().is_empty()
                    || after.starts_with("  ")
                    || after.starts_with(" · ")
                    || after.starts_with(" ✎")
                    || after.starts_with(" ⏸")
            })
    };
    // Use the painted navigation pill for these visits, like the original
    // pointer journey. The tree journeys separately exercise Space w.
    // A leader opened across the initial snapshot boundary correctly cancels.
    let project_pill = |t: &TuiPty| {
        use unicode_width::UnicodeWidthStr;
        let rows = t.screen_rows();
        let row = rows.first()?;
        let (at, _) = row.match_indices('▾').nth(1)?;
        Some(row[..at].width() + 1)
    };
    terminal.wait_for("painted Project desk navigation pill", WAIT, |t| {
        project_pill(t).is_some()
    });
    let x = project_pill(terminal).unwrap();
    terminal.send(format!("\x1b[<0;{x};1M\x1b[<0;{x};1m").as_bytes());
    let desk_visible = |t: &TuiPty| {
        let rows = t.screen_rows();
        rows[0].contains("Project desk ▾")
            && rows
                .iter()
                .rev()
                .take(2)
                .any(|row| row.contains("Enter open") && row.trim_end().ends_with("Esc back"))
    };
    terminal.wait_for(
        &format!("Project desk row for {name} and open action"),
        WAIT,
        |t| desk_visible(t) && t.screen_rows().iter().any(|r| matches_row(r)),
    );
    // Move the keyboard selection toward that witness and wait for each
    // caret paint, even if multiple physical rows represent one entry.
    loop {
        let rows = terminal.screen_rows();
        let target = rows.iter().position(|row| matches_row(row)).unwrap();
        let selected = rows.iter().position(|row| row.starts_with('›')).unwrap();
        if selected == target {
            break;
        }
        terminal.send(if selected < target { b"j" } else { b"k" });
        terminal.wait_for("Desk selection moved", WAIT, |t| {
            t.screen_rows()
                .iter()
                .position(|row| row.starts_with('›'))
                .is_some_and(|index| index != selected)
        });
    }
    terminal.send(b"\r");
    let overview = format!("{name} / Overview");
    terminal.wait_for("chat or its exact project overview", WAIT, |t| {
        (addressed_to(t, name) && !desk_visible(t)) || t.shown(&overview)
    });
    if terminal.shown(&overview) {
        terminal.send(b" pl");
        terminal.wait_for("the lead's chat, not its overview", WAIT, |t| {
            addressed_to(t, name) && !t.shown(&overview)
        });
    }
}

#[test]
fn tui_agent_interrupt_corrects_general_then_its_still_busy_child() {
    let mut world = World::for_tui();
    for role in ["director", "worker"] {
        world.expect_case(role, vec![
            json!({"expect":{"type":"prompt","message":"wrong turn","streamingBehavior":"steer"},"emit":[
                {"reply":{"success":true,"data":{"disposition":"started"}}},
                {"record":{"type":"agent_start"}}
            ]}),
            pi_reply(json!({"type":"clear_queue"}), json!({"steering":[],"followUp":[]})),
            json!({"expect":{"type":"abort"},"emit":[
                {"record":{"type":"agent_settled","aborted":true}},
                {"reply":{"success":true}}
            ]}),
            common::pi_text_exchange("correct course", "course corrected"),
        ]);
    }
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = common::ensure_director(&mut owner);
    let child = world.agent_client(&director).id(
        "agents.spawn",
        json!({"role":"worker", "cwd":world.path("work"), "name":"Lead"}),
    );
    // The normal result push can batch both settlements or deliver them separately.
    let aborted = format!(
        "<agent-result id=\"{child}\" name=\"Lead\" turn=\"1\" status=\"aborted\">\n\n</agent-result>"
    );
    let corrected = format!(
        "<agent-result id=\"{child}\" name=\"Lead\" turn=\"2\" status=\"done\" prompted_by=\"owner\" prompt=\"correct course\">\ncourse corrected\n</agent-result>"
    );
    for result in [format!("{aborted}\n{corrected}"), aborted, corrected] {
        world.expect_case(
            "director",
            vec![pi_reply(
                json!({"type":"prompt","message":result,"streamingBehavior":"followUp"}),
                json!({"disposition":"handled"}),
            )],
        );
    }
    for id in [&director, &child] {
        owner.idle(id);
        owner.ok("agents.send", json!({"id":id,"text":"wrong turn"}));
        owner.until(id, "busy", |r| r["status"] == "thinking");
    }
    let mut tui = TuiPty::spawn(&world, 24, 120, &[]);
    for (id, name) in [(&director, "director"), (&child, "Lead")] {
        if id == &child {
            assert_eq!(owner.row(&child)["status"], "thinking");
            choose_project_chat(&mut tui, name);
        }
        wait_chat_state(&mut tui, name, "thinking");
        tui.send(b"icorrect course\x1b[27u a");
        wait_shown(&mut tui, "x  Interrupt");
        assert!(!tui.shown("Interrupt…"));
        tui.send(pty::ESC);
        wait_recipient(&mut tui, name);
        assert_eq!(owner.row(id)["status"], "thinking");
        tui.send(b" a\x1b[120;1:2u"); // Repeat alone cannot trigger the command.
        wait_shown(&mut tui, "Space a · Agent");
        tui.send(b"x"); // No Enter or review.
        tui.send(b"\x1b[120;1:2u\x1b[120;1:3u");
        owner.idle(id);
        wait_shown(&mut tui, &format!("Interrupt requested for {name}"));
        wait_chat_state(&mut tui, name, "idle");
        assert!(tui.shown("correct course"));
        tui.send(b"\r");
        wait_shown(&mut tui, "course corrected");
        owner.idle(id);
        wait_chat_state(&mut tui, name, "idle");
        tui.send(b" ax");
        wait_shown(&mut tui, "Command unavailable here");
        tui.send(pty::ESC);
        wait_recipient(&mut tui, name);
    }
    quit_case(&world, &mut tui);
}

#[test]
fn tui_parks_and_resumes_directly_but_kill_requires_consent() {
    let mut world = World::for_tui();
    world.start_with_checks();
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
    // Guarded Park now requires a confirmed post-turn native idle sample.
    let worker = world.row("w1");
    let worker_log = world
        .agent_dir(worker["id"].as_str().unwrap())
        .join("events.1.log");
    common::until(|| {
        fs::read_to_string(&worker_log).is_ok_and(|log| {
            log.find("\"type\":\"agent_settled\"")
                .is_some_and(|settled| {
                    log.rfind("\"command\":\"get_state\"")
                        .is_some_and(|reply| reply > settled)
                })
        })
    });
    let mut terminal = TuiPty::spawn(&world, 28, 140, &[]);
    wait_recipient(&mut terminal, "director");
    choose_project_chat(&mut terminal, "w1");
    terminal.send(b" a\x1b[112;1:2u"); // A reported Repeat is not a command.
    wait_shown(&mut terminal, "Space a · Agent");
    assert_eq!(world.row("w1")["lifecycle"]["state"], "running");
    terminal.send(b"p");
    wait_shown(&mut terminal, "Park w1: writer parked; session kept");
    wait_for_world(&world, "w1", "parked", Duration::from_secs(10));
    choose_project_chat(&mut terminal, "w2");
    terminal.send(b" ak");
    review_operation(&mut terminal, "Kill w2?", "Enter kill");
    terminal.key(b"y"); // The old acceptance key does not authorize Kill.
    assert!(terminal.shown("Kill w2?"));
    terminal.send(b"\x1b[27u");
    wait_recipient(&mut terminal, "w2");
    assert_eq!(world.row("w2")["lifecycle"]["state"], "running");
    terminal.send(b" ak");
    review_operation(&mut terminal, "Kill w2?", "Enter kill");
    terminal.send(b"\r");
    wait_for_world(&world, "w2", "stopped", Duration::from_secs(10));
    wait_shown(&mut terminal, "Killed w2");
    choose_project_chat(&mut terminal, "w1");
    terminal.send(b" ak");
    review_operation(&mut terminal, "Kill w1?", "Enter kill");
    terminal.send(b"\r");
    wait_for_world(&world, "w1", "stopped", Duration::from_secs(10));
    wait_shown(&mut terminal, "Killed w1");
    let id = world.row("w3")["id"].as_str().unwrap().to_owned();
    kill_pid(pi_pid(&world, &id, 1), Signal::SIGKILL);
    wait_for_world(&world, "w3", "interrupted", Duration::from_secs(10));
    let id = world.row("w4")["id"].as_str().unwrap().to_owned();
    kill_pid(pi_pid(&world, &id, 1), Signal::SIGKILL);
    wait_for_world(&world, "w4", "interrupted", Duration::from_secs(10));
    choose_project_chat(&mut terminal, "w3");
    wait_shown(&mut terminal, " · interrupted");
    terminal.send(b" ar");
    wait_for_world(&world, "w3", "running", Duration::from_secs(10));
    wait_shown(&mut terminal, "Resumed w3");
    terminal.send(b" ar");
    wait_shown(&mut terminal, "Command unavailable here");
    assert!(!terminal.shown("r resume") && !terminal.shown("Check: resume w3"));
    terminal.key(b"\x1b[27u");
    let id = world.row("w3")["id"].as_str().unwrap().to_owned();
    kill_pid(pi_pid(&world, &id, 2), Signal::SIGKILL);
    wait_for_world(&world, "w3", "interrupted", Duration::from_secs(10));
    wait_shown(&mut terminal, " · interrupted");
    terminal.send(b" R");
    wait_shown(&mut terminal, "No command for Space R");
    assert_eq!(world.row("w3")["lifecycle"]["state"], "interrupted");
    terminal.key(b"\x1b[27u");
    terminal.send(b" t");
    wait_shown(&mut terminal, "Space t · Tree");
    for action in ["r  Resume eligible", "x  Interrupt…", "c  Compact idle"] {
        assert!(terminal.shown(action), "{}", terminal.screen());
    }
    terminal.send(b"r");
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
    quit_case(&world, &mut terminal);
}

#[test]
fn resume_shortcuts_require_consent_when_an_eligible_target_has_held_input() {
    for (mode, chord, title, receipt, expected) in [
        (
            "resume-shortcut-agent",
            b" ar",
            "Resume · w1",
            "Resumed w1",
            json!({"id":"w1","repair":true}),
        ),
        (
            "resume-shortcut-branch",
            b" tr",
            "Resume tree at w1",
            "Resume tree at w1: 1 of 3 confirmed, 2 skipped",
            json!({"id":"w2","requireEligible":true}),
        ),
    ] {
        let (world, peer, mut terminal) = adversarial_world(mode, 28, 88);
        terminal.send(chord);
        review_operation(&mut terminal, title, "r resume");
        if mode == "resume-shortcut-branch" {
            assert!(terminal.shown("Anchor + descendants · 1 candidate(s), 2 skipped"));
            assert!(terminal.shown("HeldChild · 1 held"));
            assert!(
                !terminal.shown("ParkedChild"),
                "skipped input is not at risk"
            );
        } else {
            assert!(terminal.shown("Held by Demi: 1"));
        }
        terminal.key(b"\r\x1b[114;1:2u"); // Enter and Repeat do not release input.
        assert!(terminal.shown("r resume"));
        assert_eq!(peer.call_count("agents.resume"), 0);
        terminal.send(pty::ESC);
        terminal.wait_for("dismissed without sending a Resume RPC", WAIT, |t| {
            addressed(t, "w1") && !t.shown("r resume")
        });
        assert_eq!(peer.call_count("agents.resume"), 0);

        terminal.send(chord);
        review_operation(&mut terminal, title, "r resume");
        terminal.send(b"\x1b[114u\x1b[114;1:2u\x1b[114;1:3u");
        wait_shown(&mut terminal, receipt);
        quit_case(&world, &mut terminal);
        assert_eq!(peer.params_for("agents.resume"), vec![expected]);
        assert!(peer.sent().is_empty());
        assert!(peer.responses().is_empty());
    }
}

#[test]
fn tree_resume_does_not_warn_about_held_input_on_a_skipped_member() {
    let (world, peer, mut terminal) = adversarial_world("resume-shortcut-skipped", 28, 88);
    terminal.send(b" tr");
    wait_shown(
        &mut terminal,
        "Resume tree at w1: 1 of 3 confirmed, 2 skipped",
    );
    quit_case(&world, &mut terminal);
    assert_eq!(
        peer.params_for("agents.resume"),
        vec![json!({"id":"w2","requireEligible":true})]
    );
    assert!(peer.sent().is_empty());
}

#[test]
fn agent_compact_shortcut_is_immediate_guarded_and_keeps_the_draft() {
    let (world, peer, mut terminal) = adversarial_world("shortcut-compact", 22, 54);
    terminal.send(b"inot a compact instruction\x1b[27u\x1b[27u ac");
    terminal.wait_for("single Compact confirmed with draft intact", WAIT, |t| {
        t.shown("Compact w1: compaction confirmed") && t.shown("not a compact instruction")
    });
    quit_case(&world, &mut terminal);
    assert_eq!(
        peer.params_for("agents.compact"),
        vec![json!({"id":"w1","conversationGeneration":0,"requireEligible":true})]
    );
    assert!(peer.sent().is_empty());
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
    wait_recipient(&mut terminal, "director");
    choose_project_chat(&mut terminal, "Lead");
    let park_lead = |terminal: &mut TuiPty| {
        terminal.send(b" ap");
        wait_shown(terminal, "Park Lead: writer parked; session kept");
        // A receipt alone doesn't prove this TUI received the new row used
        // for Wake preselection.
        wait_shown(terminal, " · parked");
    };
    park_lead(&mut terminal);
    assert_eq!(owner.row(&lead)["lifecycle"]["state"], "parked");
    world.assert_script_exit(&lead, 1);

    let holder = owner.spawn_named(&world.path("work"), "hold capacity", "Slot holder");
    let release = gate.wait_for_peer();
    terminal.send(b" aw");
    wait_shown(&mut terminal, "Wake Lead: queued for capacity");
    assert_eq!(owner.row(&lead)["lifecycle"]["state"], "queued");
    assert_eq!(owner.row(&child)["lifecycle"]["state"], "parked");
    assert!(!world.agent_dir(&lead).join("events.2.log").exists());
    release.release();
    owner.idle(&holder);
    owner.idle(&lead);

    wait_shown(&mut terminal, " · idle");
    park_lead(&mut terminal);
    world.assert_script_exit(&lead, 2);
    // The old shifted key may not alias a new operation. Then exercise the
    // new Wake chord using the enhanced keyboard encoding for w.
    terminal.send(b" a\x1b[112;2u");
    wait_shown(&mut terminal, "No command for a p");
    assert_eq!(owner.row(&lead)["lifecycle"]["state"], "parked");
    terminal.send(b"\x1b[119u\x1b[119;1:3u"); // A single enhanced press, then release.
    wait_shown(&mut terminal, "Wake Lead: started without a prompt");
    owner.idle(&lead);
    assert_eq!(owner.row(&child)["lifecycle"]["state"], "parked");
    assert!(!world.agent_dir(&child).join("events.2.log").exists());
    wait_shown(&mut terminal, " · idle");
    park_lead(&mut terminal);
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
        wait_recipient(&mut terminal, "director");
        terminal.send(b" ba");
        wait_shown(&mut terminal, "Agent board · pull-only");
        wait_shown(&mut terminal, &format!("Parent ID: {parent}"));
        wait_shown(&mut terminal, "Shared status schema");
        wait_shown(&mut terminal, "Enter thread");
        terminal.send(b"\r");
        wait_shown(&mut terminal, "Status can be absent.");
        wait_shown(&mut terminal, "board-author");
        terminal.send(b"iDO-NOT-SEND\r");
        terminal.send(b"\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~\x1b[6~");
        wait_shown(&mut terminal, "END-OF-ROOT");
        terminal.key(b"\x1b[27u");
        wait_shown(&mut terminal, "Shared status schema");
        terminal.key(b"\x1b[27u\x1b[27u");
        terminal.send(b" q");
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

/// `space a d` offers all three workspace choices, including Delete for a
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
    wait_recipient(&mut terminal, "director");
    choose_project_chat(&mut terminal, "a1-busy");
    terminal.send(b" ad");
    wait_shown(&mut terminal, "Cannot delete a1-busy: running.");
    wait_shown(&mut terminal, "Stop this agent first.");
    assert!(!terminal.shown("Delete agent?"));
    assert_eq!(world.row("a1-busy")["lifecycle"]["state"], "running");
    choose_project_chat(&mut terminal, "a2-keep");
    terminal.send(b" ad");
    review_operation(&mut terminal, "Delete agent?", "Keep workspace");
    wait_shown(&mut terminal, "a2-keep · stopped");
    wait_shown(&mut terminal, "JJ: demi-a2-keep@");
    terminal.key(b"\r");
    for text in ["Deleted a2-keep.", "Workspace kept at"] {
        wait_shown(&mut terminal, text);
    }
    terminal.send(pty::ESC);
    terminal.wait_for("kept row removed", Duration::from_secs(15), |t| {
        !addressed_to(t, "a2-keep")
    });
    choose_project_chat(&mut terminal, "a3-forget");
    terminal.send(b" ad");
    review_operation(
        &mut terminal,
        "Delete agent?",
        "Forget workspace; keep files",
    );
    wait_shown(&mut terminal, "a3-forget · stopped");
    terminal.key(b"f");
    for text in ["Deleted a3-forget.", "Workspace forgotten; files kept at"] {
        wait_shown(&mut terminal, text);
    }
    terminal.send(pty::ESC);
    terminal.wait_for("forgotten row removed", Duration::from_secs(15), |t| {
        !addressed_to(t, "a3-forget")
    });
    choose_project_chat(&mut terminal, "a4-delete");
    terminal.send(b" ad");
    review_operation(&mut terminal, "Delete agent?", "Review file deletion");
    wait_shown(&mut terminal, "a4-delete · parked");
    terminal.key(b"D");
    review_operation(&mut terminal, "Delete files?", "Enter delete files");
    assert!(
        delete.exists() && delete_cache.exists(),
        "D alone does not delete files"
    );
    terminal.key(b"\r");
    for text in ["Deleted a4-delete.", "directory removed or already absent"] {
        wait_shown(&mut terminal, text);
    }
    terminal.send(pty::ESC);
    terminal.wait_for("deleted row removed", Duration::from_secs(15), |t| {
        !addressed_to(t, "a4-delete")
    });
    quit_case(&world, &mut terminal);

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
    wait_recipient(&mut terminal, "director");
    terminal.send(b" br");
    wait_shown(&mut terminal, "Repository boards · pull-only");
    wait_shown(&mut terminal, "No repository boards are available.");
    terminal.key(pty::ESC);
    let mut director = world.agent_client(&primary);
    let mut beta_repo_id = None;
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
        if cwd == &beta {
            beta_repo_id = Some(repo["repoId"].as_str().unwrap().to_owned());
        }
        let receipt = director.ok("boards.repoPost", json!({"repoId":repo["repoId"], "clientKey":"root-note",
            "draft":{"kind":"root","topic":"contract","title":title,"body":"Repository root note"}}));
        director.ok("boards.repoPost", json!({"repoId":repo["repoId"], "clientKey":"reply-note",
            "draft":{"kind":"reply","threadId":receipt["threadId"],"body":"Repository reply note"}}));
    }
    director.ok("boards.post", json!({"parentId":primary,"clientKey":"agent-note",
        "draft":{"kind":"root","topic":"contract","title":"Agent-only handoff","body":"Private tree"}}));
    terminal.send(b" ba");
    wait_shown(&mut terminal, "Agent board · pull-only");
    wait_shown(&mut terminal, &format!("Parent ID: {primary}"));
    wait_shown(&mut terminal, "Agent-only handoff");
    assert!(!terminal.shown("Repository boards"));
    terminal.key(pty::ESC);
    terminal.send(b" br");
    terminal.wait_for("both repository paths", WAIT, |t| {
        t.shown("/Alpha") && t.shown("/Beta")
    });
    wait_shown(&mut terminal, "Enter repo");
    terminal.send(b"j\r");
    wait_shown(&mut terminal, "Repository board · pull-only");
    wait_shown(
        &mut terminal,
        &format!("Repo ID: {}", beta_repo_id.unwrap()),
    );
    wait_shown(&mut terminal, "Beta roadmap");
    assert!(!terminal.shown("Agent-only handoff"));
    wait_shown(&mut terminal, "Enter thread");
    terminal.send(b"\r");
    wait_shown(&mut terminal, "Repository root note");
    wait_shown(&mut terminal, "Repository reply note");
    terminal.send(b"\x1b[27u\x1b[27u\x1b[27u gn");
    wait_shown(&mut terminal, "Create peer director");
    terminal.send(b"Plain\r");
    terminal.wait_for("plain director created", WAIT, |_| {
        world.rows().iter().any(|r| r["name"] == "Plain")
    });
    let plain = world.row("Plain");
    let plain_id = plain["id"].as_str().unwrap();
    assert_eq!(
        world.agent_client(plain_id).ok("boards.repos", json!({})),
        json!([])
    );

    terminal.send(b"\x1b[27u gn");
    wait_shown(&mut terminal, "Create peer director");
    terminal.send(b"Tester\t");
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
        addressed_to(t, "director") && !addressed_to(t, "0-old-peer")
    });
    terminal.send(b"primary request\r");
    terminal.wait_for("primary prompt and reply", WAIT, |t| {
        t.shown("primary reply")
    });
    world.idle("director");
    terminal.send(b"Primary draft");
    terminal.wait_for("primary-only draft", WAIT, |t| t.shown("Primary draft"));

    // The launch is a separate named root; it must not use director.new or stop the primary.
    terminal.send(b"\x1b[27u gn");
    terminal.wait_for("peer name dialog", WAIT, |t| {
        t.shown("Create peer director") && t.shown("Name:")
    });
    terminal.send(b"Peer\r");
    terminal.wait_for("named peer appears", WAIT, |t| {
        addressed_to(t, "Peer") && world.rows().iter().any(|row| row["name"] == "Peer")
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
    terminal.send(b"i");
    wait_shown(&mut terminal, "Enter send");
    terminal.send(b"Peer request\r");
    terminal.wait_for("peer prompt and reply", WAIT, |t| t.shown("peer reply"));
    world.idle("Peer");

    // The Directors page switches real roots without a tree or rail.
    terminal.send(b"\x1b[27u\x1b[27u g");
    wait_shown(&mut terminal, "Directors");
    terminal.send(b"j\r");
    terminal.wait_for("primary thread and its saved draft", WAIT, |t| {
        addressed_to(t, "director") && t.shown("primary reply") && t.shown("Primary draft")
    });
    terminal.send(b" g");
    wait_shown(&mut terminal, "Directors");
    terminal.send(b"k\r");
    terminal.wait_for("peer transcript restored", WAIT, |t| {
        addressed_to(t, "Peer") && t.shown("peer reply") && !t.shown("Primary draft")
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
    terminal.send(b"\x1b[27u gn");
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
    const KILL: &str = "Kill w1?";
    const WAITING: &str = "Waiting for the current command.";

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
                {"reply":{"success":true,"data":{"levels":["minimal","hot","xhigh","high"]}}}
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
    wait_recipient(&mut terminal, "director");
    choose_project_chat(&mut terminal, "w1");
    wait_shown(&mut terminal, TRANSCRIPT);
    // The turn invalidates the launch's idle sample. Let the periodic probe
    // reach the worker before asking for models so these reads cannot race.
    idle_probe.release();
    terminal.send(b"i/thinking");
    wait_shown(&mut terminal, "Show or switch the thinking level");
    terminal.send(b" ");
    let loaded = levels.wait_for_peer();
    terminal.send(b"h\r");
    wait_shown(&mut terminal, "press Enter again after loading; draft kept");
    loaded.release();
    terminal.wait_for("the read finished without running the draft", WAIT, |t| {
        t.shown("/thinking h") && t.shown("Search: h") && t.shown("› hot")
    });
    terminal.send(b"i");
    wait_shown(&mut terminal, "Search: hi");
    wait_shown(&mut terminal, "› high");
    assert!(
        !fs::read_to_string(&worker_log)
            .unwrap()
            .contains("set_thinking_level")
    );
    terminal.key(b"\r");
    let configured = configure.wait_for_peer();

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
    terminal.send(b" ak");
    wait_shown(&mut terminal, KILL);

    // This press must not consume the confirmation or be replayed when the
    // preceding explicit configure completes.
    review_operation(&mut terminal, KILL, WAITING);
    assert!(!terminal.shown("Enter kill"), "{}", terminal.screen());
    terminal.key(b"\r");
    assert!(
        terminal.shown(KILL) && terminal.shown(WAITING),
        "busy Enter closed Kill:\n{}",
        terminal.screen()
    );
    click(&mut terminal, WAITING);
    assert!(terminal.shown(KILL) && terminal.shown("Esc Cancel"));
    assert_eq!(world.row("w1")["lifecycle"]["state"], "running");

    configured.release();
    review_operation(&mut terminal, KILL, "Enter kill");
    assert!(!terminal.shown(WAITING));
    let ready = world.row("w1");
    assert_eq!(ready["thinking"], "high");
    assert_eq!(
        ready["lifecycle"]["state"], "running",
        "busy input replayed: {ready}"
    );
    terminal.key(b"\r");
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
    assert!(!log.contains("\"message\":\"/thinking"), "{log}");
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
    terminal.send(b" tp");
    wait_shown(
        &mut terminal,
        "Park tree at w1: 0 of 3 parked, 2 skipped, 1 not attempted",
    );
    terminal.key(b" cn"); // Read the decision in the receipt, not a second prompt.
    wait_shown(&mut terminal, "directors never park");
    wait_shown(&mut terminal, "w3 · skipped at selection: parked");
    terminal.key(pty::ESC);
    terminal.send(b" tw");
    wait_shown(
        &mut terminal,
        "Wake tree at w1: 0 of 3 started, 2 skipped, 1 not attempted",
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
    wait_recipient(&mut terminal, "director");
    terminal.send(b"iroot draft\x1b[27u\x1b[27u t");
    terminal.wait_for("distinct Park and Wake routes", WAIT, |t| {
        t.shown("p  Park idle") && t.shown("w  Wake parked")
    });
    terminal.send(b"\x1b[112;2u"); // Legacy Shift+p no longer starts a batch.
    wait_shown(&mut terminal, "No command for t p");
    assert_eq!(owner.row(&lead)["lifecycle"]["state"], "running");
    terminal.send(b"\x1b[112u"); // Enhanced keyboard protocol for the new Park key.
    wait_shown(
        &mut terminal,
        "Park tree at director: 2 of 5 parked, 3 skipped",
    );
    terminal.key(b" cn"); // Open the notice with the individual skip reasons.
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
    // The other director's parked worker must also be excluded from Wake.
    owner.ok("agents.stop", json!({"id":outside,"mode":"park"}));

    terminal.send(b" tw");
    wait_shown(
        &mut terminal,
        "Wake tree at director: 0 of 5 started, 2 skipped, 3 queued for capacity",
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
    review_operation(&mut terminal, "Lead / Overview", "› Lead ");
    terminal.send(b" pl");
    wait_recipient(&mut terminal, "Lead");
    terminal.send(b"iLead draft\x1b[27u\x1b[27u tp");
    wait_shown(&mut terminal, "Park tree at Lead: 3 of 4 parked, 1 skipped");
    terminal.send(b" tw");
    wait_shown(
        &mut terminal,
        "Wake tree at Lead: 3 of 4 started, 1 skipped",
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
    wait_recipient(&mut terminal, "director");
    // Open Lead's overview without expanding the branch or visiting Deep.
    terminal.send(b" w");
    wait_shown(&mut terminal, "▸ Lead");
    assert!(!terminal.shown("Deep"));
    terminal.send(b"j\r");
    review_operation(&mut terminal, "Lead / Overview", "› Lead ");
    terminal.send(b" pl");
    wait_recipient(&mut terminal, "Lead");
    terminal.send(b"iLead draft\x1b[27u\x1b[27u");
    wait_shown(&mut terminal, "Lead draft");
    terminal.send(b" tc");
    let first = compact.wait_for_peer();
    let second = compact.wait_for_peer(); // Both native calls are in flight before either receipt.

    terminal.send(b" g");
    wait_shown(&mut terminal, "zz-Peer");
    terminal.send(b"j\r");
    wait_recipient(&mut terminal, "zz-Peer");
    terminal.send(b"iunrelated turn\r");
    wait_shown(&mut terminal, "unrelated reply");
    terminal.send(b"\x1b[27u\x1b[27u g");
    wait_shown(&mut terminal, "Directors");
    terminal.send(b"k\r");
    wait_recipient(&mut terminal, "director");
    choose_project_chat(&mut terminal, "Lead");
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
    let relay = world.pi_gate("Branch handled Deep's routed question");
    let mut routed = receive(demi_protocol::envelope::format_requests(&[question]));
    routed["emit"]
        .as_array_mut()
        .unwrap()
        .push(json!({"wait":relay.path()}));
    world.expect_case("worker", vec![routed]);
    world.expect_case("worker", vec![receive(format!(
        "<agent-result id=\"{deep}\" name=\"Deep\" turn=\"1\" status=\"aborted\">\n\n</agent-result>"
    ))]);
    owner.ok("agents.send", json!({"id":deep,"text":"open native input"}));
    owner.until(&deep, "native input", |r| r["openRequests"] == 1);
    owner.ok(
        "agents.send",
        json!({"id":deep,"text":"queued only for Deep","mode":"follow_up"}),
    );
    wait_shown(&mut terminal, "Inbox 1");
    // The question count can paint before the routed delivery wakes Branch.
    // Parked and idle are both skips, but a changed reason invalidates the
    // plan. Confirm idle on the daemon; Desk also reports Deep's blocker.
    relay.release();
    owner.idle(&branch);
    terminal.send(b" w");
    wait_shown(&mut terminal, "Project desk");
    terminal.send(b"\x1b[C");
    terminal.wait_for("Desk shows Deep's request in Branch's subtree", WAIT, |t| {
        t.screen_rows().iter().any(|row| {
            row.trim_start().starts_with("└ Branch ") && row.trim_end().ends_with("Worker blocked")
        }) && t
            .screen_rows()
            .iter()
            .any(|row| row.trim_start().starts_with("└ Deep ") && row.trim_end().ends_with("Inbox"))
    });
    terminal.send(b"\x1b[D");
    wait_shown(&mut terminal, "▸ Lead");
    terminal.send(pty::ESC);
    terminal.wait_for("Desk closes back to Lead's unchanged draft", WAIT, |t| {
        !t.shown("Project desk") && addressed_to(t, "Lead") && t.shown("Lead draft")
    });
    terminal.send(b" tx");
    review_operation(&mut terminal, "Interrupt tree at Lead", "Enter interrupt");
    wait_shown(&mut terminal, "1 candidate(s), 2 skipped");
    wait_shown(&mut terminal, "Skip: Branch · no observed active work");
    terminal.key(b"\x1b[27u");
    wait_recipient(&mut terminal, "Lead");
    assert_eq!(owner.row(&deep)["openRequests"], 1);
    terminal.send(b" tx");
    review_operation(&mut terminal, "Interrupt tree at Lead", "Enter interrupt");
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
    terminal.send(b"\x1b[C");
    wait_shown(&mut terminal, "└ Deep");
    terminal.send(b"jj\r");
    wait_recipient(&mut terminal, "Deep");
    wait_shown(&mut terminal, "queued only for Deep");
    quit_case(&world, &mut terminal);
    assert_titles(&terminal, &["demi", ""]);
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
    wait_recipient(&mut tui, "director");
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
        addressed_to(t, "parked-story") && !t.shown("Sending to director")
    });
    // The CLI-dispatched parked worker is unrooted. Use Directors to return
    // to the original chat rather than looking for General in its Projects.
    tui.send(b"\x1b[27u g");
    tui.wait_for("director choice", WAIT, |t| {
        directors_page_visible(t) && desk_selected(t, "director")
    });
    tui.send(b"\r");
    tui.wait_for("original chat preserves the newer draft", WAIT, |t| {
        addressed_to(t, "director")
            && t.shown("original reply")
            && t.shown("original prompt + new revision")
    });
    assert_eq!(prompt_count(), 1, "Demi must not repeat the Send");
    quit_case(&world, &mut tui);
}
