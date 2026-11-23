//! The `demi` CLI end to end (M1 ticket 08): the first command starts the
//! daemon, then dispatch, ls, send, show, inbox/answer, stop/resume and
//! daemon restart, all under a temporary HOME with the fake Pi.

use std::fs;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
mod common;
use common::{BIN, WAIT, World, fake, harness_pid, process_alive, wait};

impl World {
    fn daemon_log(&self) -> String {
        fs::read_to_string(self.path("home/state/demi/demid.log")).unwrap_or_default()
    }
}

#[test]
fn bridge_install_failure_fails_the_agent_with_a_useful_reason() {
    let w = World::sandbox();
    fs::write(w.path("home/data"), "not a directory").unwrap();
    w.ok(&["dispatch", "bridge install must fail"]);
    w.until("w1", "failed", |r| r["lifecycle"]["state"] == "failed");
    let listing = w.ok(&["ls"]);
    assert!(
        listing.contains("demi bridge: create directory"),
        "{listing}"
    );
    assert!(listing.contains("Not a directory"), "{listing}");
}

#[test]
fn a_pi_extension_startup_exit_keeps_the_diagnostic_in_interrupted_reason() {
    let w = World::sandbox();
    let diagnostic = "Error loading extension /private/bridge/index.ts: simulated startup failure";
    let mut command = w.cmd(BIN);
    let output = command
        .env("DEMI_FAKE_STARTUP_ERROR", diagnostic)
        .args(["dispatch", "bridge startup diagnostic"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "dispatch: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    w.until("w1", "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    let listing = w.ok(&["ls"]);
    assert!(listing.contains("w1 interrupted: exit code 1"), "{listing}");
    assert!(listing.contains(diagnostic), "{listing}");
}

#[test]
fn the_first_command_starts_the_daemon_then_dispatch_send_show() {
    let w = World::sandbox();
    assert!(w.ok(&["daemon", "status"]).contains("not running"));
    let out = w.ok(&["dispatch", "hello", "there"]);
    assert!(out.starts_with("w1  "), "{out}");
    w.idle("w1");
    assert_eq!(w.row("w1")["cwd"], json!(w.path("work")));

    assert_eq!(w.ok(&["send", "w1", "again"]), "w1: sent\n");
    let end = Instant::now() + WAIT;
    let mut show = String::new();
    while Instant::now() < end && !show.contains("ok: again") {
        show = w.ok(&["show", "w1"]);
        std::thread::sleep(Duration::from_millis(50));
    }
    for want in ["> hello there", "ok: hello there", "> again", "ok: again"] {
        assert!(show.contains(want), "{want} in:\n{show}");
    }
    let ls = w.ok(&["ls"]);
    assert!(ls.lines().nth(1).unwrap().starts_with("w1 "), "{ls}");
    assert!(w.ok(&["daemon", "status"]).contains("1 agents (1 running)"));

    let bad = w.demi(&["send", "nobody", "x"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("no agent named nobody"));
}

#[test]
fn dispatch_accepts_launch_options_and_parsed_mcp_but_rejects_mixed_tools() {
    let w = World::sandbox();

    let invalid = w.demi(&["dispatch", "--tools", "read,+edit", "invalid"]);
    let error = String::from_utf8_lossy(&invalid.stderr);
    assert!(!invalid.status.success());
    assert!(error.contains("cannot mix a plain allowlist"), "{error}");
    assert!(w.rows().is_empty(), "invalid tools do not create an agent");

    w.ok(&[
        "dispatch",
        "--thinking",
        "high",
        "--mcp",
        "linear,github",
        "task",
    ]);
    w.idle("w1");
    let row = w.row("w1");
    assert_eq!(row["lifecycle"]["state"], "running");
    let id = row["id"].as_str().unwrap();
    let manifest: Value = serde_json::from_slice(
        &fs::read(w.path(&format!("home/state/demi/agents/{id}/launch.1.json"))).unwrap(),
    )
    .unwrap();
    let argv = manifest["argv"].as_array().unwrap();
    assert!(argv.windows(2).any(|pair| pair == ["--thinking", "high"]));
    assert!(
        argv.windows(2)
            .any(|pair| pair == ["--mcp", "linear,github"])
    );

    w.ok(&["stop", "w1"]);
    w.ok(&["resume", "w1"]);
    w.idle("w1");
    let resumed: Value = serde_json::from_slice(
        &fs::read(w.path(&format!("home/state/demi/agents/{id}/launch.2.json"))).unwrap(),
    )
    .unwrap();
    assert!(
        resumed["argv"]
            .as_array()
            .unwrap()
            .windows(2)
            .any(|pair| pair == ["--mcp", "linear,github"])
    );

    w.ok(&["dispatch", "--mcp", "none", "no servers"]);
    w.idle("w2");
    let none: Value = serde_json::from_slice(
        &fs::read(w.path(&format!(
            "home/state/demi/agents/{}/launch.1.json",
            w.row("w2")["id"].as_str().unwrap()
        )))
        .unwrap(),
    )
    .unwrap();
    assert!(
        none["argv"]
            .as_array()
            .unwrap()
            .windows(2)
            .any(|pair| pair == ["--mcp", ""])
    );

    w.ok(&["dispatch", "--mcp", "inherit", "normal inherit"]);
    w.idle("w3");
    let inherit_id = w.row("w3")["id"].as_str().unwrap().to_owned();
    let inherit: Value = serde_json::from_slice(
        &fs::read(w.path(&format!(
            "home/state/demi/agents/{inherit_id}/launch.1.json"
        )))
        .unwrap(),
    )
    .unwrap();
    let inherit_argv = inherit["argv"].as_array().unwrap();
    assert!(!inherit_argv.iter().any(|arg| arg == "--mcp"));
    assert!(
        inherit["env"]
            .as_array()
            .unwrap()
            .iter()
            .any(|key| key == "PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT")
    );
}

#[test]
fn concurrent_first_commands_start_one_daemon() {
    let w = World::sandbox();
    let kids: Vec<_> = (0..6)
        .map(|_| {
            w.cmd(BIN)
                .arg("ls")
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut k in kids {
        assert!(k.wait().unwrap().success());
    }
    let log = w.daemon_log();
    assert_eq!(log.matches("demid: ready").count(), 1, "{log}");
    assert!(!log.contains("already running"), "{log}");
}

#[test]
fn inbox_answer_park_and_relaunch() {
    let w = World::sandbox();
    let ask = json!({"method": "select", "title": "Pick a colour", "options": ["red", "blue"]});
    let task = fake(
        json!({"tools": [{"name": "ask_user_question", "args": {}, "result": "ok", "ask": ask}],
        "reply": "thanks"}),
    );
    w.ok(&["dispatch", &task]);
    w.until("w1", "asks", |r| r["openRequests"] == 1);
    let inbox = w.ok(&["inbox"]);
    assert!(inbox.contains("w1  Pick a colour  [red | blue]"), "{inbox}");
    let req = inbox.split_whitespace().next().unwrap().to_owned();
    let wrong = w.demi(&["answer", &req, "green"]);
    assert!(!wrong.status.success(), "not one of the options");
    w.ok(&["answer", &req, "blue"]);
    w.idle("w1");
    assert_eq!(w.ok(&["inbox"]), "");
    assert!(w.ok(&["show", "w1"]).contains("thanks"));

    // A confirm takes yes or no in any case, or --cancel.
    let confirm = json!({"method": "confirm", "title": "Continue?"});
    for (answer, result) in [("YES", "confirmed: true"), ("--cancel", "cancelled")] {
        let task = fake(json!({"tools": [{"name": "confirm", "args": {}, "ask": confirm}]}));
        w.ok(&["send", "w1", &task]);
        w.until("w1", "asks", |r| r["openRequests"] == 1);
        let req = w
            .ok(&["inbox"])
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();
        let wrong = w.demi(&["answer", &req, "maybe"]);
        assert_eq!(
            String::from_utf8_lossy(&wrong.stderr),
            "demi: answer yes or no\n"
        );
        assert_eq!(w.ok(&["answer", &req, answer]), "");
        w.idle("w1");
        let id = w.row("w1")["id"].as_str().unwrap().to_owned();
        let transcript = w.client().transcript(&id).to_string();
        assert!(transcript.contains(result), "{transcript}");
    }

    assert_eq!(w.ok(&["stop", "w1"]), "w1: parked\n");
    assert_eq!(w.row("w1")["lifecycle"]["state"], "parked");
    assert_eq!(w.ok(&["send", "w1", "more"]), "w1: relaunched\n");
    w.idle("w1");
}

#[test]
fn isolated_dispatch_works_in_a_colocated_jj_workspace() {
    let w = World::sandbox();
    let repo = w.init_repo("repo", "a.txt", "one\n", true);

    let out = w.ok(&[
        "dispatch",
        "--cwd",
        repo.to_str().unwrap(),
        "--isolated",
        "--base",
        "main",
        "hi",
    ]);
    let id = out.split_whitespace().nth(1).unwrap().to_owned();
    w.idle("w1");
    let cwd = PathBuf::from(w.row("w1")["cwd"].as_str().unwrap().to_owned());
    assert!(
        cwd.starts_with(w.path("home/data/demi/workspaces")),
        "{cwd:?}"
    );
    assert!(cwd.ends_with(id.to_lowercase()));
    assert_eq!(fs::read_to_string(cwd.join("a.txt")).unwrap(), "one\n");
    assert!(
        cwd.join(".git").exists(),
        "a colocated workspace is a git worktree"
    );
    let list = w
        .cmd("jj")
        .current_dir(&repo)
        .args(["workspace", "list"])
        .output()
        .unwrap();
    // M3-03: the jj workspace is named after the agent (`out` starts with it).
    let name = out.split_whitespace().next().unwrap();
    let list = String::from_utf8_lossy(&list.stdout);
    assert!(list.contains(&format!("demi-{name}: ")), "{list}");
}

#[test]
fn cli_compact_model_and_thinking_use_running_pi_session_controls() {
    let w = World::sandbox();
    w.ok(&["dispatch", "hello"]);
    w.idle("w1");

    let compacted = w.ok(&["compact", "w1", "preserve", "the", "plan"]);
    assert!(compacted.contains("w1: compacted (10 tokens before; ~2 after)"));
    let models = w.ok(&["model", "w1"]);
    assert!(models.contains("w1: current model fake/fake-1"), "{models}");
    assert!(models.contains("fake/fake-2"), "{models}");
    let changed_model = w.ok(&["model", "w1", "fake/fake-2"]);
    assert!(
        changed_model.contains("w1: model fake/fake-2"),
        "{changed_model}"
    );
    let levels = w.ok(&["thinking", "w1"]);
    assert!(levels.contains("w1: thinking minimal"), "{levels}");
    assert!(
        levels.contains("off · minimal · low · medium · high"),
        "{levels}"
    );
    let changed_thinking = w.ok(&["thinking", "w1", "high"]);
    assert!(
        changed_thinking.contains("w1: thinking high"),
        "{changed_thinking}"
    );

    // The next reply's decoded usage (not just the configured launch field)
    // must follow the chosen model and its advertised context window.
    for (model, window) in [("fake/fake-2", 200_000), ("fake/fake-1", 100_000)] {
        w.ok(&["model", "w1", model]);
        w.ok(&["send", "w1", "after", model]);
        w.until("w1", "reports usage for the selected model", |r| {
            r["usage"]["model"] == model && r["usage"]["context"]["window"] == window
        });
        assert!(
            w.ok(&["show", "w1"])
                .contains(&format!("ok: after {model}"))
        );
    }
}

#[test]
fn daemon_restart_interrupts_clean_launch_until_explicit_resume_all() {
    let w = World::sandbox();
    let reply = fake(json!({"reply": "a b c d", "chunks": 4, "delay_ms": 1}));
    w.ok(&["dispatch", &reply]);
    w.idle("w1");
    let id = w.row("w1")["id"].as_str().unwrap().to_owned();
    let pi = harness_pid(&id);
    let before = w.ok(&["show", "w1"]);

    assert_eq!(w.ok(&["daemon", "restart"]), "demid restarted\n");
    let interrupted = w.until("w1", "interrupted after restart", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    assert!(interrupted["lifecycle"]["reason"].is_string());
    assert!(
        wait(|| !process_alive(pi)),
        "daemon restart left headless Pi alive"
    );
    assert!(!w.agent_dir(&id).join("launch.2.json").exists());
    let after = w.ok(&["show", "w1"]);
    assert!(after.lines().any(|line| line == "a b c d"), "{after}");
    assert_eq!(
        after.lines().filter(|line| *line == "a b c d").count(),
        1,
        "{after}"
    );
    assert_eq!(
        before.lines().filter(|line| *line == "a b c d").count(),
        1,
        "{before}"
    );

    w.ok(&["resume", "--all"]);
    w.idle("w1");
    assert!(w.agent_dir(&id).join("launch.2.json").is_file());
    let resumed = w.ok(&["show", "w1"]);
    assert_eq!(
        resumed.lines().filter(|line| *line == "a b c d").count(),
        1,
        "{resumed}"
    );

    w.ok(&["daemon", "stop"]);
    assert!(w.ok(&["daemon", "status"]).contains("not running"));
    // A clean daemon shutdown still interrupts its current headless launch;
    // only a later explicit resume may create another one.
    assert_eq!(w.row("w1")["lifecycle"]["state"], "interrupted");
    assert!(!w.agent_dir(&id).join("launch.3.json").exists());
    assert_eq!(w.daemon_log().matches("demid: ready").count(), 3);
}

#[test]
fn daemon_sigterm_drains_the_guard_before_releasing_writer_authority() {
    let w = World::sandbox();
    w.ok(&["dispatch", "before SIGTERM"]);
    w.idle("w1");
    let id = w.row("w1")["id"].as_str().unwrap().to_owned();
    let pi = harness_pid(&id);
    let daemon = w.daemon_pid().expect("autostarted daemon pid");
    kill(Pid::from_raw(daemon), Signal::SIGTERM).unwrap();
    assert!(wait(|| !w.runtime().join("demid.sock").exists()));
    assert!(
        !process_alive(pi),
        "daemon released its socket before the launch was reaped"
    );
    assert_eq!(
        fs::read_to_string(w.agent_dir(&id).join("writer.headless-1.proof")).unwrap(),
        "headless-1 reaped\n"
    );
    assert_eq!(w.row("w1")["lifecycle"]["state"], "interrupted");
    assert!(w.ok(&["show", "w1"]).contains("ok: before SIGTERM"));
    assert!(!w.agent_dir(&id).join("launch.2.json").exists());
}

#[test]
fn cli_crash_history_resume_park_remove_journey() {
    let w = World::sandbox();
    w.ok(&["dispatch", "history anchor"]);
    w.idle("w1");
    let id = w.row("w1")["id"].as_str().unwrap().to_owned();
    let pi = harness_pid(&id);
    let old_daemon = w.daemon_pid().expect("autostarted daemon pid");

    kill(Pid::from_raw(old_daemon), Signal::SIGKILL).unwrap();
    assert!(
        wait(|| UnixStream::connect(w.runtime().join("demid.sock")).is_err()),
        "crashed daemon socket stayed live"
    );
    assert!(
        wait(|| !process_alive(pi)),
        "daemon crash left headless Pi alive"
    );

    // A normal CLI command starts the replacement daemon and reads the same
    // journal; it must not restart the admitted launch as a side effect.
    let history = w.ok(&["show", "w1"]);
    assert!(history.contains("ok: history anchor"), "{history}");
    assert_eq!(
        history.matches("ok: history anchor").count(),
        1,
        "{history}"
    );
    assert_eq!(w.row("w1")["lifecycle"]["state"], "interrupted");
    assert!(!w.agent_dir(&id).join("launch.2.json").exists());

    w.ok(&["resume", "--all"]);
    w.idle("w1");
    assert!(w.agent_dir(&id).join("launch.2.json").is_file());
    let history = w.ok(&["show", "w1"]);
    assert_eq!(
        history.matches("ok: history anchor").count(),
        1,
        "{history}"
    );

    w.ok(&["stop", "w1"]);
    assert_eq!(w.row("w1")["lifecycle"]["state"], "parked");
    assert!(w.ok(&["remove", "w1"]).contains("w1: removed"));
    assert!(w.rows().is_empty());
}

#[test]
fn interrupt_prints_the_cleared_queue_and_ls_shows_why_an_agent_crashed() {
    let w = World::sandbox();
    let slow = fake(json!({"reply": "a b c d e f g h", "chunks": 8, "delay_ms": 500}));
    w.ok(&["dispatch", &slow]);
    w.until("w1", "thinking", |r| r["status"] == "thinking");
    w.ok(&["send", "--follow-up", "w1", "do", "this", "next"]);
    let out = w.ok(&["interrupt", "w1"]);
    assert_eq!(
        out,
        "w1: cleared from the queue: do this next\nw1: interrupted\n"
    );
    w.idle("w1");

    w.ok(&["send", "w1", &slow]);
    w.until("w1", "thinking", |r| r["status"] == "thinking");
    let id = w.row("w1")["id"].as_str().unwrap().to_owned();
    let stderr = w.path(&format!("home/state/demi/agents/{id}/stderr.1.log"));
    fs::write(&stderr, "Error: provider exploded\n").unwrap();
    let pgrep = Command::new("pgrep")
        .args(["-f", &format!("^[^ ]+ fake-pi --mode rpc --session .*{id}")])
        .output()
        .unwrap();
    let pid: i32 = String::from_utf8(pgrep.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    kill(Pid::from_raw(pid), Signal::SIGKILL).unwrap();
    w.until("w1", "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    let ls = w.ok(&["ls"]);
    assert!(
        ls.contains("w1 interrupted: killed by SIGKILL\n  | Error: provider exploded"),
        "{ls}"
    );
    // Stopping an agent that is not running says what it is, not "parked".
    assert_eq!(w.ok(&["stop", "w1"]), "w1: interrupted\n");
}

fn kill_pi(w: &World, name: &str) {
    let id = w.row(name)["id"].as_str().unwrap().to_owned();
    let pgrep = Command::new("pgrep")
        .args(["-f", &format!("^[^ ]+ fake-pi --mode rpc --session .*{id}")])
        .output()
        .unwrap();
    let pid: i32 = String::from_utf8(pgrep.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    kill(Pid::from_raw(pid), Signal::SIGKILL).unwrap();
    w.until(name, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
}

#[test]
fn rate_limited_agent_is_listed_and_resume_continues_the_interrupted_turn() {
    let w = World::sandbox();
    let script = w.path("rate-limit-turns.jsonl");
    fs::write(
        &script,
        format!(
            "{}\n{}\n",
            json!({"error":"You have hit your ChatGPT usage limit (Plus plan). Try again in ~5 min."}),
            json!({"reply":"continued after checking state"}),
        ),
    )
    .unwrap();
    let dispatch = w
        .cmd(BIN)
        .env("DEMI_FAKE_SCRIPT", &script)
        .args(["dispatch", "--name", "limited", "codex request"])
        .output()
        .unwrap();
    assert!(
        dispatch.status.success(),
        "{}{}",
        String::from_utf8_lossy(&dispatch.stdout),
        String::from_utf8_lossy(&dispatch.stderr)
    );
    w.until("limited", "rate-limited", |row| {
        row["lifecycle"]["state"] == "stopped" && row["lifecycle"]["reason"] == "rate_limited"
    });
    let ls = w.ok(&["ls"]);
    assert!(
        ls.lines().any(|line| {
            line.split_whitespace().take(2).collect::<Vec<_>>() == ["limited", "rate-limited"]
        }),
        "{ls}"
    );

    assert_eq!(w.ok(&["resume", "limited"]), "limited: resumed\n");
    w.idle("limited");
    let show = w.ok(&["show", "limited"]);
    assert!(show.contains("previous turn was interrupted"), "{show}");
    assert!(show.contains("stopped on a rate limit"), "{show}");
    assert!(show.contains("continued after checking state"), "{show}");

    // Sending to a stopped rate-limited agent also prepends the continuation
    // intent rather than merely relaunching an idle harness.
    w.ok(&["dispatch", "--name", "limited-send", "codex request"]);
    w.until("limited-send", "rate-limited", |row| {
        row["lifecycle"]["state"] == "stopped" && row["lifecycle"]["reason"] == "rate_limited"
    });
    assert_eq!(
        w.ok(&["send", "limited-send", "carry", "on"]),
        "limited-send: relaunched\n"
    );
    w.idle("limited-send");
    let show = w.ok(&["show", "limited-send"]);
    assert!(show.contains("stopped on a rate limit"), "{show}");
    assert!(show.contains("carry on"), "{show}");
}

#[test]
fn resume_all_relaunches_only_interrupted_and_rate_limited_agents() {
    let w = World::sandbox();
    for _ in 0..3 {
        w.ok(&["dispatch", "hi"]);
    }
    for name in ["w1", "w2", "w3"] {
        w.idle(name);
    }
    w.ok(&["stop", "w2"]);
    w.ok(&["stop", "--kill", "w3"]);
    kill_pi(&w, "w1");
    let task = fake(json!({"error":"429 TOO MANY REQUESTS"}));
    w.ok(&["dispatch", "--name", "limited", &task]);
    // The rate-limit lifecycle appears before writer cleanup finishes.
    w.until("limited", "fully stopped on a rate limit", |row| {
        row["lifecycle"]["state"] == "stopped"
            && row["lifecycle"]["reason"] == "rate_limited"
            && row["status"] == "idle"
    });

    let bare = w.demi(&["resume"]);
    assert!(!bare.status.success(), "an agent or --all");
    assert!(String::from_utf8_lossy(&bare.stderr).contains("--all"));
    assert!(!w.demi(&["resume", "w1", "--all"]).status.success());
    let mut out: Vec<String> = w
        .ok(&["resume", "--all"])
        .lines()
        .map(str::to_owned)
        .collect();
    out.sort();
    assert_eq!(out, ["limited: resumed", "w1: resumed"]);
    w.idle("w1");
    w.idle("limited");
    let show = w.ok(&["show", "limited"]);
    assert!(show.contains("stopped on a rate limit"), "{show}");
    assert_eq!(w.row("w2")["lifecycle"]["state"], "parked");
    assert_eq!(w.row("w3")["lifecycle"]["reason"], "user");
    assert_eq!(
        w.ok(&["resume", "--all"]),
        "no interrupted or rate-limited agents\n"
    );

    // Named resumes run each agent once, report each failure once and go on.
    let w1 = w.row("w1")["id"].as_str().unwrap().to_owned();
    let out = w.demi(&["resume", "w1", &w1, "missing", "missing", "w2"]);
    assert!(!out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "w2: resumed\n");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "w1: not resumed: the agent is running\nmissing: not resumed: no agent named missing\ndemi: 2 of 3 agents not resumed\n"
    );
}

#[test]
fn failed_agents_read_failed_refuse_attach_and_remove_without_workspace_advice() {
    let w = World::sandbox();
    let repo = w.init_repo("repo", "a.txt", "one\n", false);
    for name in ["bad", "bad2"] {
        w.ok(&[
            "dispatch",
            "--cwd",
            repo.to_str().unwrap(),
            "--base",
            "nosuchrev",
            "--name",
            name,
            "hi",
        ]);
        w.until(name, "failed", |r| r["lifecycle"]["state"] == "failed");
    }
    let reason = w.row("bad")["lifecycle"]["message"].clone();
    assert!(reason.as_str().unwrap().contains("nosuchrev"), "{reason}");
    // Not `starting`: no harness ever ran.
    assert_eq!(w.row("bad")["status"], "idle");
    let ls = w.ok(&["ls"]);
    let line = ls.lines().find(|l| l.starts_with("bad ")).unwrap();
    assert_eq!(
        line.split_whitespace().take(3).collect::<Vec<_>>(),
        ["bad", "failed", "failed"],
        "{ls}"
    );

    // Refused like send/resume, and the failure is kept.
    let attach = w.demi(&["attach", "bad"]);
    assert!(!attach.status.success());
    let err = String::from_utf8_lossy(&attach.stderr);
    assert!(
        err.contains("bad failed: ") && err.contains("nosuchrev"),
        "{err}"
    );
    // send/resume are refused for a failed workspace; don't suggest them.
    assert!(
        err.contains("its workspace is failed, so `demi remove bad` and dispatch it again")
            && !err.contains("demi send"),
        "{err}"
    );
    let row = w.row("bad");
    assert_eq!(row["lifecycle"]["state"], "failed");
    assert_eq!(row["lifecycle"]["message"], reason);

    // Without a workspace row, send/resume relaunch a failed agent.
    fs::create_dir(w.path("work/plain")).unwrap();
    w.ok(&[
        "dispatch",
        "--cwd",
        w.path("work/plain").to_str().unwrap(),
        "--isolated",
        "--name",
        "plain",
        "hi",
    ]);
    w.until("plain", "failed", |r| r["lifecycle"]["state"] == "failed");
    let err = String::from_utf8_lossy(&w.demi(&["attach", "plain"]).stderr).into_owned();
    assert!(
        err.contains("plain failed: ") && err.contains("`demi send` or `demi resume`"),
        "{err}"
    );
    w.ok(&["remove", "plain"]);

    // The workspace was never created: nothing to forget or clean up.
    let removed = w.ok(&["remove", "bad"]);
    assert_eq!(removed, "bad: removed\n");
    assert_eq!(
        w.ok(&["remove", "--forget-workspace", "bad2"]),
        "bad2: removed\n"
    );
    assert!(w.rows().is_empty());
}

#[test]
fn dequeue_returns_queued_owner_messages_and_keeps_the_turn_running() {
    let w = World::sandbox();
    // A dialog with no timeout holds the turn until we answer it.
    let reply = "finished the original turn";
    let ask = json!({"method": "confirm", "title": "Continue the original turn?"});
    let task =
        fake(json!({"tools": [{"name": "confirm", "args": {}, "ask": ask}], "reply": reply}));
    w.ok(&["dispatch", &task]);
    w.until("w1", "asks", |r| r["openRequests"] == 1);
    let inbox = w.ok(&["inbox"]);
    assert!(inbox.contains("w1  Continue the original turn?"), "{inbox}");
    let req = inbox.split_whitespace().next().unwrap();
    // Nothing queued yet: an empty dequeue is a quiet success.
    assert_eq!(w.ok(&["dequeue", "w1"]), "w1: dequeued\n");
    // A follow-up sent while the turn is mid-flight waits in the harness
    // queue, which is what dequeue pulls back.
    w.ok(&["send", "--follow-up", "w1", "do", "this", "next"]);
    let out = w.ok(&["dequeue", "w1"]);
    assert_eq!(
        out,
        "w1: cleared from the queue: do this next\nw1: dequeued\n"
    );
    // Unlike interrupt, dequeue leaves the same request open.
    assert_eq!(w.ok(&["inbox"]), inbox);

    // A second name resolves up front, and an unknown one is reported in
    // the stop/interrupt form without failing the other agent's dequeue.
    w.ok(&["send", "--follow-up", "w1", "and", "this"]);
    let out = w.demi(&["dequeue", "w1", "missing"]);
    assert!(!out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "w1: cleared from the queue: and this\nw1: dequeued\n"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "missing: not dequeued: no agent named missing\ndemi: 1 of 2 agents not dequeued\n"
    );

    // The turn was never interrupted: it finishes normally, and neither
    // pulled-back message ever runs.
    w.ok(&["answer", req, "yes"]);
    w.idle("w1");
    let show = w.ok(&["show", "w1"]);
    assert!(show.lines().any(|line| line == reply), "{show}");
    assert!(!show.contains("do this next"), "{show}");
    assert!(!show.contains("and this"), "{show}");
}

#[test]
fn ls_into_a_closed_pipe_exits_quietly() {
    let w = World::sandbox();
    w.ok(&["dispatch", "hi"]);
    w.idle("w1");
    let (read, write) = std::io::pipe().unwrap();
    drop(read);
    let out = w
        .cmd(BIN)
        .arg("ls")
        .stdout(std::process::Stdio::from(write))
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
}
