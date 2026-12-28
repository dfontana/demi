//! Offline CLI/control journeys against a disposable HOME, the real daemon and
//! explicit Pi scripts. No model, credentials or live Pi.

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use crate::common;
use common::{BIN, World, pi_pid, wait, wait_for_child_exit};

impl World {
    fn daemon_log(&self) -> String {
        fs::read_to_string(self.path("home/state/demi/demid.log")).unwrap_or_default()
    }
}

fn rpc_reply(expect: Value, reply: Value) -> Value {
    json!({"expect":expect,"emit":[{"reply":reply}]})
}

fn question_case(input: &str, id: &str, option: &str, output: &str) -> Vec<Value> {
    vec![
        json!({"expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":input}]}}},
            {"record":{"type":"tool_execution_start","toolCallId":"ask-1","toolName":"ask_user_question","args":{}}},
            {"record":{"type":"extension_ui_request","id":id,"method":"select","title":"Pick a colour","options":["red","blue"]}}
        ]}),
        json!({"expect":{"type":"extension_ui_response","id":id,"value":option},"emit":[
            {"record":{"type":"tool_execution_end","toolCallId":"ask-1","isError":false,"result":{"content":[{"type":"text","text":format!("answer: {option}")}]}}},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":output}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":output}]}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}),
    ]
}

fn confirm_case(input: &str, id: &str, confirmed: Option<bool>, result: &str) -> Vec<Value> {
    let response = if let Some(confirmed) = confirmed {
        json!({"type":"extension_ui_response","id":id,"confirmed":confirmed})
    } else {
        json!({"type":"extension_ui_response","id":id,"cancelled":true})
    };
    vec![
        json!({"expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":input}]}}},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":"confirm-tool","toolName":"confirm"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_end","toolCall":{"type":"toolCall","id":"confirm-tool","name":"confirm","arguments":{}}}}},
            {"record":{"type":"tool_execution_start","toolCallId":"confirm-tool","toolName":"confirm","args":{}}},
            {"record":{"type":"extension_ui_request","id":id,"method":"confirm","title":"Continue?"}}
        ]}),
        json!({"expect":response,"emit":[
            {"record":{"type":"tool_execution_end","toolCallId":"confirm-tool","isError":false,"result":{"content":[{"type":"text","text":result}]}}},
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":result}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":result}]}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}),
    ]
}

fn rate_limit_case(input: &str, error: &str) -> Value {
    json!({"expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}},
        {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":input}]}}},
        {"record":{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":error}}},
        {"record":{"type":"auto_retry_end","success":false,"attempt":1,"finalError":error}},
        {"record":{"type":"agent_end","messages":[],"willRetry":false}},
        {"record":{"type":"agent_settled","aborted":false}}
    ]})
}

fn held_prompt(input: &str) -> Value {
    json!({"expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}},
        {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":input}]}}}
    ]})
}

fn queued_prompt(input: &str) -> Value {
    json!({"expect":{"type":"prompt","message":input,"streamingBehavior":"followUp"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"queued"}}},
        {"record":{"type":"queue_update","steering":[],"followUp":[input]}}
    ]})
}

fn clear_queue(text: &str) -> Value {
    rpc_reply(
        json!({"type":"clear_queue"}),
        json!({"success":true,"data":{"steering":[],"followUp":[text]}}),
    )
}

fn clear_empty_queue() -> Value {
    rpc_reply(
        json!({"type":"clear_queue"}),
        json!({"success":true,"data":{"steering":[],"followUp":[]}}),
    )
}

fn kill_harness(world: &World, name: &str) {
    let id = world.row(name)["id"].as_str().unwrap().to_owned();
    let pid = pi_pid(world, &id, 1);
    kill(Pid::from_raw(pid), Signal::SIGKILL).unwrap();
    world.until(name, "interrupted", |row| {
        row["lifecycle"]["state"] == "interrupted"
    });
    wait_for_child_exit(pid);
}

#[test]
fn bridge_install_failure_fails_the_agent_with_a_useful_reason() {
    let world = World::sandbox();
    fs::write(world.path("home/data"), "not a directory").unwrap();
    world.ok(&["agent", "dispatch", "bridge install must fail"]);
    world.until("w1", "failed", |row| row["lifecycle"]["state"] == "failed");
    let listing = world.ok(&["agent", "ls"]);
    assert!(
        listing.contains("demi bridge: create directory"),
        "{listing}"
    );
    assert!(listing.contains("Not a directory"), "{listing}");
}

#[test]
fn pi_startup_failure_keeps_the_diagnostic_in_the_cli_lifecycle_reason() {
    let mut world = World::sandbox();
    let diagnostic = "Error loading extension /private/bridge/index.ts: simulated startup failure";
    world.extra_env.push((
        "DEMI_PI_COMMAND".into(),
        json!(["sh", "-c", "printf '%s\\n' \"$0\" >&2; exit 1", diagnostic]).to_string(),
    ));
    let output = world.demi(&["agent", "dispatch", "bridge startup diagnostic"]);
    assert!(
        output.status.success(),
        "dispatch: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    world.until("w1", "interrupted", |row| {
        row["lifecycle"]["state"] == "interrupted"
    });
    let listing = world.ok(&["agent", "ls"]);
    assert!(listing.contains("w1 interrupted: exit code 1"), "{listing}");
    assert!(listing.contains(diagnostic), "{listing}");
}

#[test]
fn dispatch_keeps_name_and_id_on_stdout_and_acceptance_notice_on_stderr() {
    let world = World::sandbox();
    world.expect_prompt("a receipt-only task", "Done.");
    let output = world.demi(&["agent", "dispatch", "a receipt-only task"]);
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let row = world.row("w1");
    let id = row["id"].as_str().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("w1  {id}\n")
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!(
            "Dispatch accepted for w1 ({id}); startup is not confirmed. Check `demi agent ls` for status.\n"
        )
    );
}

