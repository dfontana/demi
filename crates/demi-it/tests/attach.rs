//! Ticket 12: real daemon + shim + scripted fake Pi, with a fake interactive
//! host and fake zmx. No credentials, network, terminal, or owner's HOME.
use demi_protocol::PROTOCOL_VERSION;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, Write},
    path::Path,
    time::{Duration, Instant},
};
mod common;
use common::{BIN, Client, World, sql, wait};

impl World {
    fn new() -> Self {
        let mut world = Self::socket_only();
        fs::write(world.path("pi.py"), PI).unwrap();
        fs::write(world.path("zmx.py"), ZMX).unwrap();
        fs::write(world.path("jj.toml"), "").unwrap();
        world.extra_env.extend([
            ("ZMX_SESSION".into(), "owner-parent-must-not-leak".into()),
            ("DEMI_SHIM_COMMAND".into(), json!([BIN, "shim"]).to_string()),
            (
                "DEMI_PI_COMMAND".into(),
                json!(["python3", world.path("pi.py"), BIN]).to_string(),
            ),
            (
                "DEMI_ZMX_COMMAND".into(),
                json!(["python3", world.path("zmx.py")]).to_string(),
            ),
        ]);
        world
    }
    fn start(&mut self) {
        self.start_with_mcp_snapshot(None);
    }
    fn start_with_mcp_snapshot(&mut self, snapshot: Option<&str>) {
        let env: Vec<_> = snapshot
            .map(|snapshot| ("PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT", snapshot))
            .into_iter()
            .collect();
        self.start_daemon(&env);
    }
    fn restart(&mut self) {
        self.kill_daemon();
        self.start();
    }
    fn finish(&self, id: &str) {
        fs::write(self.path(&format!("home/finish-{id}")), "").unwrap();
    }
    fn launches(&self) -> Vec<Value> {
        fs::read_to_string(self.path("home/launches"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}
fn assistant_messages(snapshot: &Value) -> Vec<String> {
    let snapshot: demi_protocol::daemon::TranscriptResult =
        serde_json::from_value(snapshot.clone()).unwrap();
    snapshot
        .entries
        .into_iter()
        .filter_map(|e| match e.update {
            demi_protocol::acp::SessionUpdate::AgentMessageChunk(c) => match c.content {
                demi_protocol::acp::ContentBlock::Text(t) => Some(t.text),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

impl Client {
    fn state(&mut self, id: &str) -> Value {
        self.ok("attach.status", json!({"id":id}))
    }
    fn messages(&mut self, id: &str) -> String {
        self.ok("transcript.get", json!({"id":id})).to_string()
    }
    fn begin(&mut self, id: &str, force: bool) -> Value {
        self.ok("attach.begin", json!({"id":id,"force":force}))
    }
    fn completed(&mut self, id: &str) {
        assert!(wait(|| self.state(id)["state"] == "completed"));
        self.idle(id);
    }
}

#[test]
fn capacity_is_retained_across_attach_and_dormant_attach_cannot_bypass_it() {
    let mut w = World::new();
    w.config("[limits]\nmax_running = 1\n");
    w.start();
    let mut c = w.client();
    let parked = c.spawn_worker_env(&w.path("work"), "parked", json!({}));
    c.idle(&parked);
    c.ok("agents.stop", json!({"id":parked,"mode":"park"}));
    // Mid-turn, it holds the only slot (idle workers hold none).
    let active = c.spawn_worker_env(
        &w.path("work"),
        &format!(
            "fake:{}",
            json!({"reply":"busy","chunks":1,"delay_ms":600_000})
        ),
        json!({}),
    );
    assert!(wait(|| {
        let row = c.row(&active);
        row["lifecycle"]["state"] == "running"
            && !matches!(row["status"].as_str(), Some("idle" | "starting"))
    }));
    let error = c.request("attach.begin", json!({"id":parked})).unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("capacity limit")
    );
    assert_eq!(c.row(&parked)["lifecycle"]["state"], "parked");
    let busy = format!(
        "fake:{}",
        json!({"reply":"busy","chunks":1,"delay_ms":600_000})
    );
    let queued = c.spawn_worker_env(&w.path("work"), &busy, json!({}));
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    c.begin(&active, true); // transfers the existing slot, never a new one
    assert_eq!(c.row(&active)["lifecycle"]["state"], "attached");
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    w.finish(&active);
    c.completed(&active);
    // Back headless and idle, the worker holds no slot: the queue drains.
    assert!(wait(|| {
        let row = c.row(&queued);
        row["lifecycle"]["state"] == "running"
            && !matches!(row["status"].as_str(), Some("idle" | "starting"))
    }));
    c.ok("agents.stop", json!({"id":active,"mode":"park"}));
    let cancelled = c.spawn_worker_env(&w.path("work"), "not yet launched", json!({}));
    c.ok("agents.stop", json!({"id":cancelled,"mode":"park"}));
    c.ok("agents.stop", json!({"id":queued,"mode":"park"}));
    let error = c
        .request("attach.begin", json!({"id":cancelled}))
        .unwrap_err();
    assert!(
        error["message"].as_str().unwrap().contains("resume"),
        "a never-launched dispatch must prepare its workspace/task before attach: {error}"
    );
    c.ok("agents.resume", json!({"id":cancelled}));
    c.idle(&cancelled);
    assert!(wait(|| c
        .messages(&cancelled)
        .contains("ok: not yet launched")));
}

#[test]
fn mcp_modes_and_tool_modifiers_survive_launch_relaunch_and_attach() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let cases = [
        (
            "names",
            json!({"kind":"names","names":["linear","github"]}),
            Some("linear,github"),
            "",
            "stale-parent-snapshot",
        ),
        (
            "none",
            json!({"kind":"none"}),
            Some(""),
            "",
            "stale-parent-snapshot",
        ),
        (
            "inherit",
            json!({"kind":"inherit"}),
            None,
            r#"{"version":1,"servers":[]}"#,
            r#"{"version":1,"servers":[]}"#,
        ),
    ];

    for (index, (name, selection, expected_flag, expected_snapshot, supplied_snapshot)) in
        cases.into_iter().enumerate()
    {
        let id = c.id(
            "agents.spawn",
            json!({
                "task":"seed", "role":"worker", "cwd":w.path("work"), "name":name,
                "mcp":selection, "tools":"+codemode,-write",
                "env":{"PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT":supplied_snapshot}
            }),
        );
        c.idle(&id);
        let first = index * 4;
        assert!(wait(|| w.launches().len() > first), "initial {name} launch");
        c.ok("agents.stop", json!({"id":id,"mode":"park"}));
        c.ok("agents.resume", json!({"id":id}));
        c.idle(&id);
        assert!(
            wait(|| w.launches().len() > first + 1),
            "resumed {name} launch"
        );

        c.begin(&id, false);
        assert!(
            wait(|| w.launches().len() > first + 2),
            "attached {name} launch"
        );
        w.finish(&id);
        c.completed(&id);
        assert!(
            wait(|| w.launches().len() > first + 3),
            "post-attach {name} launch"
        );

        for (n, launch) in w.launches()[first..first + 4].iter().enumerate() {
            let argv = launch["argv"].as_array().unwrap();
            // Tool modifiers pass through as given, attached or not; only the
            // attached launch (the third) is interactive, without Demi's prompt.
            assert!(
                argv.windows(2)
                    .any(|pair| pair == ["--tools", "+codemode,-write"])
            );
            let attached = n == 2;
            assert_eq!(argv.iter().any(|arg| arg == "rpc"), !attached, "{argv:?}");
            assert!(!attached || !argv.iter().any(|arg| arg == "--append-system-prompt"));
            match expected_flag {
                Some(value) => assert!(
                    argv.windows(2).any(|pair| pair == ["--mcp", value]),
                    "{name}: expected --mcp {value:?} in {argv:?}"
                ),
                None => assert!(!argv.iter().any(|arg| arg == "--mcp"), "{name}: {argv:?}"),
            }
            assert_eq!(
                launch["mcpSnapshot"].as_str(),
                Some(expected_snapshot),
                "{name}: snapshot must be fixed at dispatch and masked for explicit selections"
            );
        }
    }
}

#[test]
fn configured_model_and_thinking_survive_park_resume_and_attach() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.id(
        "agents.spawn",
        json!({
            "task":"seed", "role":"worker", "cwd":w.path("work"),
            "model":"fake/fake-1", "thinking":"low"
        }),
    );
    c.idle(&id);
    assert!(wait(|| !w.launches().is_empty()), "initial launch");
    let option = |launch: &Value, flag: &str| -> String {
        let argv = launch["argv"].as_array().unwrap();
        argv.windows(2)
            .find(|pair| pair[0] == flag)
            .and_then(|pair| pair[1].as_str())
            .unwrap_or_else(|| panic!("missing {flag} in {argv:?}"))
            .to_owned()
    };
    assert_eq!(option(&w.launches()[0], "--model"), "fake/fake-1");
    assert_eq!(option(&w.launches()[0], "--thinking"), "low");

    let configured = c.ok(
        "agents.configure",
        json!({"id": id, "model": "fake/fake-2", "thinking": "high"}),
    );
    assert_eq!(configured, json!({"model":"fake/fake-2","thinking":"high"}));
    assert_eq!(c.row(&id)["model"], "fake/fake-2", "row follows configure");
    assert_eq!(
        c.row(&id)["thinking"],
        "high",
        "row carries the thinking level"
    );
    let listed = c.ok("agents.list", json!({}));
    let listed = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(
        listed["model"], "fake/fake-2",
        "agents.list follows configure"
    );

    c.ok("agents.stop", json!({"id":id,"mode":"park"}));
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert!(wait(|| w.launches().len() > 1), "resumed launch");
    assert_eq!(option(&w.launches()[1], "--model"), "fake/fake-2");
    assert_eq!(option(&w.launches()[1], "--thinking"), "high");

    c.begin(&id, false);
    assert!(wait(|| w.launches().len() > 2), "attached launch");
    assert_eq!(option(&w.launches()[2], "--model"), "fake/fake-2");
    assert_eq!(option(&w.launches()[2], "--thinking"), "high");
    w.finish(&id);
    c.completed(&id);
}

#[test]
fn default_inherit_masks_a_stale_daemon_startup_snapshot_on_every_launch() {
    let mut w = World::new();
    w.start_with_mcp_snapshot(Some("stale-daemon-startup-snapshot"));
    let mut c = w.client();
    let id = c.spawn_named(&w.path("work"), "seed", "inherit");
    c.idle(&id);
    assert!(wait(|| !w.launches().is_empty()), "initial launch");
    c.ok("agents.stop", json!({"id":id,"mode":"park"}));
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert!(wait(|| w.launches().len() > 1), "resumed launch");

    c.begin(&id, false);
    assert!(wait(|| w.launches().len() > 2), "attached launch");
    w.finish(&id);
    c.completed(&id);
    assert!(wait(|| w.launches().len() > 3), "post-attach launch");

    for launch in w.launches() {
        let argv = launch["argv"].as_array().unwrap();
        assert!(!argv.iter().any(|arg| arg == "--mcp"), "{argv:?}");
        assert_eq!(
            launch["mcpSnapshot"].as_str(),
            Some(""),
            "an absent dispatch snapshot must mask demid's startup environment on every launch",
        );
    }
}

#[test]
fn handoff_detach_exit_hydrate_and_no_task_replay() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn_worker_env(&w.path("work"), "seed", json!({}));
    c.idle(&id);
    let result = c.begin(&id, false);
    assert_eq!(result["unsetEnv"], json!(["ZMX_SESSION"]));
    assert_eq!(result["env"]["ZMX_DIR"], json!(w.path("rt/zmx")));
    assert_eq!(c.begin(&id, false)["leaseId"], result["leaseId"]);
    for method in [
        "agents.send",
        "agents.resume",
        "agents.interrupt",
        "agents.stop",
    ] {
        assert!(c.request(method,json!({"id":id,"text":"competing","mode":if method=="agents.stop" {"park"} else {"auto"}})).is_err(),"{method}");
    }
    // Run the exact host argv with its env/unsetEnv and inherited terminal.
    let args = result["argv"].as_array().unwrap();
    let mut host = w.cmd(args[0].as_str().unwrap());
    host.args(args[1..].iter().map(|s| s.as_str().unwrap()))
        .env("HOME", w.path("home"));
    for (k, v) in result["env"].as_object().unwrap() {
        host.env(k, v.as_str().unwrap());
    }
    for k in result["unsetEnv"].as_array().unwrap() {
        host.env_remove(k.as_str().unwrap());
    }
    assert!(host.status().unwrap().success());
    assert_eq!(
        c.ok("attach.end", json!({"id":id,"leaseId":result["leaseId"]}))["state"],
        "attached"
    );
    assert!(
        c.request("attach.end", json!({"id":id,"leaseId":"stale"}))
            .is_err()
    );
    w.finish(&id);
    c.completed(&id);
    assert!(wait(|| {
        let t = c.messages(&id);
        t.contains("ok: seed") && t.contains("attached reply")
    }));
    c.ok("agents.send", json!({"id":id,"text":"after"}));
    c.idle(&id);
    assert!(wait(|| c.messages(&id).contains("ok: after")));
    for l in w.launches() {
        let argv = l["argv"].as_array().unwrap();
        let extension = argv.iter().position(|a| a == "--extension").unwrap();
        let path = argv[extension + 1].as_str().unwrap();
        assert!(
            Path::new(path).is_file(),
            "missing installed extension: {path}"
        );
        assert!(argv.iter().any(|a| a == "--session-dir"));
    }
    let log =
        fs::read_to_string(w.path(&format!("home/state/demi/agents/{id}/events.2.log"))).unwrap();
    assert!(!log.contains("\"message\":\"seed\""));
    assert!(!log.contains("Demi: your previous turn"));
}

#[test]
fn restart_while_attached_and_exit_while_daemon_down() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn_worker_env(&w.path("work"), "seed", json!({}));
    c.idle(&id);
    let a = c.begin(&id, false);
    w.restart();
    let mut c = w.client();
    assert_eq!(c.begin(&id, false)["leaseId"], a["leaseId"]);
    assert!(c.request("agents.resume", json!({"id":id})).is_err());
    assert_eq!(c.row(&id)["lifecycle"]["state"], "attached");
    w.kill_daemon();
    w.finish(&id);
    assert!(wait(|| w.path("rt/zmx").read_dir().unwrap().all(|e| e
        .unwrap()
        .path()
        .extension()
        .is_none_or(|x| x != "json"))));
    w.start();
    let mut c = w.client();
    c.completed(&id);
    assert!(
        wait(|| c.messages(&id).contains("attached reply")),
        "{}",
        w.daemon_logs()
    );
    assert_eq!(w.launches().len(), 3, "one RPC, one TUI, one idle RPC");
}

#[test]
fn waits_without_blocking_daemon_and_force_cancels_a_dialog() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let task = format!(
        "fake:{}",
        json!({"reply":"slow response","chunks":3,"delay_ms":250})
    );
    let id = c.spawn_worker_env(&w.path("work"), &task, json!({}));
    assert!(wait(|| c.row(&id)["status"] == "thinking"));
    let mut other = w.client();
    let copy = id.clone();
    let started = Instant::now();
    let join = std::thread::spawn(move || other.begin(&copy, false));
    assert!(wait(|| c.state(&id)["state"] == "releasing"));
    assert_eq!(c.ok("daemon.status", json!({}))["agents"], 1);
    assert!(
        c.request("agents.send", json!({"id":id,"text":"no race"}))
            .is_err()
    );
    join.join().unwrap();
    assert!(started.elapsed() > Duration::from_millis(250));
    w.finish(&id);
    c.completed(&id);
    let task = format!(
        "fake:{}",
        json!({"tools":[{"name":"ask_user_question","args":{},"result":"answered","ask":{"method":"select","title":"Pick","options":["a","b"]}}],"reply":"done"})
    );
    let id2 = c.spawn_worker_env(&w.path("work"), &task, json!({}));
    assert!(wait(|| c.row(&id2)["status"] == "waiting_input"));
    let start = Instant::now();
    c.begin(&id2, true);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(c.ok("requests.list", json!({"agentId":id2})), json!([]));
    w.finish(&id2);
    c.completed(&id2);
}

#[test]
fn creation_failure_is_recoverable_and_probe_failure_is_fail_closed() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn_worker_env(&w.path("work"), "seed", json!({}));
    c.idle(&id);
    fs::write(w.path("home/zmx-fail"), "").unwrap();
    assert!(c.request("attach.begin", json!({"id":id})).is_err());
    let failed = c.state(&id);
    assert_eq!(failed["state"], "failed");
    assert_eq!(c.row(&id)["lifecycle"]["state"], "parked");
    fs::remove_file(w.path("home/zmx-fail")).unwrap();
    let a = c.begin(&id, false);
    assert_ne!(a["leaseId"], failed["leaseId"]);
    fs::write(w.path("home/zmx-list-fail"), "").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(c.request("agents.resume", json!({"id":id})).is_err());
    assert_eq!(c.state(&id)["state"], "attached");
    fs::remove_file(w.path("home/zmx-list-fail")).unwrap();
    w.finish(&id);
    c.completed(&id);
}

