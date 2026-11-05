//! Ticket 12: real daemon + shim + scripted fake Pi, with a fake interactive
//! host and fake zmx. No credentials, network, terminal, or owner's HOME.
use demi_protocol::PROTOCOL_VERSION;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;
const BIN: &str = env!("CARGO_BIN_EXE_demi-it");
const WAIT: Duration = Duration::from_secs(15);

struct World {
    dir: TempDir,
    daemon: Option<Child>,
    starts: u32,
}
impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for p in ["home", "work"] {
            fs::create_dir(dir.path().join(p)).unwrap();
        }
        fs::write(dir.path().join("pi.py"), PI).unwrap();
        fs::write(dir.path().join("zmx.py"), ZMX).unwrap();
        fs::write(dir.path().join("jj.toml"), "").unwrap();
        Self {
            dir,
            daemon: None,
            starts: 0,
        }
    }
    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }
    fn start(&mut self) {
        self.start_with_mcp_snapshot(None);
    }
    fn start_with_mcp_snapshot(&mut self, snapshot: Option<&str>) {
        self.starts += 1;
        let home = self.path("home");
        let mut cmd = Command::new(BIN);
        cmd.arg("daemon")
            .current_dir(self.path("work"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("DEMI_RUNTIME_DIR", self.path("rt"))
            .env("JJ_CONFIG", self.path("jj.toml"))
            .env("ZMX_SESSION", "owner-parent-must-not-leak")
            .env("DEMI_SHIM_COMMAND", json!([BIN, "shim"]).to_string())
            .env(
                "DEMI_PI_COMMAND",
                json!(["python3", self.path("pi.py"), BIN]).to_string(),
            )
            .env(
                "DEMI_ZMX_COMMAND",
                json!(["python3", self.path("zmx.py")]).to_string(),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(self.path(&format!("daemon-{}.log", self.starts))).unwrap());
        if let Some(snapshot) = snapshot {
            cmd.env("PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT", snapshot);
        }
        self.daemon = Some(cmd.spawn().unwrap());
        assert!(
            wait(|| UnixStream::connect(self.path("rt/demid.sock")).is_ok()),
            "{}",
            self.logs()
        );
    }
    fn logs(&self) -> String {
        (1..=self.starts)
            .map(|n| fs::read_to_string(self.path(&format!("daemon-{n}.log"))).unwrap_or_default())
            .collect()
    }
    fn kill(&mut self) {
        if let Some(mut p) = self.daemon.take() {
            p.kill().unwrap();
            p.wait().unwrap();
        }
    }
    fn client(&self) -> Client {
        Client::new(&self.path("rt/demid.sock"))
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
impl Drop for World {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("daemon logs: {}", self.logs());
            if let Ok(agents) = self.path("home/state/demi/agents").read_dir() {
                for a in agents.flatten() {
                    for n in 1..=3 {
                        if let Ok(log) =
                            fs::read_to_string(a.path().join(format!("stderr.{n}.log")))
                        {
                            eprintln!("harness stderr: {log}");
                        }
                    }
                }
            }
        }
        self.kill();
        let _ = Command::new("pkill")
            .args(["-9", "-f"])
            .arg(self.dir.path())
            .status();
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

fn wait(mut f: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + WAIT;
    while Instant::now() < until {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    f()
}
struct Client {
    r: BufReader<UnixStream>,
    w: UnixStream,
    n: u64,
}
impl Client {
    fn new(path: &Path) -> Self {
        let s = UnixStream::connect(path).unwrap();
        s.set_read_timeout(Some(WAIT)).unwrap();
        let mut c = Self {
            r: BufReader::new(s.try_clone().unwrap()),
            w: s,
            n: 0,
        };
        c.ok(
            "hello",
            json!({"client":"cli", "protocolVersion":PROTOCOL_VERSION}),
        );
        c
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.n += 1;
        writeln!(
            self.w,
            "{}",
            json!({"jsonrpc":"2.0","id":self.n,"method":method,"params":params})
        )
        .unwrap();
        loop {
            let mut line = String::new();
            assert!(self.r.read_line(&mut line).unwrap() > 0);
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == self.n {
                return if v.get("error").is_some() {
                    Err(v["error"].clone())
                } else {
                    Ok(v["result"].clone())
                };
            }
        }
    }
    fn ok(&mut self, method: &str, params: Value) -> Value {
        self.call(method, params)
            .unwrap_or_else(|e| panic!("{method}: {e}"))
    }
    fn spawn(&mut self, w: &World, task: &str, env: Value) -> String {
        self.ok(
            "agents.spawn",
            json!({"task":task,"role":"worker","cwd":w.path("work"),"env":env}),
        )["id"]
            .as_str()
            .unwrap()
            .into()
    }
    fn row(&mut self, id: &str) -> Value {
        self.ok("agents.get", json!({"id":id}))["row"].clone()
    }
    fn idle(&mut self, id: &str) {
        let mut last = Value::Null;
        assert!(
            wait(|| {
                last = self.row(id);
                last["lifecycle"]["state"] == "running" && last["status"] == "idle"
            }),
            "last row: {last}"
        );
    }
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
    fs::create_dir_all(w.path("home/config/demi")).unwrap();
    fs::write(
        w.path("home/config/demi/config.toml"),
        "[limits]\nmax_running = 1\n",
    )
    .unwrap();
    w.start();
    let mut c = w.client();
    let parked = c.spawn(&w, "parked", json!({}));
    c.idle(&parked);
    c.ok("agents.stop", json!({"id":parked,"mode":"park"}));
    // Mid-turn, it holds the only slot (idle workers hold none).
    let active = c.spawn(
        &w,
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
    let error = c.call("attach.begin", json!({"id":parked})).unwrap_err();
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
    let queued = c.spawn(&w, &busy, json!({}));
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
    let cancelled = c.spawn(&w, "not yet launched", json!({}));
    c.ok("agents.stop", json!({"id":cancelled,"mode":"park"}));
    c.ok("agents.stop", json!({"id":queued,"mode":"park"}));
    let error = c.call("attach.begin", json!({"id":cancelled})).unwrap_err();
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
fn mcp_modes_survive_launch_relaunch_and_attach() {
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
        let id = c.ok(
            "agents.spawn",
            json!({
                "task":"seed", "role":"worker", "cwd":w.path("work"), "name":name,
                "mcp":selection,
                "env":{"PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT":supplied_snapshot}
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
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

        for launch in &w.launches()[first..first + 4] {
            let argv = launch["argv"].as_array().unwrap();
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
    let id = c.ok(
        "agents.spawn",
        json!({
            "task":"seed", "role":"worker", "cwd":w.path("work"),
            "model":"fake/fake-1", "thinking":"low"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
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
    let id = c.ok(
        "agents.spawn",
        json!({"task":"seed", "role":"worker", "cwd":w.path("work"), "name":"inherit"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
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
    let id = c.spawn(&w, "seed", json!({}));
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
        assert!(c.call(method,json!({"id":id,"text":"competing","mode":if method=="agents.stop" {"park"} else {"auto"}})).is_err(),"{method}");
    }
    // Run the exact host argv with its env/unsetEnv and inherited terminal.
    let args = result["argv"].as_array().unwrap();
    let mut host = Command::new(args[0].as_str().unwrap());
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
        c.call("attach.end", json!({"id":id,"leaseId":"stale"}))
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
    let id = c.spawn(&w, "seed", json!({}));
    c.idle(&id);
    let a = c.begin(&id, false);
    w.kill();
    w.start();
    let mut c = w.client();
    assert_eq!(c.begin(&id, false)["leaseId"], a["leaseId"]);
    assert!(c.call("agents.resume", json!({"id":id})).is_err());
    assert_eq!(c.row(&id)["lifecycle"]["state"], "attached");
    w.kill();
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
        w.logs()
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
    let id = c.spawn(&w, &task, json!({}));
    assert!(wait(|| c.row(&id)["status"] == "thinking"));
    let mut other = w.client();
    let copy = id.clone();
    let started = Instant::now();
    let join = std::thread::spawn(move || other.begin(&copy, false));
    assert!(wait(|| c.state(&id)["state"] == "releasing"));
    assert_eq!(c.ok("daemon.status", json!({}))["agents"], 1);
    assert!(
        c.call("agents.send", json!({"id":id,"text":"no race"}))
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
    let id2 = c.spawn(&w, &task, json!({}));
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
    let id = c.spawn(&w, "seed", json!({}));
    c.idle(&id);
    fs::write(w.path("home/zmx-fail"), "").unwrap();
    assert!(c.call("attach.begin", json!({"id":id})).is_err());
    let failed = c.state(&id);
    assert_eq!(failed["state"], "failed");
    assert_eq!(c.row(&id)["lifecycle"]["state"], "parked");
    fs::remove_file(w.path("home/zmx-fail")).unwrap();
    let a = c.begin(&id, false);
    assert_ne!(a["leaseId"], failed["leaseId"]);
    fs::write(w.path("home/zmx-list-fail"), "").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(c.call("agents.resume", json!({"id":id})).is_err());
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
    let id = c.spawn(&w, "seed", json!({"DEMI_TEST_SWITCH":other}));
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
    let id = c.spawn(
        &w,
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
    let id = c.spawn(
        &w,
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
    let id = c.spawn(&w, "seed", json!({}));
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
    w.kill();
    w.start();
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
    w.kill();
    w.start();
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
    let id = c.spawn(&w, "seed", json!({}));
    c.idle(&id);
    fs::write(w.path("home/zmx-late"), "").unwrap();
    assert!(c.call("attach.begin", json!({"id":id})).is_err());
    assert_eq!(c.state(&id)["state"], "failed");
    w.kill();
    w.start();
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
    let id = c.spawn(&w, &task, json!({}));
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
    w.kill();
    w.start();
    let mut c = w.client();
    // Still waiting: the busy turn is never cut off by closing stdin.
    assert_eq!(c.state(&id)["state"], "releasing");
    assert!(c.call("agents.send", json!({"id":id,"text":"no"})).is_err());
    assert!(wait(|| c.state(&id)["state"] == "attached"), "{}", w.logs());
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
    let id = c.spawn(&w, "seed", json!({"DEMI_TEST_TUI_EXIT":"3"}));
    c.idle(&id);
    let a = c.begin(&id, false);
    assert!(wait(|| w.path(&format!("home/attached-{id}")).exists()));
    let lease = json!({"id":id,"leaseId":a["leaseId"]});
    // The interactive harness holds the lock, so the lease is not stuck.
    let refused = c.call("attach.release", json!({"id":id})).unwrap_err();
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
        c.call("attach.release", json!({"id":id})).is_err(),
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
    assert!(c.call("agents.send", json!({"id":id,"text":"no"})).is_err());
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
    let refused = c.call("attach.release", json!({"id":id})).unwrap_err();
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
    let id = c.spawn(&w, &task, json!({}));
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
    let id = c.spawn(&w, &task, json!({}));
    assert!(wait(|| c.row(&id)["status"] == "thinking"));
    let mut pending = w.client();
    let copy = id.clone();
    // The turn takes a minute; begin's read deadline is WAIT.
    let join = std::thread::spawn(move || pending.begin(&copy, false));
    assert!(wait(|| c.state(&id)["state"] == "releasing"));
    c.ok("agents.interrupt", json!({"id":id}));
    let result = join.join().unwrap();
    assert_eq!(result["leaseId"], c.state(&id)["leaseId"]);
    assert!(c.call("agents.interrupt", json!({"id":id})).is_err());
    w.finish(&id);
    c.completed(&id);
    let said = assistant_messages(&c.ok("transcript.get", json!({"id":id}))).concat();
    assert!(said.len() < reply.len(), "{said}");
}

fn delivery_bridge(w: &World, id: &str) -> Client {
    let socket = UnixStream::connect(w.path("rt/demid.sock")).unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    let mut c = Client {
        r: BufReader::new(socket.try_clone().unwrap()),
        w: socket,
        n: 0,
    };
    c.ok(
        "hello",
        json!({"client":"bridge","protocolVersion":PROTOCOL_VERSION,"agentId":id}),
    );
    c
}
fn delivery_claim(c: &mut Client) -> Value {
    loop {
        let mut line = String::new();
        assert!(c.r.read_line(&mut line).unwrap() > 0);
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["method"] == "deliveries.claim" {
            return value["params"]["deliveries"].clone();
        }
    }
}
fn request_claim(c: &mut Client) -> Value {
    loop {
        let mut line = String::new();
        assert!(c.r.read_line(&mut line).unwrap() > 0);
        let value: Value = serde_json::from_str(&line).unwrap();
        if value["method"] == "requests.claim" {
            return value["params"]["requests"].clone();
        }
    }
}

#[test]
fn attached_result_without_bridge_waits_until_lease_returns() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = c.spawn(&w, "parent", json!({}));
    c.idle(&parent);
    let mut bridge = delivery_bridge(&w, &parent);
    let child = bridge.spawn(
        &w,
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
    let parent = c.spawn(&w, "parent", json!({}));
    c.idle(&parent);
    let mut bridge = delivery_bridge(&w, &parent);
    let child = bridge.spawn(
        &w,
        "fake:{\"reply\":\"attached result\",\"chunks\":20,\"delay_ms\":50}",
        json!({}),
    );
    c.begin(&parent, false);
    let batch = delivery_claim(&mut bridge);
    assert_eq!(batch[0]["workerId"], child);
    assert!(
        !c.messages(&parent).contains("<agent-result"),
        "daemon must not write an attached session"
    );
    assert!(
        c.call("deliveries.ack", json!({"ids":[batch[0]["id"]]}))
            .is_err(),
        "human cannot ack a bridge batch"
    );
    drop(bridge);
    let mut bridge = delivery_bridge(&w, &parent);
    assert_eq!(
        delivery_claim(&mut bridge),
        batch,
        "disconnect before ack must reoffer"
    );
    w.kill();
    w.start();
    c = w.client();
    let mut bridge = delivery_bridge(&w, &parent);
    assert_eq!(
        delivery_claim(&mut bridge),
        batch,
        "daemon restart must not lose in-flight push"
    );
    bridge.ok("deliveries.ack", json!({"ids":[batch[0]["id"]]}));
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
    let parent = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&parent);
    let mut bridge = delivery_bridge(&w, &parent);
    c.begin(&parent, false);

    let task = format!(
        "fake:{}",
        json!({"tools":[{"name":"ask_user_question","args":{},"result":"answered","ask":{"method":"select","title":"Pick","options":["red","blue"]}}],"reply":"thanks"})
    );
    let worker = bridge.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"task":task}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(wait(|| c.row(&worker)["status"] == "waiting_input"));

    let batch = request_claim(&mut bridge);
    assert_eq!(batch.as_array().unwrap().len(), 1);
    assert_eq!(batch[0]["request"]["agentId"], worker);
    assert_eq!(batch[0]["agentName"], "w1");
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1,
        "the owner's inbox remains open while the parent receives its copy"
    );
    assert!(
        c.call("requests.ack", json!({"ids":[batch[0]["request"]["id"]]}))
            .is_err(),
        "only the attached bridge may acknowledge"
    );
    drop(bridge);

    let mut bridge = delivery_bridge(&w, &parent);
    assert_eq!(
        request_claim(&mut bridge),
        batch,
        "disconnect reoffers the pending request"
    );
    drop(bridge);

    // Pending bridge claims are memory-reserved only. A daemon restart must
    // reoffer the same still-open request until the bridge acknowledges it.
    w.kill();
    w.start();
    let mut bridge = delivery_bridge(&w, &parent);
    assert_eq!(
        request_claim(&mut bridge),
        batch,
        "daemon restart reoffers the pending request"
    );
    let request_id = batch[0]["request"]["id"].clone();
    bridge.ok("requests.ack", json!({"ids":[request_id]}));
    std::thread::sleep(Duration::from_millis(200));
    drop(bridge);

    w.kill();
    w.start();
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