#[test]
fn first_command_dispatch_send_show_and_cli_autostart_use_one_daemon() {
    let world = World::sandbox();
    world.scripted(json!({"reusable":common::pi_telemetry(),"steps":[
        common::pi_text_exchange("hello there", "first explicit response"),
        common::pi_text_exchange("again", "second explicit response")
    ]}));
    assert!(world.ok(&["daemon", "status"]).contains("not running"));
    let out = world.ok(&["agent", "dispatch", "hello", "there"]);
    assert!(out.starts_with("w1  "), "{out}");
    world.idle("w1");
    assert_eq!(
        world.row("w1")["cwd"],
        json!(world.path("work").canonicalize().unwrap())
    );

    assert_eq!(world.ok(&["message", "send", "w1", "again"]), "w1: sent\n");
    world.idle("w1");
    let show = world.ok(&["data", "transcript", "w1"]);
    for want in [
        "> hello there",
        "first explicit response",
        "> again",
        "second explicit response",
    ] {
        assert!(show.contains(want), "{want} in:\n{show}");
    }
    let ls = world.ok(&["agent", "ls"]);
    assert!(ls.lines().nth(1).unwrap().starts_with("w1 "), "{ls}");
    assert!(
        world
            .ok(&["daemon", "status"])
            .contains("1 agents (1 running)")
    );

    let bad = world.demi(&["message", "send", "nobody", "x"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("no agent named nobody"));
    world.check_script_exit("w1");
}

#[test]
fn concurrent_first_commands_start_one_daemon() {
    let world = World::sandbox();
    let kids: Vec<_> = (0..6)
        .map(|_| {
            world
                .cmd(BIN)
                .arg("agent")
                .arg("ls")
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut child in kids {
        assert!(child.wait().unwrap().success());
    }
    let log = world.daemon_log();
    assert_eq!(log.matches("demid: ready").count(), 1, "{log}");
    assert!(!log.contains("already running"), "{log}");
}

#[test]
fn dispatch_persists_launch_options_and_rejects_invalid_tools_before_creation() {
    let world = World::sandbox();
    let invalid = world.demi(&["agent", "dispatch", "--tools", "read,+edit", "invalid"]);
    let error = String::from_utf8_lossy(&invalid.stderr);
    assert!(!invalid.status.success());
    assert!(error.contains("cannot mix a plain allowlist"), "{error}");
    assert!(
        world.rows().is_empty(),
        "invalid tools do not create an agent"
    );

    world.expect_prompt("launch options", "task completed");
    world.ok(&[
        "agent",
        "dispatch",
        "--thinking",
        "high",
        "--mcp",
        "linear,github",
        "launch options",
    ]);
    world.idle("w1");
    let row = world.row("w1");
    assert_eq!(row["lifecycle"]["state"], "running");
    let id = row["id"].as_str().unwrap();
    let manifest: Value = serde_json::from_slice(
        &fs::read(world.path(&format!("home/state/demi/agents/{id}/launch.1.json"))).unwrap(),
    )
    .unwrap();
    let argv = manifest["argv"].as_array().unwrap();
    assert!(argv.windows(2).any(|pair| pair == ["--thinking", "high"]));
    assert!(
        argv.windows(2)
            .any(|pair| pair == ["--mcp", "linear,github"])
    );

    world.ok(&["agent", "stop", "w1"]);
    world.ok(&["agent", "resume", "w1"]);
    world.idle("w1");
    let resumed: Value = serde_json::from_slice(
        &fs::read(world.path(&format!("home/state/demi/agents/{id}/launch.2.json"))).unwrap(),
    )
    .unwrap();
    assert!(
        resumed["argv"]
            .as_array()
            .unwrap()
            .windows(2)
            .any(|pair| { pair == ["--mcp", "linear,github"] })
    );

    for (task, selection) in [("mcp none", "none"), ("mcp inherit", "inherit")] {
        world.expect_prompt(task, "task completed");
        world.ok(&["agent", "dispatch", "--mcp", selection, task]);
        let name = if selection == "none" { "w2" } else { "w3" };
        world.idle(name);
        let id = world.row(name)["id"].as_str().unwrap().to_owned();
        let launch: Value = serde_json::from_slice(
            &fs::read(world.path(&format!("home/state/demi/agents/{id}/launch.1.json"))).unwrap(),
        )
        .unwrap();
        let argv = launch["argv"].as_array().unwrap();
        assert!(!argv.iter().any(|arg| arg == "--mcp"));
        assert_eq!(
            argv.iter().any(|arg| arg == "--no-mcp"),
            selection == "none"
        );
        assert!(
            launch["env"]
                .as_array()
                .unwrap()
                .iter()
                .any(|key| key == "PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT")
        );
    }
}

#[test]
fn isolated_dispatch_cli_uses_a_colocated_workspace() {
    let world = World::sandbox();
    let repo = world.init_repo("repo", "a.txt", "one\n", true);
    world.expect_prompt("isolated task", "isolated reply");
    let out = world.ok(&[
        "agent",
        "dispatch",
        "--cwd",
        repo.to_str().unwrap(),
        "--isolated",
        "--base",
        "main",
        "isolated task",
    ]);
    let id = out.split_whitespace().nth(1).unwrap().to_owned();
    assert!(out.starts_with("w1 "), "{out}");
    let row = world.idle("w1");
    let cwd = PathBuf::from(row["cwd"].as_str().unwrap());
    assert!(
        cwd.starts_with(world.path("home/data/demi/workspaces")),
        "{cwd:?}"
    );
    assert!(cwd.ends_with(id.to_lowercase()), "{cwd:?}");
    assert_eq!(fs::read_to_string(cwd.join("a.txt")).unwrap(), "one\n");
    assert!(
        cwd.join(".git").exists(),
        "colocated workspace must be a git worktree"
    );

    let list = world
        .cmd("jj")
        .current_dir(&repo)
        .args(["workspace", "list"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let list = String::from_utf8_lossy(&list.stdout);
    assert!(list.contains("demi-w1: "), "{list}");
    assert!(
        world
            .ok(&["data", "transcript", "w1"])
            .contains("isolated reply")
    );
}

#[test]
fn inbox_answer_and_parked_agent_relaunch_follow_explicit_pi_records() {
    let world = World::sandbox();
    world.expect_case(
        "worker",
        question_case(
            "ask for a colour",
            "cli-question",
            "blue",
            "thanks for choosing blue",
        ),
    );
    world.ok(&["agent", "dispatch", "ask for a colour"]);
    world.until("w1", "open a question", |row| row["openRequests"] == 1);
    let inbox = world.ok(&["message", "inbox", "ls"]);
    assert!(inbox.contains("w1  Pick a colour  [red | blue]"), "{inbox}");
    let request_id = inbox.split_whitespace().next().unwrap().to_owned();
    let wrong = world.demi(&["message", "inbox", "reply", &request_id, "green"]);
    assert!(!wrong.status.success(), "a select answer must be an option");
    world.ok(&["message", "inbox", "reply", &request_id, "blue"]);
    world.idle("w1");
    assert_eq!(world.ok(&["message", "inbox", "ls"]), "");
    assert!(
        world
            .ok(&["data", "transcript", "w1"])
            .contains("thanks for choosing blue")
    );

    // Confirm answers are case-insensitive yes/no; a non-answer leaves the
    // dialog open, and cancellation completes the original Pi request.
    for (task, id, confirmed, answer, result) in [
        (
            "confirm yes",
            "confirm-yes",
            Some(true),
            "YES",
            "confirmed: true",
        ),
        (
            "confirm cancel",
            "confirm-cancel",
            None,
            "--cancel",
            "cancelled",
        ),
    ] {
        world.expect_case("worker", confirm_case(task, id, confirmed, result));
        world.ok(&["message", "send", "w1", task]);
        world.until("w1", "open confirmation", |row| row["openRequests"] == 1);
        let request_id = world
            .ok(&["message", "inbox", "ls"])
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned();
        let wrong = world.demi(&["message", "inbox", "reply", &request_id, "maybe"]);
        assert_eq!(
            String::from_utf8_lossy(&wrong.stderr),
            "demi: answer yes or no\n"
        );
        assert_eq!(world.row("w1")["openRequests"], 1);
        assert_eq!(
            world.ok(&["message", "inbox", "reply", &request_id, answer]),
            ""
        );
        world.idle("w1");
        assert!(world.ok(&["data", "transcript", "w1"]).contains(result));
    }

    assert_eq!(world.ok(&["agent", "stop", "w1"]), "w1: parked\n");
    assert_eq!(world.row("w1")["lifecycle"]["state"], "parked");
    world.expect_prompt("continue after park", "relaunched response");
    assert_eq!(
        world.ok(&["message", "send", "w1", "continue after park"]),
        "w1: relaunched\n"
    );
    world.idle("w1");
    assert!(
        world
            .ok(&["data", "transcript", "w1"])
            .contains("relaunched response")
    );
}

#[test]
fn ops_interrupt_ends_the_turn_and_clears_queued_followups() {
    let world = World::sandbox();
    world.expect_case("worker", vec![held_prompt("hold this turn")]);
    world.expect_case(
        "worker",
        vec![queued_prompt("do this next"), clear_queue("do this next")],
    );
    world.expect_case("worker", vec![
        json!({"expect":{"type":"abort"},"emit":[
            {"record":{"type":"message_start","message":{"role":"assistant"}}},
            {"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"partial before interrupt"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"partial before interrupt"}],"stopReason":"error","errorMessage":"This operation was aborted"}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":true}},
            {"reply":{"success":true}}
        ]})
    ]);
    world.ok(&["agent", "dispatch", "hold this turn"]);
    world.until("w1", "start the held turn", |row| {
        row["status"] == "thinking"
    });
    world.ok(&["message", "send", "--follow-up", "w1", "do", "this", "next"]);
    assert_eq!(
        world.ok(&["message", "interrupt", "w1"]),
        "w1: cleared from the queue: do this next\nw1: interrupt requested\n"
    );
    world.idle("w1");
    let show = world.ok(&["data", "transcript", "w1"]);
    assert!(show.contains("partial before interrupt"), "{show}");
    assert!(!show.contains("do this next"), "{show}");
}

#[test]
fn dequeue_via_owner_rpc_preserves_a_pending_confirmation() {
    let world = World::sandbox();
    let mut script = confirm_case(
        "wait for confirmation",
        "dequeue-confirm",
        Some(true),
        "finished the original turn",
    );
    let response = script.pop().unwrap();
    script.extend([
        clear_empty_queue(),
        queued_prompt("do this next"),
        clear_queue("do this next"),
        response,
    ]);
    world.expect_case("worker", script);
    world.ok(&["agent", "dispatch", "wait for confirmation"]);
    world.until("w1", "open the original confirmation", |row| {
        row["openRequests"] == 1
    });
    let inbox = world.ok(&["message", "inbox", "ls"]);
    assert!(inbox.contains("w1  Continue?"), "{inbox}");
    let request_id = inbox.split_whitespace().next().unwrap().to_owned();
    let id = world.row("w1")["id"].as_str().unwrap().to_owned();

    let mut client = world.client();
    assert_eq!(
        client.ok("agents.dequeue", json!({"id":id})),
        json!({"cleared":[]})
    );
    assert_eq!(
        world.ok(&["message", "inbox", "ls"]),
        inbox,
        "empty dequeue leaves the dialog open"
    );
    world.ok(&["message", "send", "--follow-up", "w1", "do", "this", "next"]);
    assert_eq!(
        client.ok("agents.dequeue", json!({"id":id})),
        json!({"cleared":["do this next"]})
    );
    assert_eq!(
        world.ok(&["message", "inbox", "ls"]),
        inbox,
        "dequeue does not answer the dialog"
    );

    assert_eq!(
        world.ok(&["message", "inbox", "reply", &request_id, "YES"]),
        ""
    );
    world.idle("w1");
    let show = world.ok(&["data", "transcript", "w1"]);
    assert!(
        show.lines()
            .any(|line| line == "finished the original turn"),
        "{show}"
    );
    assert!(!show.contains("do this next"), "{show}");
}

#[test]
fn model_cli_control_uses_current_pi_rpc_shapes() {
    let mut world = World::sandbox();
    let mut telemetry = common::pi_telemetry();
    telemetry.as_array_mut().unwrap().retain(|exchange| {
        exchange["expect"]["type"] != "get_state"
            && exchange["expect"]["type"] != "get_session_stats"
    });
    let models = || {
        rpc_reply(
            json!({"type":"get_available_models"}),
            json!({"success":true,"data":{"models":[
                {"provider":"fake","id":"fake-1"},{"provider":"fake","id":"fake-2"}
            ]}}),
        )
    };
    let levels = || {
        rpc_reply(
            json!({"type":"get_available_thinking_levels"}),
            json!({"success":true,"data":{"levels":["off","minimal","low","medium","high"]}}),
        )
    };
    let state = |model, thinking| {
        rpc_reply(
            json!({"type":"get_state"}),
            json!({"success":true,"data":{"model":{"provider":"fake","id":model},"thinkingLevel":thinking,"isStreaming":false,"isCompacting":false,"pendingMessageCount":0}}),
        )
    };
    let session_stats = |window, used| {
        rpc_reply(
            json!({"type":"get_session_stats"}),
            json!({"success":true,"data":{"tokens":{"input":10,"output":2,"cacheRead":0,"cacheWrite":0,"total":12},"contextUsage":{"tokens":used,"contextWindow":window,"percent":1.0}}}),
        )
    };
    // Model controls use the same RPCs for both roles. The primary director
    // lets us test that exchange without ordering it against worker auto-park probes.
    world.scripted_role(
        "director",
        json!({"reusable":telemetry,"steps":[
            state("fake-1", "minimal"),
            common::pi_text_exchange("open controls", "ready"),
            session_stats(100_000, 12),
            models(),
            levels(),
            state("fake-1", "minimal"),
            rpc_reply(
                json!({"type":"set_model","provider":"fake","modelId":"fake-2"}),
                json!({"success":true,"data":{"provider":"fake","id":"fake-2"}}),
            ),
            state("fake-2", "minimal"),
            common::pi_text_exchange("after fake/fake-2", "ok: after fake/fake-2"),
            session_stats(200_000, 24),
            rpc_reply(
                json!({"type":"set_model","provider":"fake","modelId":"fake-1"}),
                json!({"success":true,"data":{"provider":"fake","id":"fake-1"}}),
            ),
            state("fake-1", "minimal"),
            common::pi_text_exchange("after fake/fake-1", "ok: after fake/fake-1"),
            session_stats(100_000, 36)
        ]}),
    );
    world.start_daemon(&[]);
    let id = common::ensure_director(&mut world.client());
    let director = "director";
    assert_eq!(world.row(director)["id"], id);

    let send_and_observe = |prompt, reply, model, window, used| {
        world.ok(&["message", "send", director, prompt]);
        // The distinct usage sample proves this turn's post-settlement stats
        // reply arrived; an idle row on its own could still describe the last turn.
        world.until(director, "observe settled turn and fresh context", |row| {
            row["lifecycle"]["state"] == "running"
                && row["status"] == "idle"
                && row["model"] == model
                && row["usage"]["context"]["window"] == window
                && row["usage"]["context"]["used"] == used
        });
        let transcript = world.ok(&["data", "transcript", director]);
        assert!(transcript.lines().any(|line| line == reply), "{transcript}");
    };
    send_and_observe("open controls", "ready", "fake/fake-1", 100_000, 12);

    let listed = world.ok(&["data", "models", director]);
    assert!(
        listed.contains("director: current model fake/fake-1"),
        "{listed}"
    );
    assert!(listed.contains("fake/fake-2"), "{listed}");
    let changed = world.ok(&["data", "models", director, "fake/fake-2"]);
    assert!(changed.contains("director: model fake/fake-2"), "{changed}");
    send_and_observe(
        "after fake/fake-2",
        "ok: after fake/fake-2",
        "fake/fake-2",
        200_000,
        24,
    );

    let changed = world.ok(&["data", "models", director, "fake/fake-1"]);
    assert!(changed.contains("director: model fake/fake-1"), "{changed}");
    send_and_observe(
        "after fake/fake-1",
        "ok: after fake/fake-1",
        "fake/fake-1",
        100_000,
        36,
    );
    world.stop_daemon();
}

#[test]
fn daemon_restart_interrupts_clean_launch_until_explicit_resume_all() {
    let world = World::sandbox();
    let reply = "completed before restart";
    world.expect_prompt("work before restart", reply);
    world.ok(&["agent", "dispatch", "work before restart"]);
    let row = world.idle("w1");
    let id = row["id"].as_str().unwrap();
    let first = pi_pid(&world, id, 1);
    let assert_history_once = || {
        let shown = world.ok(&["data", "transcript", "w1"]);
        assert_eq!(
            shown.lines().filter(|line| *line == reply).count(),
            1,
            "{shown}"
        );
    };
    assert_history_once();

    assert_eq!(world.ok(&["daemon", "restart"]), "demid restarted\n");
    let interrupted = world.row("w1");
    assert_eq!(interrupted["lifecycle"]["state"], "interrupted");
    assert!(interrupted["lifecycle"]["reason"].is_string());
    wait_for_child_exit(first);
    assert!(!world.agent_dir(id).join("launch.2.json").exists());
    assert_history_once();

    assert_eq!(world.ok(&["agent", "resume", "--all"]), "w1: resumed\n");
    world.idle("w1");
    let second = pi_pid(&world, id, 2);
    assert_history_once();

    world.ok(&["daemon", "stop"]);
    assert!(world.ok(&["daemon", "status"]).contains("not running"));
    wait_for_child_exit(second);
    assert_eq!(world.row("w1")["lifecycle"]["state"], "interrupted");
    assert!(!world.agent_dir(id).join("launch.3.json").exists());
    assert_eq!(world.daemon_log().matches("demid: ready").count(), 3);
}

#[test]
fn daemon_sigterm_drains_the_guard_before_releasing_writer_authority() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    world.expect_prompt("before SIGTERM", "completed before SIGTERM");
    world.ok(&["agent", "dispatch", "before SIGTERM"]);
    let row = world.idle("w1");
    let id = row["id"].as_str().unwrap();
    let pi = pi_pid(&world, id, 1);
    let daemon = i32::try_from(world.daemon.as_ref().unwrap().id()).unwrap();
    kill(Pid::from_raw(daemon), Signal::SIGTERM).unwrap();
    assert!(
        wait(|| !world.runtime().join("demid.sock").exists()),
        "daemon socket remained after SIGTERM"
    );
    assert_eq!(
        fs::read_to_string(world.agent_dir(id).join("writer.headless-1.proof")).unwrap(),
        "headless-1 reaped\n",
        "socket disappeared before the generation was reaped"
    );
    wait_for_child_exit(pi);
    // The socket can be gone while the old daemon still owns demid.lock.
    // Wait for the child itself before the next command auto-starts a daemon.
    let child = world.daemon.as_mut().unwrap();
    let mut status = None;
    assert!(
        wait(|| {
            status = child.try_wait().unwrap();
            status.is_some()
        }),
        "daemon did not exit after SIGTERM"
    );
    let status = status.unwrap();
    assert!(
        status.success(),
        "daemon exited with {status} after SIGTERM"
    );
    assert_eq!(world.row("w1")["lifecycle"]["state"], "interrupted");
    assert!(
        world
            .ok(&["data", "transcript", "w1"])
            .contains("completed before SIGTERM")
    );
    assert!(!world.agent_dir(id).join("launch.2.json").exists());
}

#[test]
fn legacy_no_pid_requires_exact_offline_evidence_and_targeted_owner() {
    use std::os::unix::fs::MetadataExt;
    let mut w = World::sandbox();
    w.start_daemon(&[]);
    w.expect_prompt("legacy repair", "history anchor");
    w.ok(&["agent", "dispatch", "legacy repair"]);
    let row = w.idle("w1");
    let id = row["id"].as_str().unwrap();
    let child = pi_pid(&w, id, 1);
    let dir = w.agent_dir(id);
    w.kill_daemon();
    wait_for_child_exit(child);
    let proof = dir.join("writer.headless-1.proof");
    assert!(wait(|| proof.exists()));
    // Reconstruct a legacy unproved fence *after* observing the fixture exit.
    fs::remove_file(&proof).unwrap();
    fs::remove_file(dir.join("writer.headless-1.group.json")).unwrap();
    w.start_daemon(&[]);
    assert_eq!(w.row("w1")["lifecycle"]["state"], "interrupted");
    let refused = w.demi(&["agent", "resume", "w1"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("no group witness"));
    let lock = fs::File::open(dir.join("shim.lock")).unwrap();
    lock.try_lock().unwrap();
    let meta = lock.metadata().unwrap();
    let manifest: Value =
        serde_json::from_slice(&fs::read(dir.join("launch.1.json")).unwrap()).unwrap();
    let argv = manifest["argv"].as_array().unwrap();
    let session = &argv[argv.iter().position(|s| s == "--session").unwrap() + 1];
    let attested = dir.join("writer.headless-1.owner-attestation.json");
    let mut receipt = json!({"agent_id":id,"generation":"headless-1","session_file":session,"lock_dev":meta.dev(),"lock_ino":meta.ino(),"finding":"owner-verified-stopped"});
    fs::write(&attested, receipt.to_string()).unwrap();
    assert!(!w.demi(&["agent", "resume", "w1"]).status.success());
    drop(lock);
    assert!(!w.demi(&["agent", "resume", "--all"]).status.success());
    assert!(
        w.agent_client(id)
            .request("agents.resume", json!({"id":id,"repair":true}))
            .is_err()
    );
    receipt["generation"] = json!("headless-2");
    fs::write(&attested, receipt.to_string()).unwrap();
    assert!(!w.demi(&["agent", "resume", "w1"]).status.success());
    receipt["generation"] = json!("headless-1");
    fs::write(&attested, receipt.to_string()).unwrap();
    // A corrupt group record is not "no record"; never fall through to legacy.
    let group = dir.join("writer.headless-1.group.json");
    fs::write(&group, "{broken").unwrap();
    assert!(!w.demi(&["agent", "resume", "w1"]).status.success());
    fs::remove_file(group).unwrap();
    let lock_path = dir.join("shim.lock");
    let original = dir.join("saved.lock");
    fs::rename(&lock_path, &original).unwrap();
    assert!(!w.demi(&["agent", "resume", "w1"]).status.success());
    assert!(
        !lock_path.exists(),
        "repair must not create a replacement lock"
    );
    fs::File::create(&lock_path).unwrap();
    assert!(!w.demi(&["agent", "resume", "w1"]).status.success());
    fs::rename(original, lock_path).unwrap();
    assert!(!proof.exists());
    assert!(!dir.join("launch.2.json").exists());
    w.ok(&["agent", "resume", "w1"]);
    w.idle("w1");
    assert_eq!(
        fs::read_to_string(proof).unwrap(),
        "headless-1 owner-verified-stopped\n"
    );
    assert!(
        w.ok(&["data", "transcript", "w1"])
            .contains("history anchor")
    );
}

#[test]
fn targeted_resume_refuses_live_orphan_then_proves_group_gone() {
    let mut w = World::sandbox();
    // Present the fake peer as a direct (exec, not daemonizing) Pi command.
    use std::os::unix::fs::PermissionsExt;
    let pi = w.path("pi");
    fs::write(
        &pi,
        format!("#!/bin/sh\necho \"$PPID\" > \"$HOME/guard-$DEMI_AGENT_ID\"\nexec '{}' scripted-pi \"$@\"\n", BIN),
    )
    .unwrap();
    fs::set_permissions(&pi, fs::Permissions::from_mode(0o700)).unwrap();
    w.extra_env.extend([
        (
            "PATH".into(),
            format!(
                "{}:{}",
                w.path("").display(),
                std::env::var("PATH").unwrap()
            ),
        ),
        ("DEMI_PI_COMMAND".into(), r#"["pi"]"#.into()),
    ]);
    w.start_daemon(&[]);
    let gate = w.pi_gate("keep orphan alive after stdin EOF");
    let mut exchange = common::pi_text_exchange("orphan case", "persisted");
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .push(json!({"wait":gate.path()}));
    w.expect_case("worker", vec![exchange]);
    w.ok(&["agent", "dispatch", "orphan case"]);
    let row = w.idle("w1");
    let id = row["id"].as_str().unwrap();
    let dir = w.agent_dir(id);
    let child = Pid::from_raw(pi_pid(&w, id, 1));
    let guard: i32 = fs::read_to_string(w.path(&format!("home/guard-{id}")))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let daemon = w.daemon.as_ref().unwrap().id() as i32;
    // This peer waits on a separate fixture socket even after stdin EOF.
    let release = gate.wait_for_peer();
    kill(Pid::from_raw(daemon), Signal::SIGSTOP).unwrap();
    kill(Pid::from_raw(guard), Signal::SIGKILL).unwrap();
    w.kill_daemon();
    w.start_daemon(&[]);
    assert_eq!(w.row("w1")["lifecycle"]["state"], "interrupted");
    assert!(common::process_alive(child.as_raw()));
    for args in [
        vec!["agent", "resume", "w1"],
        vec!["agent", "resume", "w1", "--confirm-writer-stopped"],
    ] {
        let refused = w.demi(&args);
        assert!(!refused.status.success());
        let reason = String::from_utf8_lossy(&refused.stderr);
        assert!(reason.contains("PID or group is live"), "{reason}");
        assert!(common::process_alive(child.as_raw()));
        assert!(!dir.join("writer.headless-1.proof").exists());
        assert!(!dir.join("launch.2.json").exists());
    }
    release.release();
    wait_for_child_exit(child.as_raw());
    // Do not interpret even vanished PIDs in a missing process domain.
    let group = dir.join("writer.headless-1.group.json");
    let witness = fs::read(&group).unwrap();
    let mut ambiguous: Value = serde_json::from_slice(&witness).unwrap();
    ambiguous["domain"] = Value::Null;
    fs::write(&group, ambiguous.to_string()).unwrap();
    assert!(!w.demi(&["agent", "resume", "w1"]).status.success());
    fs::write(group, witness).unwrap();
    assert!(!w.demi(&["agent", "resume", "--all"]).status.success());
    assert!(!dir.join("launch.2.json").exists());
    w.ok(&["agent", "resume", "w1"]);
    w.idle("w1");
    assert_eq!(
        fs::read_to_string(dir.join("writer.headless-1.proof")).unwrap(),
        "headless-1 group-gone\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("writer.may-start")).unwrap(),
        "headless-2\n"
    );
}

#[test]
fn cli_crash_history_resume_park_remove_journey() {
    let world = World::sandbox();
    let reply = "persisted history anchor";
    world.expect_prompt("history anchor", reply);
    world.ok(&["agent", "dispatch", "history anchor"]);
    let row = world.idle("w1");
    let id = row["id"].as_str().unwrap();
    let pi = pi_pid(&world, id, 1);
    let old_daemon = world.daemon_pid().expect("autostarted daemon pid");

    kill(Pid::from_raw(old_daemon), Signal::SIGKILL).unwrap();
    assert!(
        wait(|| UnixStream::connect(world.runtime().join("demid.sock")).is_err()),
        "crashed daemon socket stayed live"
    );
    wait_for_child_exit(pi);

    // The next owner command starts a daemon and reads history, not work.
    let assert_history_once = || {
        let shown = world.ok(&["data", "transcript", "w1"]);
        assert_eq!(
            shown.lines().filter(|line| *line == reply).count(),
            1,
            "{shown}"
        );
    };
    assert_history_once();
    assert_eq!(world.row("w1")["lifecycle"]["state"], "interrupted");
    assert!(!world.agent_dir(id).join("launch.2.json").exists());

    assert_eq!(world.ok(&["agent", "resume", "--all"]), "w1: resumed\n");
    world.idle("w1");
    let resumed = pi_pid(&world, id, 2);
    assert_history_once();

    world.ok(&["agent", "stop", "w1"]);
    wait_for_child_exit(resumed);
    world.assert_script_exit(id, 2);
    assert_eq!(world.row("w1")["lifecycle"]["state"], "parked");
    assert!(world.ok(&["agent", "remove", "w1"]).contains("w1: removed"));
    assert!(world.rows().is_empty());
}

#[test]
fn killed_harness_keeps_its_stderr_in_ls_and_stop_reports_interrupted() {
    let mut world = World::sandbox();
    world.config("[limits]\nmax_running = 1\n");
    let diagnostic = "Error: provider exploded";
    world.extra_env.push((
        "DEMI_PI_COMMAND".into(),
        json!([
            "sh",
            "-c",
            "printf '%s\\n' \"$0\" >&2; bin=$1; shift; exec \"$bin\" scripted-pi \"$@\"",
            diagnostic,
            BIN
        ])
        .to_string(),
    ));
    world.expect_case("worker", vec![held_prompt("work before the harness dies")]);
    world.ok(&["agent", "dispatch", "work before the harness dies"]);
    world.until("w1", "start its turn", |row| row["status"] == "thinking");
    kill_harness(&world, "w1");
    let listing = world.ok(&["agent", "ls"]);
    assert!(
        listing.contains(&format!(
            "w1 interrupted: killed by SIGKILL\n  | {diagnostic}"
        )),
        "{listing}"
    );
    // The other worker's legal name equals w1's full ID. It holds the
    // only slot so w1's resume must queue, even though this worker runs.
    let target = world.row("w1");
    let id = target["id"].as_str().unwrap();
    let busy = "hold the slot under the colliding name";
    world.expect_case("worker", vec![held_prompt(busy)]);
    world.ok(&["agent", "dispatch", "--name", id, busy]);
    let other = world.until(id, "hold the only slot", |row| row["status"] == "thinking");
    assert_ne!(other["id"], target["id"]);

    let stopped = world.ok(&["agent", "stop", "w1"]);
    assert_eq!(world.row("w1")["lifecycle"]["state"], "interrupted");
    let resumed = world.ok(&["agent", "resume", "w1"]);
    assert_eq!(world.row("w1")["lifecycle"]["state"], "queued");
    assert_eq!(world.row(id)["lifecycle"]["state"], "running");
    assert_eq!(
        (stopped.as_str(), resumed.as_str()),
        ("w1: interrupted\n", "w1: queued\n")
    );
}

#[test]
fn rate_limit_records_stop_the_agent_without_fabricated_resume_work() {
    let world = World::sandbox();
    let error = "429 TOO MANY REQUESTS";
    world.expect_case("worker", vec![json!({
        "expect":{"type":"prompt","message":"check quota status","streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"check quota status"}]}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":error}}},
            {"record":{"type":"auto_retry_end","success":false,"attempt":1,"finalError":error}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]
    })]);
    world.ok(&[
        "agent",
        "dispatch",
        "--name",
        "limited",
        "check quota status",
    ]);
    world.until("limited", "stop on rate limit", |row| {
        row["lifecycle"]["state"] == "stopped"
            && row["lifecycle"]["reason"] == "rate_limited"
            && row["status"] == "idle"
    });
    let ls = world.ok(&["agent", "ls"]);
    assert!(
        ls.lines().any(|line| {
            line.split_whitespace().take(2).collect::<Vec<_>>() == ["limited", "rate-limited"]
        }),
        "{ls}"
    );
}

#[test]
fn resume_all_selects_interrupted_and_rate_limited_not_parked_or_user_stopped() {
    let world = World::sandbox();
    world.expect_case("worker", vec![held_prompt("seed interrupted")]);
    world.ok(&[
        "agent",
        "dispatch",
        "--name",
        "interrupted",
        "seed interrupted",
    ]);
    world.until("interrupted", "start its turn", |row| {
        row["status"] == "thinking"
    });
    for (name, task) in [("parked", "seed parked"), ("killed", "seed killed")] {
        world.expect_prompt(task, "seed complete");
        world.ok(&["agent", "dispatch", "--name", name, task]);
        world.idle(name);
    }
    world.ok(&["agent", "stop", "parked"]);
    world.ok(&["agent", "stop", "--kill", "killed"]);
    world.expect_case(
        "worker",
        vec![rate_limit_case(
            "seed rate limited",
            "429 TOO MANY REQUESTS",
        )],
    );
    world.ok(&[
        "agent",
        "dispatch",
        "--name",
        "limited",
        "seed rate limited",
    ]);
    world.until("limited", "stop on a rate limit", |row| {
        row["lifecycle"]["state"] == "stopped"
            && row["lifecycle"]["reason"] == "rate_limited"
            && row["status"] == "idle"
    });
    kill_harness(&world, "interrupted");
    let interrupted = world.row("interrupted");
    let id = interrupted["id"].as_str().unwrap();
    let reason = format!(
        "its process ended: {}",
        interrupted["lifecycle"]["reason"]
            .as_str()
            .unwrap()
            .lines()
            .next()
            .unwrap()
    );
    let continuation = common::pi_resume_text(&world, id, 1, &reason);
    world.expect_prompt(&continuation, "resumed continuation response");
    let limited_id = world.row("limited")["id"].as_str().unwrap().to_owned();
    let rate_continuation = common::pi_resume_text(
        &world,
        &limited_id,
        1,
        "the previous turn stopped on a rate limit",
    );
    world.expect_prompt(&rate_continuation, "resumed rate-limited continuation");

    let bare = world.demi(&["agent", "resume"]);
    assert!(!bare.status.success(), "an agent or --all");
    assert!(String::from_utf8_lossy(&bare.stderr).contains("--all"));
    assert!(
        !world
            .demi(&["agent", "resume", "interrupted", "--all"])
            .status
            .success()
    );
    let mut resumed: Vec<_> = world
        .ok(&["agent", "resume", "--all"])
        .lines()
        .map(str::to_owned)
        .collect();
    resumed.sort();
    assert_eq!(resumed, ["interrupted: resumed", "limited: resumed"]);
    world.idle("interrupted");
    world.idle("limited");
    assert!(
        world
            .ok(&["data", "transcript", "interrupted"])
            .contains("resumed continuation response")
    );
    assert!(
        world
            .ok(&["data", "transcript", "limited"])
            .contains("resumed rate-limited continuation")
    );
    assert_eq!(world.row("parked")["lifecycle"]["state"], "parked");
    assert_eq!(world.row("killed")["lifecycle"]["reason"], "user");
    assert_eq!(
        world.ok(&["agent", "resume", "--all"]),
        "no interrupted or rate-limited agents\n"
    );

    // Name/id aliases and repeated failures each run once; the parked target
    // still resumes after failures rather than short-circuiting the command.
    let interrupted_id = world.row("interrupted")["id"].as_str().unwrap().to_owned();
    let named = world.demi(&[
        "agent",
        "resume",
        "interrupted",
        &interrupted_id,
        "missing",
        "missing",
        "parked",
    ]);
    assert!(!named.status.success());
    assert_eq!(String::from_utf8_lossy(&named.stdout), "parked: resumed\n");
    assert_eq!(
        String::from_utf8_lossy(&named.stderr),
        "interrupted: not resumed: the agent is running\nmissing: not resumed: no agent named missing\ndemi: 2 of 3 agents not resumed\n"
    );
    world.idle("parked");
}

#[test]
fn failed_isolated_dispatch_shows_recovery_and_removal_advice() {
    let world = World::sandbox();
    let repo = world.init_repo("repo", "a.txt", "one\n", true);
    // A valid plan fails during provisioning, not during base validation.
    fs::write(world.path("home/data"), "not a directory").unwrap();
    for name in ["bad", "bad2"] {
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
            "hi",
        ]);
        world.until(name, "failed workspace", |row| {
            row["lifecycle"]["state"] == "failed"
        });
    }
    let row = world.row("bad");
    assert!(
        row["lifecycle"]["message"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("not a directory")
    );
    assert_eq!(row["status"], "idle");
    assert!(
        !world
            .agent_dir(row["id"].as_str().unwrap())
            .join("launch.1.json")
            .exists()
    );
    let ls = world.ok(&["agent", "ls"]);
    assert!(
        ls.lines().any(|line| {
            line.split_whitespace().take(3).collect::<Vec<_>>() == ["bad", "failed", "failed"]
        }),
        "{ls}"
    );
    let attach = world.demi(&["repair", "attach", "--id", row["id"].as_str().unwrap()]);
    assert!(!attach.status.success());
    let error = String::from_utf8_lossy(&attach.stderr);
    assert!(
        error.contains("bad failed:") && error.to_ascii_lowercase().contains("not a directory"),
        "{error}"
    );
    assert!(
        error.contains("`demi agent remove <agent>` and dispatch again"),
        "{error}"
    );
    assert!(!error.contains("demi message send"), "{error}");
    // Provisioning never created a directory to advise the owner to forget.
    assert_eq!(world.ok(&["agent", "remove", "bad"]), "bad: removed\n");
    assert_eq!(world.ok(&["agent", "remove", "bad2"]), "bad2: removed\n");
    assert!(world.rows().is_empty());
}

#[test]
fn failed_dispatch_without_workspace_keeps_send_and_resume_advice() {
    let mut world = World::sandbox();
    let missing_pi = world.path("missing-pi");
    world
        .extra_env
        .push(("DEMI_PI_COMMAND".into(), json!([missing_pi]).to_string()));
    let name = "plain worker";
    world.ok(&["agent", "dispatch", "--shared", "--name", name, "hi"]);
    let plain = world.until(name, "failed without workspace", |row| {
        row["lifecycle"]["state"] == "failed"
    });
    assert!(plain["workspaceId"].is_null());
    let id = plain["id"].as_str().unwrap();
    let attach = world.demi(&["repair", "attach", "--id", id]);
    assert!(!attach.status.success());
    let expected = format!(
        "demi: {name} failed: {}; `demi message send` or `demi agent resume` relaunches it, then attach with ID: `demi repair attach --id {id}`\n",
        plain["lifecycle"]["message"].as_str().unwrap()
    );
    assert_eq!(String::from_utf8_lossy(&attach.stderr), expected);

    let unknown_id = world.demi(&["repair", "attach", "--id", name]);
    assert!(!unknown_id.status.success());
    assert_eq!(
        String::from_utf8_lossy(&unknown_id.stderr),
        format!("demi: no agent with id {name}\n")
    );
    assert_eq!(
        world.ok(&["agent", "remove", name]),
        "plain worker: removed\n"
    );
}

#[test]
fn repair_attach_exact_id_wins_over_a_name_equal_to_that_id() {
    let mut world = World::sandbox();
    let missing_pi = world.path("missing-pi");
    world
        .extra_env
        .push(("DEMI_PI_COMMAND".into(), json!([missing_pi]).to_string()));
    let failed_name = "plain worker";
    world.ok(&["agent", "dispatch", "--shared", "--name", failed_name, "hi"]);
    let failed = world.until(failed_name, "failed without workspace", |row| {
        row["lifecycle"]["state"] == "failed"
    });
    let id = failed["id"].as_str().unwrap();

    let first_hint = world.demi(&["repair", "attach", "--id", id]);
    assert!(!first_hint.status.success());
    let first_error = String::from_utf8_lossy(&first_hint.stderr);
    assert!(
        first_error.contains(&format!("`demi repair attach --id {id}`")),
        "{first_error}"
    );

    world.ok(&["agent", "dispatch", "--shared", "--name", id, "hi"]);
    let collision = world.until(
        id,
        "failed with a name equal to another agent's ID",
        |row| row["lifecycle"]["state"] == "failed",
    );
    assert_ne!(collision["id"].as_str().unwrap(), id);

    let exact = world.demi(&["repair", "attach", "--id", id]);
    assert!(!exact.status.success());
    let exact_error = String::from_utf8_lossy(&exact.stderr);
    assert!(
        exact_error.starts_with("demi: plain worker failed:"),
        "{exact_error}"
    );

    let ordinary = world.demi(&["repair", "attach", id]);
    assert!(!ordinary.status.success());
    let ordinary_error = String::from_utf8_lossy(&ordinary.stderr);
    assert!(
        ordinary_error.starts_with(&format!("demi: {id} failed:")),
        "{ordinary_error}"
    );
}

#[test]
fn ls_into_a_closed_pipe_exits_quietly() {
    let world = World::sandbox();
    world.expect_prompt("seed for pipe", "seeded");
    world.ok(&["agent", "dispatch", "seed for pipe"]);
    world.idle("w1");
    let (read, write) = std::io::pipe().unwrap();
    drop(read);
    let out = world
        .cmd(BIN)
        .arg("agent")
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