/// Switching sessions while attached is unsupported: Demi continues the
/// session it launched, and work in the other session is not shown.
#[test]
fn a_session_switch_while_attached_is_not_followed() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let other = w.path("elsewhere/other.jsonl");
    let id = c.spawn_worker_env(&w.path("work"), "seed", json!({"DEMI_TEST_SWITCH":other}));
    c.idle(&id);
    c.begin(&id, false);
    w.finish(&id);
    c.completed(&id);
    assert!(other.is_file());
    let launches = w.launches();
    assert_eq!(launches.len(), 3);
    for l in &launches {
        let argv = l["argv"].as_array().unwrap();
        let at = argv.iter().position(|v| v == "--session").unwrap();
        assert!(
            argv[at + 1]
                .as_str()
                .unwrap()
                .ends_with(&format!("{id}.jsonl"))
        );
    }
    assert!(c.state(&id)["notice"].is_null(), "{}", c.state(&id));
    let t = c.messages(&id);
    assert!(
        t.contains("ok: seed") && !t.contains("attached reply"),
        "{t}"
    );
    c.ok("agents.send", json!({"id":id,"text":"after"}));
    c.idle(&id);
    assert!(wait(|| c.messages(&id).contains("ok: after")));
}

#[test]
fn immediate_attach_waits_for_a_prompt_not_yet_consumed_by_pi() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn_worker_env(
        &w.path("work"),
        "must finish before EOF",
        json!({"DEMI_TEST_INPUT_DELAY":"0.3"}),
    );
    assert!(wait(|| c.row(&id)["lifecycle"]["state"] == "running"));
    c.begin(&id, false);
    assert!(c.messages(&id).contains("ok: must finish before EOF"));
    w.finish(&id);
    c.completed(&id);
}

