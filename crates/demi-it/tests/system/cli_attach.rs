//! CLI and TUI attach handoff against the real daemon with scripted RPC and zmx fixtures.
//! The fake foreground zmx exits immediately to model Ctrl-\\ detaching while
//! leaving its session (and the single-writer lease) alive.

use crate::{common, pty};
use common::{BIN, WAIT, World, wait, wait_for_child_exit, wait_for_interval};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use pty::TuiPty;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn gated_exchange(input: &str, output: &str, gate: &std::path::Path) -> Value {
    let mut exchange = common::pi_text_exchange(input, output);
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(1, json!({"wait":gate}));
    exchange
}

const PI_WRAPPER: &str = r#"#!/bin/sh
root=${0%/*}
n=0
if [ -r "$root/pi-launch-count" ]; then IFS= read -r n < "$root/pi-launch-count"; fi
n=$((n + 1))
printf '%s\0' "$@" > "$root/pi-argv-$n"
printf '%s\n' "$n" > "$root/pi-launch-count"
if [ "$1" = "--mode" ] && [ "$2" = "rpc" ]; then
  exec "$DEMI_TEST_BIN" scripted-pi "$@"
fi
: > "$HOME/attached-$DEMI_AGENT_ID"
while [ ! -e "$HOME/finish-$DEMI_AGENT_ID" ]; do sleep 0.02; done
exit "${DEMI_TEST_TUI_EXIT:-0}"
"#;

impl World {
    fn for_cli_attach() -> Self {
        let mut world = Self::sandbox();
        fs::create_dir(world.path("work/agent-cwd")).unwrap();
        fs::write(world.path("pi-wrapper.sh"), PI_WRAPPER).unwrap();
        fs::set_permissions(
            world.path("pi-wrapper.sh"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        fs::write(world.path("zmx.py"), ZMX).unwrap();
        fs::write(world.path("jj.toml"), "").unwrap();
        world.extra_env.extend([
            ("DEMI_TEST_BIN".into(), BIN.into()),
            (
                "DEMI_PI_COMMAND".into(),
                json!([world.path("pi-wrapper.sh")]).to_string(),
            ),
            // Spaces/metacharacters must reach zmx as argv, not a shell string.
            (
                "DEMI_ZMX_COMMAND".into(),
                json!([
                    "python3",
                    world.path("zmx.py"),
                    "prefix with spaces",
                    "$(not-a-shell-expansion)"
                ])
                .to_string(),
            ),
            (
                "ZMX_SESSION".into(),
                "ambient-session-must-be-removed".into(),
            ),
            (
                "ZMX_DIR".into(),
                "ambient-zmx-dir-must-be-overridden".into(),
            ),
            ("DEMI_ATTACH_INHERITED".into(), "keep-this-env".into()),
        ]);
        world
    }

    fn idle_polled(&self, name: &str) {
        // This suite also tolerates a row not yet visible, polling every 40 ms.
        let mut last = Value::Null;
        assert!(
            wait_for_interval(WAIT, Duration::from_millis(40), || {
                last = self
                    .rows()
                    .into_iter()
                    .find(|row| row["name"] == name)
                    .unwrap_or(Value::Null);
                last["lifecycle"]["state"] == "running" && last["status"] == "idle"
            }),
            "{name} never became idle: {last}"
        );
    }

    fn host_calls(&self) -> Vec<Value> {
        let path = self.path("home/host-calls.jsonl");
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn pi_argv(&self) -> Vec<Vec<String>> {
        let count = fs::read_to_string(self.path("pi-launch-count"))
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(0);
        (1..=count)
            .map(|n| {
                let bytes = fs::read(self.path(&format!("pi-argv-{n}"))).unwrap();
                let mut args: Vec<_> = bytes.split(|b| *b == 0).collect();
                if args.last().is_some_and(|arg| arg.is_empty()) {
                    args.pop();
                }
                args.into_iter()
                    .map(|part| String::from_utf8(part.to_vec()).unwrap())
                    .collect()
            })
            .collect()
    }

    fn wait_for_pi_launches(&self, count: usize) -> Vec<Vec<String>> {
        let deadline = Instant::now() + WAIT;
        loop {
            let launches = self.pi_argv();
            if launches.len() >= count {
                return launches;
            }
            assert!(
                Instant::now() < deadline,
                "Pi launch argv log is incomplete: {launches:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn tui_attach(&self, expected_calls: usize, rejoin: bool) {
        let worker = self.row("w1");
        let id = worker["id"].as_str().unwrap();
        let mut owner = self.client();
        let previous = owner.ok("attach.status", json!({"id":id}));
        assert_eq!(previous["state"] == "attached", rejoin);
        let mut terminal = TuiPty::spawn(self, 28, 120, &[]);
        open_worker_chat(&mut terminal, "w1", b"j");
        assert_eq!(self.host_calls().len(), expected_calls - 1);
        // Model a fast terminal chord in one write: the two a presses are
        // the submenu and action, not a third press into a native session.
        terminal.send(b" aa");
        const ENTER_ALT: &[u8] = b"\x1b[?1049h";
        const LEAVE_ALT: &[u8] = b"\x1b[?1049l";
        terminal.wait_for("zmx client detached and lease retained", WAIT, |t| {
            let calls = self.host_calls();
            let last_enter = t
                .output()
                .windows(ENTER_ALT.len())
                .rposition(|w| w == ENTER_ALT);
            let last_leave = t
                .output()
                .windows(LEAVE_ALT.len())
                .rposition(|w| w == LEAVE_ALT);
            calls.len() == expected_calls
                && last_leave.is_some()
                && last_enter > last_leave
                && t.shown("Pi still owns w1's writer")
                && t.shown("Rejoin with Space a a")
        });
        let calls = self.host_calls();
        let lease = owner.ok("attach.status", json!({"id":id}));
        assert_eq!(lease["state"], "attached");
        assert!(lease["leaseId"].is_string());
        assert_eq!(lease["zmxSession"], calls[expected_calls - 1]["argv"][3]);
        if rejoin {
            assert_eq!(
                lease["leaseId"], previous["leaseId"],
                "rejoin replaced the writer lease"
            );
        }
        // A clean detach is known to retain the writer; it isn't a Check
        // reminder. The exact zmx session is proved by attach.status above.
        terminal.send(b" l");
        terminal.wait_for("clean detach did not add a local issue", WAIT, |t| {
            t.shown("Issue details · 0 open")
        });
        terminal.send(pty::ESC);
        terminal.wait_for("back in the exact worker's chat", WAIT, |t| {
            t.shown("To w1  ") && !t.shown("Issue details")
        });
        let before_quit = terminal.output().len();
        // A retained native writer is not local work at risk. No extra q.
        terminal.send(b" q");
        assert!(terminal.wait_exit(WAIT).success());
        assert!(
            terminal.output()[before_quit..]
                .windows(LEAVE_ALT.len())
                .any(|w| w == LEAVE_ALT),
            "quit did not restore the normal screen after returning from attach"
        );
        assert_eq!(self.host_calls().len(), expected_calls);
        let after_quit = owner.ok("attach.status", json!({"id":id}));
        assert_eq!(after_quit["state"], "attached");
        assert_eq!(after_quit["leaseId"], lease["leaseId"]);
    }
}

fn open_worker_chat(terminal: &mut TuiPty, name: &str, moves: &[u8]) {
    terminal.wait_for("director General with current idle telemetry", WAIT, |t| {
        t.shown("General")
            && t.shown("To director  ")
            && t.screen_rows()
                .iter()
                .any(|row| row.starts_with("ctx ") && row.contains("· idle"))
    });
    let desk_row = |t: &TuiPty, marker: char| {
        let prefix = format!("{marker} {name}");
        t.screen_rows().iter().any(|row| {
            row.strip_prefix(&prefix)
                .is_some_and(|after| after.starts_with("  ") || after.starts_with(" ⏸"))
        })
    };
    terminal.send(b" ");
    terminal.wait_for("leader advertises Project Desk", WAIT, |t| {
        t.shown("Space · Leader") && t.shown("w  Project desk")
    });
    terminal.send(b"w");
    terminal.wait_for("worker in Project Desk", WAIT, |t| {
        t.shown("Project desk") && desk_row(t, ' ')
    });
    terminal.send(moves);
    terminal.wait_for("exact unrooted Desk row selected", WAIT, |t| {
        desk_row(t, '›')
    });
    terminal.send(b"\r");
    terminal.wait_for("worker chat addressed", WAIT, |t| {
        t.shown(&format!("To {name}  "))
    });
}

#[test]
fn cli_detach_reattach_and_tui_share_the_same_fenced_handoff() {
    let world = World::for_cli_attach();
    let cwd = world.path("work/agent-cwd");
    world.expect_prompt("initial task", "ready");
    world.expect_case(
        "worker",
        vec![
            json!({
                "expect":{"type":"clear_queue"},
                "emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]
            }),
            json!({"expect":{"type":"abort"},"emit":[{"reply":{"success":true}}]}),
        ],
    );
    world.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"get_entries"},
            "emit":[{"reply":{"success":true,"data":{"entries":[],"leafId":null}}}]
        })],
    );
    world.ok(&[
        "agent",
        "dispatch",
        "--cwd",
        cwd.to_str().unwrap(),
        "--thinking",
        "high",
        "--model",
        "provider/dispatch-model",
        "--tools",
        "+codemode,-write",
        "initial task",
    ]);
    world.idle_polled("w1");
    let w1_id = world.row("w1")["id"].as_str().unwrap().to_owned();
    let launches = world.wait_for_pi_launches(1);
    fn option<'a>(args: &'a [String], flag: &str) -> &'a str {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
            .unwrap_or_else(|| panic!("missing {flag} in {args:?}"))
    }
    assert_eq!(option(&launches[0], "--model"), "provider/dispatch-model");
    assert_eq!(option(&launches[0], "--thinking"), "high");
    assert_eq!(option(&launches[0], "--tools"), "+codemode,-write");
    // Pi discovers the owner's APPEND_SYSTEM.md itself.
    assert!(
        !launches[0]
            .iter()
            .any(|arg| arg == "--append-system-prompt")
    );

    let first = world.ok(&["repair", "attach", "--id", &w1_id, "--force"]);
    assert!(first.contains("lease retained"), "{first}");
    assert!(
        first.contains(&format!("`demi repair attach --id {w1_id}`")),
        "{first}"
    );
    let launches = world.wait_for_pi_launches(2);
    assert_eq!(option(&launches[1], "--model"), "provider/dispatch-model");
    assert_eq!(option(&launches[1], "--thinking"), "high");
    assert_eq!(option(&launches[1], "--tools"), "+codemode,-write");
    assert!(
        !launches[1]
            .iter()
            .any(|arg| arg == "--append-system-prompt")
    );
    let denied = world.demi(&["message", "send", "w1", "must-not-write"]);
    assert!(!denied.status.success());
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("attach lease owns the session"),
        "{}",
        String::from_utf8_lossy(&denied.stderr)
    );

    let second = world.ok(&["repair", "attach", "--id", &w1_id]);
    assert!(second.contains("lease retained"), "{second}");
    let calls = world.host_calls();
    assert_eq!(calls.len(), 2, "each CLI attach runs one foreground client");
    assert_eq!(calls[0]["argv"], calls[1]["argv"]);
    assert_eq!(calls[0]["argv"][2], "attach");
    assert_eq!(calls[0]["argv"][0], "prefix with spaces");
    assert_eq!(calls[0]["argv"][1], "$(not-a-shell-expansion)");
    assert_eq!(calls[0]["cwd"], json!(cwd.canonicalize().unwrap()));
    assert_eq!(calls[0]["zmxDir"], json!(world.runtime().join("zmx")));
    assert_eq!(calls[0]["hadZmxSession"], false);
    assert_eq!(calls[0]["inherited"], "keep-this-env");

    // Space a a in the TUI reaches HostAction::Attach while the
    // terminal is suspended. Its zmx call must match the CLI's argv/env/cwd
    // and session.
    world.tui_attach(3, true);
    let calls = world.host_calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2]["argv"], calls[0]["argv"]);
    assert_eq!(calls[2]["cwd"], calls[0]["cwd"]);
    assert_eq!(calls[2]["zmxDir"], calls[0]["zmxDir"]);
    assert_eq!(calls[2]["hadZmxSession"], false);
    assert_eq!(calls[2]["inherited"], "keep-this-env");

    // The escape hatch refuses while the interactive Pi holds the session.
    let refused = world.demi(&["repair", "attach", "--id", &w1_id, "--release"]);
    assert!(!refused.status.success());
    assert!(
        ["lock", "is live"]
            .iter()
            .any(|text| String::from_utf8_lossy(&refused.stderr).contains(text)),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    // Quitting Pi returns the agent at once; no "lease retained".
    fs::write(world.path("home/quit-pi"), "").unwrap();
    let quit = world.ok(&["repair", "attach", "--id", &w1_id]);
    assert!(!quit.contains("lease retained"), "{quit}");
    assert!(
        quit.contains("lease returned to Demi") || quit.contains("back under Demi"),
        "{quit}"
    );
    world.idle_polled("w1");
    let none = world.demi(&["repair", "attach", "--id", &w1_id, "--release"]);
    assert!(
        String::from_utf8_lossy(&none.stderr).contains("no active attach lease"),
        "{}",
        String::from_utf8_lossy(&none.stderr)
    );
}

#[test]
fn parked_worker_attaches_directly_from_operations_and_exact_cli() {
    let world = World::for_cli_attach();
    let cwd = world.path("work/agent-cwd");
    world.expect_prompt("original task", "original result");
    world.ok(&[
        "agent",
        "dispatch",
        "--cwd",
        cwd.to_str().unwrap(),
        "original task",
    ]);
    world.idle_polled("w1");
    let id = world.row("w1")["id"].as_str().unwrap().to_owned();
    world.check_script_exit("w1");
    assert_eq!(world.row("w1")["lifecycle"]["state"], "parked");

    // After parking, any task replay, Resume prompt or other headless command
    // apart from return hydration is unexpected on the strict peer.
    world.scripted(json!({"reusable":common::pi_telemetry(), "cases":[[{
        "expect":{"type":"get_entries"},
        "emit":[{"reply":{"success":true,"data":{"entries":[],"leafId":null}}}]
    }]]}));
    let mut client = world.client();
    fn session(args: &[String]) -> &str {
        &args
            .windows(2)
            .find(|pair| pair[0] == "--session")
            .expect("Pi needs the exact session path")[1]
    }
    let original_session = session(&world.pi_argv()[0]).to_owned();
    let worker_launches = || {
        // The first TUI also starts the primary director in its own session.
        world
            .pi_argv()
            .into_iter()
            .filter(|args| session(args) == original_session)
            .collect::<Vec<_>>()
    };
    let mut check_lease = |interactive: usize, host_call: usize| {
        wait_for_file(&world.path(&format!("home/attached-{id}")));
        let launches = worker_launches();
        assert_eq!(launches.len(), interactive + 1, "no intermediate RPC wake");
        assert!(!launches[interactive].iter().any(|arg| arg == "--mode"));
        let lease = client.ok("attach.status", json!({"id":id}));
        assert_eq!(lease["state"], "attached");
        assert!(lease["leaseId"].is_string());
        assert_eq!(world.row("w1")["lifecycle"]["state"], "attached");
        let calls = world.host_calls();
        assert_eq!(calls[host_call]["argv"][3], lease["zmxSession"]);
        assert_eq!(calls[host_call]["cwd"], json!(cwd.canonicalize().unwrap()));
        assert_eq!(calls[host_call]["hadZmxSession"], false);
        lease["leaseId"].clone()
    };

    world.tui_attach(1, false);
    let tui_lease = check_lease(1, 0);
    let finish = world.path(&format!("home/finish-{id}"));
    fs::write(&finish, "").unwrap();
    world.idle_polled("w1");
    world.ok(&["agent", "stop", "w1"]);
    world.assert_script_exit(&id, 2);
    assert_eq!(world.row("w1")["lifecycle"]["state"], "parked");
    // Arm a new fixture generation, rather than observing the old writer's
    // marker when the CLI attaches to this newly parked session.
    fs::remove_file(finish).unwrap();
    fs::remove_file(world.path(&format!("home/attached-{id}"))).unwrap();

    let cli = world.ok(&["repair", "attach", "--id", &id]);
    assert!(cli.contains("lease retained"), "{cli}");
    let cli_lease = check_lease(3, 1);
    assert_ne!(tui_lease, cli_lease);
    fs::write(world.path("home/quit-pi"), "").unwrap();
    let returned = world.ok(&["repair", "attach", "--id", &id]);
    assert!(
        returned.contains("lease returned to Demi") || returned.contains("back under Demi"),
        "{returned}"
    );
    world.idle_polled("w1");
    assert!(wait(
        || client.ok("attach.status", json!({"id":id}))["state"] == "completed"
    ));
    world.ok(&["agent", "stop", "w1"]);
    world.assert_script_exit(&id, 3);
    let launches = worker_launches();
    assert_eq!(launches.len(), 5);
    for index in [0, 2, 4] {
        assert_eq!(&launches[index][..2], ["--mode", "rpc"]);
    }
}

#[test]
fn attach_refuses_a_never_launched_parked_worker_without_touching_its_inputs() {
    let world = World::for_cli_attach();
    world.config("[limits]\nmax_running = 1\n");
    let gate = world.pi_gate("hold initial capacity");
    world.expect_case(
        "worker",
        vec![gated_exchange("hold slot", "done", gate.path())],
    );
    world.ok(&["agent", "dispatch", "hold slot"]);
    let release = gate.wait_for_peer();
    world.ok(&["agent", "dispatch", "unstarted task"]);
    let row = world.row("w2");
    let id = row["id"].as_str().unwrap();
    assert_eq!(row["lifecycle"]["state"], "queued");
    assert_eq!(
        world
            .client()
            .ok("agents.send", json!({"id":id,"text":"held input"})),
        "queued"
    );
    world.ok(&["agent", "stop", "w2"]);
    release.release();
    world.idle_polled("w1"); // Capacity is no longer the reason for refusal.
    assert_eq!(world.row("w2")["lifecycle"]["state"], "parked");
    let cli = world.demi(&["repair", "attach", "--id", id]);
    assert!(!cli.status.success());
    assert!(String::from_utf8_lossy(&cli.stderr).contains("w2 has never launched"));

    let mut terminal = TuiPty::spawn(&world, 28, 120, &[]);
    open_worker_chat(&mut terminal, "w2", b"jj");
    terminal.send(b" aa");
    terminal.wait_for("attach refusal", WAIT, |t| {
        t.shown("Attach to w2 failed") && !t.shown("Check: attach to w2")
    });
    terminal.send(b" l");
    terminal.wait_for("definite refusal reason", WAIT, |t| {
        t.shown("Issue details")
            && t.shown("w2 has never launched")
            && !t.shown("handback not confirmed")
    });
    terminal.quit();

    assert!(world.host_calls().is_empty());
    let mut client = world.client();
    assert!(client.ok("attach.status", json!({"id":id})).is_null());
    assert!(!world.agent_dir(id).join("events.1.log").exists());
    assert_eq!(world.row("w2")["lifecycle"]["state"], "parked");
    assert_eq!(world.row("w2")["held"], 1);

    // Only an explicit Send runs the original dispatch, still followed by the
    // held input and this new text. Neither attach attempted any of the three.
    for input in ["unstarted task", "held input", "explicit new input"] {
        world.expect_prompt(input, "handled");
    }
    client.ok("agents.send", json!({"id":id,"text":"explicit new input"}));
    let mut user_texts = || {
        client.ok("transcript.get", json!({"id":id}))["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| &entry["update"])
            .filter(|update| update["sessionUpdate"] == "user_message_chunk")
            .map(|update| update["content"]["text"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert!(wait(|| user_texts().len() == 3));
    assert_eq!(
        user_texts(),
        ["unstarted task", "held input", "explicit new input"]
    );
    world.idle_polled("w2");
    world.check_script_exit("w2");
}

#[test]
fn director_exclude_tools_reach_only_the_director_on_launch_and_attach() {
    let world = World::for_cli_attach();
    world.config("[director]\nname = 'Demi'\nexclude_tools = ['subagent', 'other_tool']\n");
    let cwd = world.path("work/agent-cwd");
    world.expect_prompt("worker task", "ready");
    world.ok(&[
        "agent",
        "dispatch",
        "--cwd",
        cwd.to_str().unwrap(),
        "worker task",
    ]);
    world.idle_polled("w1");
    world.ok(&["agent", "director", "recreate"]);
    world.idle_polled("Demi");
    let launches = world.wait_for_pi_launches(2);
    let exclude = |args: &[String]| {
        args.windows(2)
            .find(|pair| pair[0] == "--exclude-tools")
            .map(|pair| pair[1].clone())
    };
    let worker = launches.iter().find(|args| exclude(args).is_none());
    assert!(
        worker.is_some(),
        "the worker launches without exclusions: {launches:?}"
    );
    let director: Vec<_> = launches.iter().filter_map(|args| exclude(args)).collect();
    assert_eq!(director, ["subagent,other_tool"], "{launches:?}");

    // The interactive (attached) director launch excludes them too.
    let director_id = world.row("Demi")["id"].as_str().unwrap().to_owned();
    let attached = world.ok(&["repair", "attach", "--id", &director_id]);
    assert!(attached.contains("lease retained"), "{attached}");
    let launches = world.wait_for_pi_launches(3);
    assert_eq!(
        exclude(&launches[2]).as_deref(),
        Some("subagent,other_tool")
    );
}

#[test]
fn replacing_an_attached_director_is_refused_without_creating_a_second() {
    let world = World::for_cli_attach();
    world.ok(&["agent", "director", "recreate"]);
    world.idle_polled("director");
    let director_id = world.row("director")["id"].as_str().unwrap().to_owned();
    let attached = world.ok(&["repair", "attach", "--id", &director_id]);
    assert!(attached.contains("lease retained"), "{attached}");
    assert_eq!(world.rows()[0]["lifecycle"]["state"], "attached");

    let refused = world.demi(&["agent", "director", "recreate"]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("active attach lease"),
        "{}\n{}",
        String::from_utf8_lossy(&refused.stderr),
        fs::read_to_string(world.path("home/state/demi/demid.log")).unwrap_or_default()
    );
    let rows = world.rows();
    assert_eq!(rows.len(), 1, "refusal leaves no duplicate director");
    assert_eq!(rows[0]["role"], "director");
    assert_eq!(rows[0]["lifecycle"]["state"], "attached");
}

fn attach_exec(world: &World, agent: &Path) -> Command {
    let mut command = world.cmd(BIN);
    command
        .arg("attach-exec")
        .arg("--lock")
        .arg(agent.join("shim.lock"))
        .arg("--exit")
        .arg(agent.join("attach.lease123.exit"))
        .arg("--authority")
        .arg(agent.join("attach.lease123.authority"))
        .arg("--");
    command
}

#[test]
fn attach_exec_keeps_the_tty_foreground_and_receipts_terminal_sigint() {
    let world = World::for_cli_attach();
    let agent = world.path("home/agent");
    fs::create_dir(&agent).unwrap();
    fs::write(agent.join("attach.lease123.authority"), b"armed\n").unwrap();
    let child = world.path("interactive.py");
    fs::write(&child, r#"
import os, signal, time
assert all(os.isatty(fd) for fd in (0, 1, 2)), 'terminal stdio must be inherited'
assert os.tcgetpgrp(0) == os.getpgrp() == os.getppid(), 'child must stay in the helper foreground group'
assert signal.getsignal(signal.SIGINT) is signal.default_int_handler, 'ignored SIGINT leaked'
assert signal.getsignal(signal.SIGQUIT) == signal.SIG_DFL
assert signal.getsignal(signal.SIGHUP) == signal.SIG_DFL
signal.signal(signal.SIGINT, signal.SIG_DFL)
print('TTY READY', flush=True)
while True: time.sleep(1)
"#).unwrap();
    let driver = r#"
import json, os, pathlib, pty, select, signal, sys, time
agent = pathlib.Path(os.environ['HOME'])/'agent'
receipt = agent/'attach.lease123.exit'
pid, fd = pty.fork()
if pid == 0:
    # The helper must reset the child's signals even when its launcher ignored them.
    for sig in (signal.SIGINT, signal.SIGQUIT, signal.SIGHUP): signal.signal(sig, signal.SIG_IGN)
    binary = os.environ['DEMI_BIN']
    os.execve(binary, [binary, 'attach-exec', '--lock', str(agent/'shim.lock'), '--exit', str(receipt),
        '--authority', str(agent/'attach.lease123.authority'),
        '--', sys.executable, os.environ['INTERACTIVE']], os.environ.copy())
buf, reaped = bytearray(), False
try:
    deadline = time.monotonic() + 10
    while b'TTY READY' not in buf and time.monotonic() < deadline:
        if select.select([fd], [], [], .05)[0]:
            try: buf.extend(os.read(fd, 65536))
            except OSError: break
    assert b'TTY READY' in buf, bytes(buf)
    os.write(fd, b'\x03') # terminal ISIG sends SIGINT to the entire foreground group
    while time.monotonic() < deadline:
        got, status = os.waitpid(pid, os.WNOHANG)
        if got:
            reaped = True
            assert os.waitstatus_to_exitcode(status) == 130, status
            break
        time.sleep(.01)
    assert reaped, 'helper did not survive SIGINT to write the receipt'
    assert json.loads(receipt.read_text()) == {'code': None, 'signal': 'SIGINT'}
    assert not pathlib.Path(str(receipt)+'.tmp').exists()
finally:
    if not reaped:
        try: os.killpg(pid, signal.SIGKILL)
        except ProcessLookupError: pass
        os.waitpid(pid, 0)
    os.close(fd)
"#;
    let output = world
        .cmd("python3")
        .args(["-c", driver])
        .env("DEMI_BIN", BIN)
        .env("INTERACTIVE", child)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(agent.join("writer.attach-lease123.proof")).unwrap(),
        "attach-lease123 reaped\n"
    );
    let duplicate = attach_exec(&world, &agent).arg("true").output().unwrap();
    assert_eq!(duplicate.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already resolved"));
    assert_eq!(
        fs::read_to_string(agent.join("attach.lease123.exit")).unwrap(),
        "{\"code\":null,\"signal\":\"SIGINT\"}\n"
    );
}

#[test]
fn attach_exec_requires_exact_armed_generation_authority() {
    let world = World::for_cli_attach();
    let agent = world.path("home/authority-agent");
    fs::create_dir(&agent).unwrap();
    let exit = agent.join("attach.lease123.exit");
    let authority = agent.join("attach.lease123.authority");
    let invoke = || attach_exec(&world, &agent).arg("true").output().unwrap();

    fs::write(&authority, b"armed").unwrap();
    let refused = invoke();
    assert_eq!(refused.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("not authorized"));
    assert!(!exit.exists());
    assert!(!agent.join("writer.may-start").exists());

    fs::write(&authority, b"armed\n").unwrap();
    let allowed = invoke();
    assert!(
        allowed.status.success(),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert_eq!(
        fs::read_to_string(exit).unwrap(),
        "{\"code\":0,\"signal\":null}\n"
    );
}

#[test]
fn attach_exec_crash_without_generation_proof_refuses_replacement_and_leaves_child_alone() {
    let world = World::for_cli_attach();
    let agent = world.path("home/guarded-agent");
    fs::create_dir(&agent).unwrap();
    fs::write(agent.join("attach.lease123.authority"), b"armed\n").unwrap();
    let child_pid = agent.join("child.pid");
    let mut helper = attach_exec(&world, &agent)
        .args(["sh", "-c", r#"printf '%s\n' "$$" > "$0"; exec sleep 60"#])
        .arg(&child_pid)
        .spawn()
        .unwrap();
    let mut pid = None;
    let started = wait(|| {
        pid = fs::read_to_string(&child_pid)
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok());
        pid.is_some()
    });
    helper.kill().unwrap();
    helper.wait().unwrap();
    assert!(started, "attach child never started");
    let pid = Pid::from_raw(pid.unwrap());

    let replacement = attach_exec(&world, &agent).arg("true").output().unwrap();
    let alive = kill(pid, None).is_ok();
    if alive {
        kill(pid, Signal::SIGKILL).unwrap();
        wait_for_child_exit(pid.as_raw());
    }
    assert_eq!(replacement.status.code(), Some(125));
    assert!(
        String::from_utf8_lossy(&replacement.stderr).contains("unresolved writer fence"),
        "{}",
        String::from_utf8_lossy(&replacement.stderr)
    );
    assert!(!agent.join("attach.lease123.exit").exists());
    assert!(!agent.join("writer.attach-lease123.proof").exists());
    assert!(alive, "refusing replacement must not kill the old child");
}

#[test]
fn cli_notifies_attach_end_after_the_foreground_command_fails() {
    let world = World::socket_only();
    let home = world.path("home");
    let runtime = world.path("runtime");
    let cwd = world.path("agent cwd");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&runtime).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    let listener = UnixListener::bind(runtime.join("demid.sock")).unwrap();
    let expected_cwd = cwd.clone();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        let mut calls = Vec::new();
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let request: Value = serde_json::from_str(&line).unwrap();
            calls.push(request.clone());
            let result = match request["method"].as_str().unwrap() {
                "hello" => {
                    json!({"daemonVersion": "fixture", "protocolVersion": demi_protocol::PROTOCOL_VERSION})
                }
                "agents.list" => json!([{
                    "id":"01ARZ3NDEKTSV4RRFFQ69G5FAV",
                    "name":"w1",
                    "role":"worker",
                    "depth":0,
                    "harness":"pi",
                    "cwd":expected_cwd,
                    "lifecycle":{"state":"running"},
                    "status":"idle",
                    "openRequests":0
                }]),
                "attach.begin" => json!({
                    "leaseId":"lease-after-command-failure",
                    "argv":["python3","-c",concat!(
                        "import json,os,pathlib,sys; ",
                        "pathlib.Path('command-result.json').write_text(json.dumps({",
                        "'argv':sys.argv,'cwd':os.getcwd(),",
                        "'configured':os.getenv('ATTACH_VALUE'),",
                        "'inherited':os.getenv('CARRY'),",
                        "'zmxDir':os.getenv('ZMX_DIR'),",
                        "'hasZmxSession':'ZMX_SESSION' in os.environ})); ",
                        "sys.exit(7)"
                    )],
                    "cwd":expected_cwd,
                    "env":{"ATTACH_VALUE":"from-attach-result","ZMX_DIR":"configured-zmx"},
                    "unsetEnv":["ZMX_SESSION"],
                    "zmxSession":"demi-w1-lease-after-command-failure"
                }),
                "attach.end" => json!({
                    "leaseId":"lease-after-command-failure",
                    "state":"attached",
                    "zmxSession":"demi-w1-lease-after-command-failure",
                    "startedAt":1
                }),
                method => panic!("unexpected RPC {method}"),
            };
            writeln!(
                writer,
                "{}",
                json!({
                    "jsonrpc":"2.0",
                    "id":request["id"],
                    "result":result
                })
            )
            .unwrap();
            if request["method"] == "attach.end" {
                return calls;
            }
        }
    });

    let result_file = cwd.join("command-result.json");
    let output = world
        .cmd(BIN)
        .args([
            "repair",
            "attach",
            "--id",
            "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            "--force",
        ])
        .env("HOME", &home)
        .env("DEMI_RUNTIME_DIR", &runtime)
        .env("CARRY", "inherited-value")
        .env("ZMX_SESSION", "must-be-unset")
        .output()
        .unwrap();
    assert!(!output.status.success(), "foreground process exits 7");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("exited with exit status: 7"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("lease retained"));
    let executed: Value = serde_json::from_slice(&fs::read(result_file).unwrap()).unwrap();
    assert_eq!(executed["cwd"], json!(cwd.canonicalize().unwrap()));
    assert_eq!(executed["configured"], "from-attach-result");
    assert_eq!(executed["inherited"], "inherited-value");
    assert_eq!(executed["zmxDir"], "configured-zmx");
    assert_eq!(executed["hasZmxSession"], false);

    let calls = server.join().unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|c| c["method"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["hello", "agents.list", "attach.begin", "attach.end"]
    );
    assert_eq!(calls[2]["params"]["force"], true);
    assert_eq!(calls[3]["params"]["leaseId"], "lease-after-command-failure");
}

#[test]
fn ctrl_c_on_a_waiting_cli_attach_cancels_the_pending_handoff() {
    let world = World::for_cli_attach();
    let gate = world.pi_gate("cancel-wait");
    world.expect_case(
        "worker",
        vec![gated_exchange("slow task", "a b c d e f g h", gate.path())],
    );
    world.ok(&["agent", "dispatch", "slow task"]);
    let id = world.rows()[0]["id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + WAIT;
    while world.rows()[0]["status"] != "thinking" {
        assert!(Instant::now() < deadline, "w1 never started thinking");
        std::thread::sleep(Duration::from_millis(40));
    }

    let mut waiting = world
        .cmd(BIN)
        .args(["repair", "attach", "--id", &id])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The CLI says at once why it is waiting and how to get out.
    let mut stderr = BufReader::new(waiting.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    assert!(
        line.contains("waiting for w1's turn to finish")
            && line.contains("Ctrl+C to cancel")
            && line.contains("--force"),
        "{line}"
    );
    // Once its begin is in, a second attach names the CLI command that
    // cancels the first.
    wait_releasing(&world);
    let again = world.demi(&["repair", "attach", "--id", &id]);
    let again = String::from_utf8_lossy(&again.stderr);
    assert!(
        again.contains("already waiting")
            && again.contains(&format!("`demi repair attach --id {id} --release`")),
        "{again}"
    );
    // That attach does not wait, so it does not say it does.
    assert!(!again.contains("before attaching"), "{again}");

    kill(Pid::from_raw(waiting.id() as i32), Signal::SIGINT).unwrap();
    let status = waiting.wait().unwrap();
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stderr, &mut rest).unwrap();
    assert!(!status.success());
    assert!(
        rest.contains("attach cancelled; w1 is running under Demi"),
        "{rest}"
    );

    // The turn finishes under Demi; no zmx session or client ever starts.
    gate.release();
    world.idle_polled("w1");
    assert!(world.host_calls().is_empty());
    assert_eq!(
        fs::read_dir(world.runtime().join("zmx"))
            .map(|d| d.count())
            .unwrap_or(0),
        0
    );
    world.expect_prompt("still mine", "still mine reply");
    world.ok(&["message", "send", "w1", "still mine"]);
    world.idle_polled("w1");
    assert!(
        world
            .ok(&["data", "transcript", "w1"])
            .contains("still mine")
    );
}

#[test]
fn hangup_during_the_wait_cancels_the_pending_handoff() {
    let world = World::for_cli_attach();
    let gate = world.pi_gate("hangup-wait");
    world.expect_case(
        "worker",
        vec![gated_exchange("hangup task", "a b c d e f", gate.path())],
    );
    world.ok(&["agent", "dispatch", "hangup task"]);
    let id = world.rows()[0]["id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + WAIT;
    while world.rows()[0]["status"] != "thinking" {
        assert!(Instant::now() < deadline, "w1 never started thinking");
        std::thread::sleep(Duration::from_millis(40));
    }
    let waiting = world
        .cmd(BIN)
        .args(["repair", "attach", "--id", &id])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The owner closes the window once the attach is pending.
    wait_releasing(&world);
    kill(Pid::from_raw(waiting.id() as i32), Signal::SIGHUP).unwrap();
    let out = waiting.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("attach cancelled; w1 is running under Demi"),
        "{stderr}"
    );
    gate.release();
    world.idle_polled("w1");
    assert!(world.host_calls().is_empty());
}

/// Waits, without competing for the lease, until `w1`'s attach is pending.
fn wait_releasing(world: &World) {
    let id = world.rows()[0]["id"].clone();
    assert!(
        wait_for_interval(WAIT, Duration::from_millis(10), || {
            world.client().ok("attach.status", json!({"id":id}))["state"] == "releasing"
        }),
        "the attach never began"
    );
}

fn wait_for_file(path: &std::path::Path) {
    assert!(
        wait_for_interval(WAIT, Duration::from_millis(10), || path.exists()),
        "{} never appeared",
        path.display()
    );
}

#[test]
fn ctrl_c_too_late_to_cancel_attaches_instead_of_hiding_pi() {
    let world = World::for_cli_attach();
    world.expect_prompt("ready task", "ready");
    world.ok(&["agent", "dispatch", "ready task"]);
    world.idle_polled("w1");
    let id = world.rows()[0]["id"].as_str().unwrap().to_owned();
    // The fixture advertises the session but withholds create completion. The
    // lease is already attached, so Ctrl+C is too late to cancel its handoff.
    fs::write(world.path("home/zmx-slow-create"), "").unwrap();
    let attach = world
        .cmd(BIN)
        .args(["repair", "attach", "--id", &id])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_file(&world.path("home/zmx-create-started"));
    wait_for_file(&world.path(&format!("home/state/demi/agents/{id}/exit.1.json")));
    kill(Pid::from_raw(attach.id() as i32), Signal::SIGINT).unwrap();
    // Give the CLI's signal loop time to issue its cancel probe while create
    // is still blocked in zmx; releasing immediately can race attach.begin's reply.
    std::thread::sleep(Duration::from_millis(100));
    fs::write(world.path("home/zmx-create-release"), "").unwrap();
    let out = attach.wait_with_output().unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(
        stderr.contains("too late to cancel; attaching now"),
        "{stderr}"
    );
    // The owner was attached: the client ran and attach.end reported.
    assert_eq!(world.host_calls().len(), 1);
    assert!(stdout.contains("lease retained"), "{stdout}");
}

#[test]
fn ctrl_c_before_the_zmx_client_takes_the_terminal_still_ends_the_attach() {
    let world = World::for_cli_attach();
    world.expect_prompt("ready task", "ready");
    world.ok(&["agent", "dispatch", "ready task"]);
    world.idle_polled("w1");
    let id = world.rows()[0]["id"].as_str().unwrap().to_owned();
    fs::write(world.path("home/zmx-slow-client"), "").unwrap();
    let attach = {
        use std::os::unix::process::CommandExt;
        world
            .cmd(BIN)
            .args(["repair", "attach", "--id", &id])
            .process_group(0)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    wait_for_file(&world.path("home/client-started"));
    // A terminal Ctrl+C reaches the whole foreground group.
    nix::sys::signal::killpg(Pid::from_raw(attach.id() as i32), Signal::SIGINT).unwrap();
    let out = attach.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    // The client died, but the CLI survived to call attach.end and say how
    // to reconnect.
    assert!(!out.status.success());
    assert!(
        stdout.contains("lease retained") && stdout.contains("to reconnect"),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const ZMX: &str = r#"
import sys,os,json,pathlib,subprocess,time
home=pathlib.Path(os.environ['HOME'])
assert 'ZMX_SESSION' not in os.environ
if sys.argv[1]=='__watch':
    name=sys.argv[2]; root=pathlib.Path(os.environ['ZMX_DIR']); child=subprocess.Popen(sys.argv[3:])
    (root/(name+'.json')).write_text(json.dumps({'name':name,'pid':os.getpid(),'child':child.pid}))
    child.wait(); (root/(name+'.json')).unlink(missing_ok=True); sys.exit(child.returncode)
assert sys.argv[1:3]==['prefix with spaces','$(not-a-shell-expansion)'], sys.argv
args=sys.argv[3:]
root=pathlib.Path(os.environ['ZMX_DIR']); root.mkdir(parents=True,exist_ok=True)
assert root.name=='zmx'
if args[0]=='list':
    for p in root.glob('*.json'):
        r=json.loads(p.read_text()); print('name='+r['name']+' pid='+str(r['pid'])+' clients=0')
elif args[0]=='attach' and '--labels' in args:
    assert args[2].startswith('demi_agent=')
    db=__import__('sqlite3').connect(home/'state/demi/demi.db')
    payload=json.loads(db.execute('SELECT payload FROM attach_leases ORDER BY rowid DESC LIMIT 1').fetchone()[0])
    assert payload['status']['state']=='attached', 'lease intent must exist before zmx create'
    db.close()
    name=args[3]
    if (home/'zmx-slow-create').exists():
        (root/(name+'.json')).write_text(json.dumps({'name':name,'pid':0}))
        (home/'zmx-create-started').touch()
        while not (home/'zmx-create-release').exists(): time.sleep(.01)
    subprocess.Popen([sys.executable,__file__,'__watch',name]+args[4:],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
    for _ in range(500):
        if (root/(name+'.json')).exists(): break
        time.sleep(.01)
    else: sys.exit(5)
elif args[0]=='attach':
    if (home/'zmx-slow-client').exists():
        (home/'client-started').touch(); time.sleep(3)
    with open(home/'host-calls.jsonl','a') as f:
        f.write(json.dumps({'argv':sys.argv[1:],'cwd':os.getcwd(),'zmxDir':os.environ.get('ZMX_DIR'),
            'hadZmxSession':'ZMX_SESSION' in os.environ,'inherited':os.environ.get('DEMI_ATTACH_INHERITED')})+'\n')
    if (home/'quit-pi').exists():
        # The owner quits Pi: the session ends before the client returns.
        name=args[1]; (home/('finish-'+name.split('-')[1])).touch()
        while (root/(name+'.json')).exists(): time.sleep(.025)
    sys.exit(0) # Ctrl-\\: client returns, zmx session stays alive
else: sys.exit(2)
"#;