#[test]
fn async_prompt_preflight_must_finish_before_attach_releases_stdin() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn_worker_env(
        &w.path("work"),
        "async preflight work",
        json!({"DEMI_TEST_PREFLIGHT":"2"}),
    );
    assert!(wait(|| w.path(&format!("home/preflight-{id}")).exists()));
    let start = Instant::now();
    c.begin(&id, false);
    let transcript = c.messages(&id);
    assert!(
        transcript.contains("ok: async preflight work"),
        "{transcript}"
    );
    assert!(start.elapsed() > Duration::from_secs(1));
    w.finish(&id);
    c.completed(&id);
    assert_eq!(
        c.messages(&id).matches("ok: async preflight work").count(),
        1
    );
    assert_eq!(w.launches().len(), 3);
    let log =
        fs::read_to_string(w.path(&format!("home/state/demi/agents/{id}/events.1.log"))).unwrap();
    let prompt = log.find("\"type\":\"prompt\"").expect("prompt input");
    let receipt = log.find("\"command\":\"prompt\"").expect("prompt receipt");
    assert_eq!(
        log[prompt..receipt]
            .matches("\"type\":\"get_state\"")
            .count(),
        0,
        "no idle sample is polled while the prompt awaits its receipt: {log}"
    );
    // One launch-time state probe (model/thinking for the row) may precede it.
    assert!(log.matches("\"type\":\"get_state\"").count() <= 4, "{log}");
    assert_eq!(
        log.matches("\"message\":\"async preflight work\"").count(),
        1
    );
}

#[test]
fn restart_midstream_after_completed_attach_keeps_the_whole_reply() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn_worker_env(&w.path("work"), "seed", json!({}));
    c.idle(&id);
    c.begin(&id, false);
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    w.finish(&id);
    c.completed(&id);
    let reply = format!("BEGIN-PREFIX{}END-SUFFIX", "-middle-".repeat(50));
    let task = format!("fake:{}", json!({"reply":reply,"chunks":30,"delay_ms":100}));
    c.ok("agents.send", json!({"id":id,"text":task}));
    assert!(wait(|| {
        assistant_messages(&c.ok("transcript.get", json!({"id":id})))
            .iter()
            .any(|t| t.starts_with("BEGIN-PREFIX"))
    }));
    w.restart();
    let mut c = w.client();
    assert!(wait(|| {
        assistant_messages(&c.ok("transcript.get", json!({"id":id})))
            .iter()
            .any(|t| t.ends_with("END-SUFFIX"))
    }));
    c.idle(&id);
    let finished = c.ok("transcript.get", json!({"id":id}));
    assert_eq!(
        assistant_messages(&finished),
        ["ok: seed", "attached reply", &reply]
    );
    assert_eq!(w.launches().len(), 3, "restart must reuse the live RPC");
    let log =
        fs::read_to_string(w.path(&format!("home/state/demi/agents/{id}/events.2.log"))).unwrap();
    assert_eq!(
        log.matches("\"type\":\"get_entries\"").count(),
        1,
        "reuse the logged hydration boundary"
    );
    assert_eq!(
        log.matches("\"type\":\"prompt\"").count(),
        1,
        "never replay the task"
    );
    assert!(!log.contains("Demi: your previous turn"));
    // A second restart reconstructs exactly the same snapshot and merged chunks.
    w.restart();
    let mut c = w.client();
    assert_eq!(
        c.ok("transcript.get", json!({"id":id}))["entries"],
        finished["entries"]
    );
}

#[test]
fn late_failed_zmx_create_cannot_race_an_rpc_writer() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn_worker_env(&w.path("work"), "seed", json!({}));
    c.idle(&id);
    fs::write(w.path("home/zmx-late"), "").unwrap();
    assert!(c.request("attach.begin", json!({"id":id})).is_err());
    assert_eq!(c.state(&id)["state"], "failed");
    w.restart();
    let mut c = w.client();
    c.ok("agents.send", json!({"id":id,"text":"RPC owns the fence"}));
    assert!(wait(|| c.messages(&id).contains("ok: RPC owns the fence")));
    fs::write(w.path("home/start-late"), "").unwrap();
    assert!(wait(|| w.path("home/late-finished").exists()));
    assert!(!w.path(&format!("home/attached-{id}")).exists());
    assert_eq!(w.launches().len(), 2, "late zmx wrapper must not start Pi");
    assert_eq!(c.row(&id)["lifecycle"]["state"], "running");
}

#[test]
fn restart_during_release_keeps_waiting_under_the_persisted_lease() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let reply = "very slow ".repeat(20);
    let task = format!(
        "fake:{}",
        json!({"reply":reply.trim_end(),"chunks":20,"delay_ms":150})
    );
    let id = c.spawn_worker_env(&w.path("work"), &task, json!({}));
    assert!(wait(|| c.row(&id)["status"] == "thinking"));
    let mut pending = w.client();
    writeln!(
        pending.w,
        "{}",
        json!({"jsonrpc":"2.0","id":99,"method":"attach.begin","params":{"id":id}})
    )
    .unwrap();
    assert!(wait(|| c.state(&id)["state"] == "releasing"));
    let lease = c.state(&id)["leaseId"].clone();
    w.restart();
    let mut c = w.client();
    // Still waiting: the busy turn is never cut off by closing stdin.
    assert_eq!(c.state(&id)["state"], "releasing");
    assert!(
        c.request("agents.send", json!({"id":id,"text":"no"}))
            .is_err()
    );
    assert!(
        wait(|| c.state(&id)["state"] == "attached"),
        "{}",
        w.daemon_logs()
    );
    assert_eq!(c.begin(&id, false)["leaseId"], lease);
    let said = assistant_messages(&c.ok("transcript.get", json!({"id":id}))).concat();
    assert_eq!(said, reply.trim_end(), "the whole turn finished first");
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    assert_eq!(
        w.launches().len(),
        2,
        "one RPC, then the TUI the owner asked for"
    );
    w.finish(&id);
    c.completed(&id);
}

#[test]
fn attach_end_reports_the_exit_and_release_ends_a_stuck_lease() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn_worker_env(&w.path("work"), "seed", json!({"DEMI_TEST_TUI_EXIT":"3"}));
    c.idle(&id);
    let a = c.begin(&id, false);
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    let lease = json!({"id":id,"leaseId":a["leaseId"]});
    // The interactive harness holds the lock, so the lease is not stuck.
    let refused = c.request("attach.release", json!({"id":id})).unwrap_err();
    assert!(refused.to_string().contains("lock"), "{refused}");
    w.finish(&id);
    assert!(wait(|| !w
        .path(&format!(
            "rt/zmx/{}.json",
            a["zmxSession"].as_str().unwrap()
        ))
        .exists()));
    // No 250 ms tick in between: attach.end observes the exit itself.
    let state = c.ok("attach.end", lease.clone())["state"].clone();
    assert!(state == "resuming" || state == "completed", "{state}");
    c.completed(&id);
    let receipt = w.path(&format!(
        "home/state/demi/agents/{id}/attach.{}.exit",
        a["leaseId"].as_str().unwrap()
    ));
    let receipt: Value = serde_json::from_str(&fs::read_to_string(receipt).unwrap()).unwrap();
    assert_eq!(receipt["code"], 3);
    assert!(
        c.request("attach.release", json!({"id":id})).is_err(),
        "nothing to release"
    );

    // A zmx that can no longer be listed leaves the lease stuck after Pi quits.
    for f in ["finish", "attached"] {
        fs::remove_file(w.path(&format!("home/{f}-{id}"))).unwrap();
    }
    let b = c.begin(&id, false);
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    fs::write(w.path("home/zmx-list-fail"), "").unwrap();
    w.finish(&id);
    assert!(wait(|| !w
        .path(&format!(
            "rt/zmx/{}.json",
            b["zmxSession"].as_str().unwrap()
        ))
        .exists()));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(c.state(&id)["state"], "attached");
    assert!(
        c.request("agents.send", json!({"id":id,"text":"no"}))
            .is_err()
    );
    // A listed zmx session also blocks release, independently of the flock.
    let listed = w.path(&format!(
        "rt/zmx/{}.json",
        b["zmxSession"].as_str().unwrap()
    ));
    fs::write(
        &listed,
        json!({"name":b["zmxSession"], "pid":0}).to_string(),
    )
    .unwrap();
    fs::remove_file(w.path("home/zmx-list-fail")).unwrap();
    let refused = c.request("attach.release", json!({"id":id})).unwrap_err();
    assert!(refused.to_string().contains("zmx session"), "{refused}");
    fs::write(w.path("home/zmx-list-fail"), "").unwrap();
    fs::remove_file(listed).unwrap();
    let released = c.ok("attach.release", json!({"id":id}));
    assert_eq!(released["state"], "failed");
    assert_eq!(c.row(&id)["lifecycle"]["state"], "parked");
    fs::remove_file(w.path("home/zmx-list-fail")).unwrap();
    c.ok("agents.send", json!({"id":id,"text":"back"}));
    assert!(wait(|| c.messages(&id).contains("ok: back")));
}

#[test]
fn default_wait_keeps_an_open_dialog_answerable() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let task = format!(
        "fake:{}",
        json!({"tools":[{"name":"ask_user_question","args":{},"result":"answered","ask":{"method":"select","title":"Pick","options":["a","b"]}}],"reply":"done"})
    );
    let id = c.spawn_worker_env(&w.path("work"), &task, json!({}));
    assert!(wait(|| c.row(&id)["status"] == "waiting_input"));
    let mut pending = w.client();
    let copy = id.clone();
    let join = std::thread::spawn(move || pending.begin(&copy, false));
    assert!(wait(|| c.state(&id)["state"] == "releasing"));
    let req = c.ok("requests.list", json!({"agentId":id}))[0]["id"].clone();
    c.ok("requests.respond", json!({"requestId":req,"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"a"}}}}));
    join.join().unwrap();
    w.finish(&id);
    c.completed(&id);
    assert!(wait(|| c.messages(&id).contains("done")));
}

#[test]
fn interrupt_ends_a_default_attach_wait() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let reply = "word ".repeat(300);
    let task = format!(
        "fake:{}",
        json!({"reply":reply,"chunks":300,"delay_ms":200})
    );
    let id = c.spawn_worker_env(&w.path("work"), &task, json!({}));
    assert!(wait(|| c.row(&id)["status"] == "thinking"));
    let mut pending = w.client();
    let copy = id.clone();
    // The turn takes a minute; begin's read deadline is WAIT.
    let join = std::thread::spawn(move || pending.begin(&copy, false));
    assert!(wait(|| c.state(&id)["state"] == "releasing"));
    c.ok("agents.interrupt", json!({"id":id}));
    let result = join.join().unwrap();
    assert_eq!(result["leaseId"], c.state(&id)["leaseId"]);
    assert!(c.request("agents.interrupt", json!({"id":id})).is_err());
    w.finish(&id);
    c.completed(&id);
    let said = assistant_messages(&c.ok("transcript.get", json!({"id":id}))).concat();
    assert!(said.len() < reply.len(), "{said}");
}

fn delivery_bridge(w: &World, id: &str) -> Client {
    let mut c = Client::connect(&w.path("rt/demid.sock"));
    c.ok(
        "hello",
        json!({"client":"bridge","protocolVersion":PROTOCOL_VERSION,"agentId":id}),
    );
    c
}
fn bridge_claim(c: &mut Client, kind: &str) -> Value {
    loop {
        let value = c.note().expect("bridge claim");
        if value["method"] == "bridge.claim" && value["params"]["kind"] == kind {
            let claim = value["params"].clone();
            assert!(
                claim["token"]
                    .as_str()
                    .is_some_and(|token| !token.is_empty())
            );
            assert!(claim["text"].is_string());
            return claim;
        }
    }
}
fn delivery_claim(c: &mut Client) -> Value {
    bridge_claim(c, "deliveries")
}
fn request_claim(c: &mut Client) -> Value {
    bridge_claim(c, "requests")
}
fn assert_ack_refused(c: &mut Client, token: &str, message: &str) {
    let error = c
        .request("bridge.ack", json!({"token":token}))
        .expect_err("ack should be refused");
    assert_eq!(error["code"], 1);
    assert_eq!(error["message"], message);
}

#[test]
fn attached_result_without_bridge_waits_until_lease_returns() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = c.spawn_worker_env(&w.path("work"), "parent", json!({}));
    c.idle(&parent);
    let mut bridge = delivery_bridge(&w, &parent);
    let child = bridge.spawn_worker_env(
        &w.path("work"),
        "fake:{\"reply\":\"pending result\",\"chunks\":20,\"delay_ms\":50}",
        json!({}),
    );
    drop(bridge);
    c.begin(&parent, false);
    c.idle(&child);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!c.messages(&parent).contains("<agent-result"));
    w.finish(&parent);
    c.completed(&parent);
    assert!(wait(|| c.messages(&parent).contains("<agent-result")
        && c.messages(&parent).contains("pending result")));
}

#[test]
fn attached_bridge_disconnect_and_daemon_restart_reoffer_until_ack() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = c.spawn_worker_env(&w.path("work"), "parent", json!({}));
    c.idle(&parent);
    let mut bridge = delivery_bridge(&w, &parent);
    let child = bridge.spawn_worker_env(
        &w.path("work"),
        "fake:{\"reply\":\"attached result\",\"chunks\":20,\"delay_ms\":50}",
        json!({}),
    );
    c.begin(&parent, false);
    let first = delivery_claim(&mut bridge);
    assert_eq!(first["kind"], "deliveries");
    let row = sql(
        &w,
        &format!("SELECT id,parent_id,payload FROM deliveries WHERE worker_id='{child}'"),
    )[0]
    .clone();
    let result: demi_protocol::delivery::AgentResult =
        serde_json::from_str(row[2].as_str().unwrap()).unwrap();
    let typed = demi_protocol::delivery::Delivery {
        id: row[0].as_str().unwrap().into(),
        worker_id: result.id,
        worker_name: result.name,
        parent_id: row[1].as_str().map(Into::into),
        turn: result.turn,
        status: result.status,
        text: result.text,
        truncated: result.truncated,
        error: result.error,
        usage: result.usage,
        owner_prompt: result.owner_prompt,
        settled_at: result.settled_at,
    };
    assert_eq!(
        first["text"],
        demi_protocol::envelope::format_results(&[typed]),
        "bridge result bytes come from the shared Rust envelope renderer"
    );
    assert!(
        !c.messages(&parent).contains("<agent-result"),
        "daemon must not write an attached session"
    );
    assert_ack_refused(
        &mut c,
        first["token"].as_str().unwrap(),
        "only a live bridge may acknowledge claims",
    );
    let mut foreign = delivery_bridge(&w, &parent);
    assert_ack_refused(
        &mut foreign,
        first["token"].as_str().unwrap(),
        "unknown, stale or foreign bridge claim token",
    );
    drop(foreign);
    drop(bridge);
    let mut bridge = delivery_bridge(&w, &parent);
    let second = delivery_claim(&mut bridge);
    assert_eq!(second["text"], first["text"], "disconnect reoffers payload");
    assert_ne!(
        second["token"], first["token"],
        "reoffer gets a fresh token"
    );
    assert_ack_refused(
        &mut bridge,
        first["token"].as_str().unwrap(),
        "unknown, stale or foreign bridge claim token",
    );
    drop(bridge);

    w.restart();
    c = w.client();
    let mut bridge = delivery_bridge(&w, &parent);
    let third = delivery_claim(&mut bridge);
    assert_eq!(
        third["text"], first["text"],
        "daemon restart reoffers claim"
    );
    assert_ne!(third["token"], second["token"]);
    assert_ne!(third["token"], first["token"]);
    assert_ack_refused(
        &mut bridge,
        second["token"].as_str().unwrap(),
        "unknown, stale or foreign bridge claim token",
    );
    let token = third["token"].as_str().unwrap().to_owned();
    bridge.ok("bridge.ack", json!({"token":token}));
    assert_ack_refused(
        &mut bridge,
        &token,
        "unknown, stale or foreign bridge claim token",
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        c.ok("agents.wait", json!({"ids":[child],"timeoutMs":0}))["deliveries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    w.finish(&parent);
    c.completed(&parent);
    assert!(
        !c.messages(&parent).contains("<agent-result"),
        "acked bridge batch must not be pushed headlessly again"
    );
}

#[test]
fn attached_request_push_reoffers_until_bridge_ack_then_stops_after_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = c.id("director.ensure", json!({}));
    c.idle(&parent);
    let mut bridge = delivery_bridge(&w, &parent);
    c.begin(&parent, false);

    let task = format!(
        "fake:{}",
        json!({"tools":[{"name":"ask_user_question","args":{},"result":"answered","ask":{"method":"select","title":"Pick","options":["red","blue"]}}],"reply":"thanks"})
    );
    let worker = bridge.spawn(&w.path("work"), &task);
    assert!(wait(|| c.row(&worker)["status"] == "waiting_input"));

    let first = request_claim(&mut bridge);
    assert_eq!(first["kind"], "requests");
    let request = sql(
        &w,
        &format!("SELECT payload FROM requests WHERE agent_id='{worker}'"),
    )[0][0]
        .as_str()
        .unwrap()
        .to_owned();
    let request: demi_protocol::interaction::InteractionRequest =
        serde_json::from_str(&request).unwrap();
    assert_eq!(
        first["text"],
        demi_protocol::envelope::format_requests(&[demi_protocol::interaction::RoutedRequest {
            request,
            agent_name: "w1".into(),
        }]),
        "bridge request bytes come from the shared Rust envelope renderer"
    );
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1,
        "the owner's inbox remains open while the parent receives its copy"
    );
    assert_ack_refused(
        &mut c,
        first["token"].as_str().unwrap(),
        "only a live bridge may acknowledge claims",
    );
    drop(bridge);

    let mut bridge = delivery_bridge(&w, &parent);
    let second = request_claim(&mut bridge);
    assert_eq!(second["text"], first["text"]);
    assert_ne!(second["token"], first["token"]);
    assert_ack_refused(
        &mut bridge,
        first["token"].as_str().unwrap(),
        "unknown, stale or foreign bridge claim token",
    );
    drop(bridge);

    // Pending bridge claims are memory-reserved only. A daemon restart must
    // reoffer the same still-open request with another connection token.
    w.restart();
    let mut bridge = delivery_bridge(&w, &parent);
    let third = request_claim(&mut bridge);
    assert_eq!(third["text"], first["text"]);
    assert_ne!(third["token"], second["token"]);
    assert_ne!(third["token"], first["token"]);
    assert_ack_refused(
        &mut bridge,
        second["token"].as_str().unwrap(),
        "unknown, stale or foreign bridge claim token",
    );
    let token = third["token"].as_str().unwrap().to_owned();
    bridge.ok("bridge.ack", json!({"token":token}));
    assert_ack_refused(
        &mut bridge,
        &token,
        "unknown, stale or foreign bridge claim token",
    );
    std::thread::sleep(Duration::from_millis(200));
    drop(bridge);

    w.restart();
    c = w.client();
    let mut bridge = delivery_bridge(&w, &parent);
    bridge
        .r
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    let mut line = String::new();
    assert!(
        bridge.r.read_line(&mut line).is_err(),
        "an acknowledged request is not pushed again after daemon restart: {line}"
    );
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );
    w.finish(&parent);
    c.completed(&parent);
}

#[test]
fn partial_bridge_acceptance_keeps_other_kind_pending_for_lease_release() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = c.spawn_worker_env(&w.path("work"), "parent", json!({}));
    c.idle(&parent);
    let mut bridge = delivery_bridge(&w, &parent);
    c.begin(&parent, false);

    let result_worker = bridge.spawn_worker_env(
        &w.path("work"),
        "fake:{\"reply\":\"partial result\"}",
        json!({}),
    );
    let request_task = format!(
        "fake:{}",
        json!({"tools":[{"name":"ask_user_question","args":{},"result":"answered","ask":{"method":"select","title":"Partial","options":["yes","no"]}}],"reply":"thanks"})
    );
    let request_worker = bridge.spawn_worker_env(&w.path("work"), &request_task, json!({}));
    c.idle(&result_worker);
    assert!(wait(|| c.row(&request_worker)["status"] == "waiting_input"));

    let mut claims = Vec::new();
    while claims.len() < 2 {
        let notification = bridge.note().expect("both claim kinds");
        if notification["method"] == "bridge.claim" {
            claims.push(notification["params"].clone());
        }
    }
    let delivery = claims
        .iter()
        .find(|claim| claim["kind"] == "deliveries")
        .unwrap();
    let request = claims
        .iter()
        .find(|claim| claim["kind"] == "requests")
        .unwrap();
    assert_ne!(delivery["token"], request["token"]);

    let delivery_token = delivery["token"].as_str().unwrap().to_owned();
    let request_token = request["token"].as_str().unwrap().to_owned();
    let request_text = request["text"].as_str().unwrap().to_owned();
    bridge.ok("bridge.ack", json!({"token":delivery_token}));
    assert!(wait(|| {
        sql(
            &w,
            &format!("SELECT state FROM deliveries WHERE worker_id='{result_worker}'"),
        )[0][0]
            == "delivered"
    }));
    assert_eq!(
        sql(
            &w,
            &format!(
                "SELECT state FROM request_routes WHERE request_id IN (SELECT id FROM requests WHERE agent_id='{request_worker}')"
            ),
        )[0][0],
        "pending",
        "accepting deliveries must not commit the independent request claim"
    );
    assert_ack_refused(
        &mut bridge,
        &delivery_token,
        "unknown, stale or foreign bridge claim token",
    );
    drop(bridge);

    let mut bridge = delivery_bridge(&w, &parent);
    let reoffered = request_claim(&mut bridge);
    assert_eq!(reoffered["text"], request_text);
    assert_ne!(reoffered["token"], request_token);
    bridge
        .r
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    assert!(
        bridge.note().is_none(),
        "the accepted delivery must not reappear"
    );
    assert_ack_refused(
        &mut bridge,
        &request_token,
        "unknown, stale or foreign bridge claim token",
    );
    drop(bridge);

    // The unaccepted request is still pending when attach ends; it must take
    // the normal headless path while the independently accepted result stays
    // committed, with no stale bridge token surviving the lease.
    w.finish(&parent);
    c.completed(&parent);
    assert!(wait(|| c.messages(&parent).contains("<agent-request")));
    assert!(!c.messages(&parent).contains("<agent-result"));
    assert!(wait(|| {
        sql(
            &w,
            &format!(
                "SELECT state FROM request_routes WHERE request_id IN (SELECT id FROM requests WHERE agent_id='{request_worker}')"
            ),
        )[0][0]
            == "delivered"
    }));
    let mut stale = delivery_bridge(&w, &parent);
    assert_ack_refused(
        &mut stale,
        reoffered["token"].as_str().unwrap(),
        "unknown, stale or foreign bridge claim token",
    );
}

const PI: &str = r#"
import sys,os,json,subprocess,threading,time,pathlib,fcntl
args=sys.argv[2:]; home=pathlib.Path(os.environ['HOME']); ident=os.environ['DEMI_AGENT_ID']
with open(home/'launches','a') as f: f.write(json.dumps({'argv':args,'mcpSnapshot':os.environ.get('PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT')})+'\n')
session=pathlib.Path(args[args.index('--session')+1])
if '--mode' in args:
    child=subprocess.Popen([sys.argv[1],'fake-pi']+args,stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
    lock=threading.Lock()
    def emit(s):
        with lock: sys.stdout.write(s); sys.stdout.flush()
    def pump():
        for line in child.stdout: emit(line)
    thread=threading.Thread(target=pump); thread.start()
    input_lock=threading.Lock()
    def forward(line):
        with input_lock: child.stdin.write(line); child.stdin.flush()
    def preflight(line):
        (home/('preflight-'+ident)).touch()
        time.sleep(float(os.environ['DEMI_TEST_PREFLIGHT']))
        forward(line)
    time.sleep(float(os.environ.get('DEMI_TEST_INPUT_DELAY','0')))
    for line in sys.stdin:
        r=json.loads(line)
        if r['type']=='prompt' and os.environ.get('DEMI_TEST_PREFLIGHT'):
            # Like Pi RPC, await input/auth preflight independently of get_state.
            # EOF disposes the runtime, rather than waiting for an unaccepted prompt.
            threading.Thread(target=preflight,args=(line,),daemon=True).start()
        else: forward(line)
    child.stdin.close(); child.wait(); thread.join()
else:
    assert 'ZMX_SESSION' not in os.environ
    assert 'DEMI_HEADLESS' not in os.environ
    # demi attach-exec holds shim.lock for the whole interactive run, so no
    # RPC shim can start beside it (and none was still running before).
    with open(home/'state/demi/agents'/ident/'shim.lock','a') as f:
        try: fcntl.flock(f,fcntl.LOCK_EX|fcntl.LOCK_NB); sys.exit('shim.lock was not held')
        except BlockingIOError: pass
    import signal
    assert signal.getsignal(signal.SIGINT) is signal.default_int_handler, 'SIGINT must not be ignored'
    # DEMI_TEST_SWITCH: the owner moved to another session file (/new, /resume).
    target=pathlib.Path(os.environ.get('DEMI_TEST_SWITCH',str(session)))
    target.parent.mkdir(parents=True,exist_ok=True)
    records=[json.loads(l) for l in target.read_text().splitlines()] if target.exists() else []
    parent=next((r['id'] for r in reversed(records) if r.get('type')!='session'),None)
    with open(target,'a') as f:
        if not records: f.write(json.dumps({'type':'session','version':3,'id':'interactive','timestamp':'2026-01-01T00:00:00.000Z'})+'\n')
        for role,text in [('user','attached user'),('assistant','attached reply')]:
            ident_entry=str(time.time_ns())
            f.write(json.dumps({'type':'message','id':ident_entry,'parentId':parent,'timestamp':'2026-01-01T00:00:00.000Z','message':{'role':role,'content':[{'type':'text','text':text}]}})+'\n')
            parent=ident_entry
    (home/('attached-'+ident)).touch()
    while not (home/('finish-'+ident)).exists(): time.sleep(.025)
    sys.exit(int(os.environ.get('DEMI_TEST_TUI_EXIT','0')))
"#;
const ZMX: &str = r#"
import sys,os,json,pathlib,subprocess,time
assert 'ZMX_SESSION' not in os.environ
root=pathlib.Path(os.environ['ZMX_DIR']); root.mkdir(parents=True,exist_ok=True)
assert root.name=='zmx'
a=sys.argv[1:]; home=pathlib.Path(os.environ['HOME'])
if a[0]=='__late':
    while not (home/'start-late').exists(): time.sleep(.025)
    subprocess.run([sys.executable,__file__,'__watch']+a[1:])
    (home/'late-finished').touch()
elif a[0]=='__watch':
    name=a[1]; state=root/(name+'.json')
    child=subprocess.Popen(a[2:])
    state.write_text(json.dumps({'name':name,'pid':os.getpid(),'child':child.pid}))
    child.wait(); state.unlink(missing_ok=True)
elif a[0]=='list':
    if (home/'zmx-list-fail').exists(): sys.exit(3)
    for p in root.glob('*.json'):
        r=json.loads(p.read_text()); print('name='+r['name']+' pid='+str(r['pid'])+' clients=0')
elif a[0]=='attach':
    if '--labels' not in a: sys.exit(0) # foreground client detached, NOT interactive exit
    if (home/'zmx-fail').exists(): print('injected create failure',file=sys.stderr); sys.exit(4)
    assert a[2].startswith('demi_agent=')
    import sqlite3
    db=sqlite3.connect(home/'state/demi/demi.db')
    payload=json.loads(db.execute('SELECT payload FROM attach_leases ORDER BY rowid DESC LIMIT 1').fetchone()[0])
    assert payload['status']['state']=='attached', 'lease intent must exist before zmx create'
    db.close()
    name=a[3]
    if (home/'zmx-late').exists():
        subprocess.Popen([sys.executable,__file__,'__late',name]+a[4:],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
        sys.exit(4)
    subprocess.Popen([sys.executable,__file__,'__watch',name]+a[4:],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
    for _ in range(500):
        if (root/(name+'.json')).exists(): break
        time.sleep(.01)
    else: sys.exit(5)
else: sys.exit(2)
"#;
