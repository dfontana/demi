//! demid end to end (M1 ticket 06): the real daemon, shim and fake Pi as
//! separate processes under a temporary HOME and runtime dir. No network,
//! no credentials, nothing of the owner's.

use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use demi_protocol::PROTOCOL_VERSION;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_demi-it");
const WAIT: Duration = Duration::from_secs(15);

struct World {
    tmp: TempDir,
    daemon: Option<Child>,
    starts: u32,
}

impl World {
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("home")).unwrap();
        fs::create_dir(tmp.path().join("work")).unwrap();
        World {
            tmp,
            daemon: None,
            starts: 0,
        }
    }

    fn path(&self, p: &str) -> PathBuf {
        self.tmp.path().join(p)
    }

    fn runtime(&self) -> PathBuf {
        self.path("rt")
    }

    fn env(&self, c: &mut Command) {
        let home = self.path("home");
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("DEMI_RUNTIME_DIR", self.runtime())
            .env("DEMI_SHIM_COMMAND", json!([BIN, "shim"]).to_string())
            .env("DEMI_PI_COMMAND", json!([BIN, "fake-pi"]).to_string());
    }

    fn start(&mut self) {
        self.starts += 1;
        let log = fs::File::create(self.path(&format!("demid.{}.log", self.starts))).unwrap();
        let mut c = Command::new(BIN);
        c.arg("daemon").stdin(Stdio::null()).stderr(log);
        self.env(&mut c);
        self.daemon = Some(c.spawn().unwrap());
        let sock = self.runtime().join("demid.sock");
        assert!(
            wait(|| UnixStream::connect(&sock).is_ok()),
            "daemon did not start: {}",
            self.daemon_log()
        );
    }

    fn daemon_log(&self) -> String {
        (1..=self.starts)
            .map(|n| fs::read_to_string(self.path(&format!("demid.{n}.log"))).unwrap_or_default())
            .collect()
    }

    /// `kill -9`: no cleanup at all.
    fn kill_daemon(&mut self) {
        if let Some(mut d) = self.daemon.take() {
            d.kill().unwrap();
            d.wait().unwrap();
        }
    }

    fn client(&self) -> Client {
        let mut c = Client::connect(&self.runtime().join("demid.sock"));
        c.call(
            "hello",
            json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION}),
        )
        .unwrap();
        c
    }

    fn agent_dir(&self, id: &str) -> PathBuf {
        self.path("home/state/demi/agents").join(id)
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.kill_daemon();
        // Shims and fakes carry the temp path in their arguments.
        let _ = Command::new("pkill")
            .args(["-9", "-f"])
            .arg(self.tmp.path())
            .status();
    }
}

fn wait(mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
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
    next: u64,
    notes: VecDeque<Value>,
}

impl Client {
    fn connect(sock: &Path) -> Client {
        let s = UnixStream::connect(sock).unwrap();
        s.set_read_timeout(Some(WAIT)).unwrap();
        Client {
            w: s.try_clone().unwrap(),
            r: BufReader::new(s),
            next: 0,
            notes: VecDeque::new(),
        }
    }

    fn line(&mut self) -> Option<Value> {
        let mut buf = String::new();
        match self.r.read_line(&mut buf) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&buf).unwrap()),
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.next += 1;
        let id = self.next;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.w.write_all(format!("{req}\n").as_bytes()).unwrap();
        loop {
            let v = self.line().expect("response");
            if v["id"] == id {
                return match v.get("error") {
                    Some(e) => Err(e.clone()),
                    None => Ok(v["result"].clone()),
                };
            }
            self.notes.push_back(v);
        }
    }

    fn ok(&mut self, method: &str, params: Value) -> Value {
        self.call(method, params)
            .unwrap_or_else(|e| panic!("{method}: {e}"))
    }

    fn note(&mut self) -> Option<Value> {
        self.notes.pop_front().or_else(|| self.line())
    }

    fn get(&mut self, id: &str) -> Value {
        self.ok("agents.get", json!({"id": id}))
    }

    fn row(&mut self, id: &str) -> Value {
        self.get(id)["row"].clone()
    }

    fn until(&mut self, id: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        let hit = wait(|| {
            last = self.row(id);
            f(&last)
        });
        assert!(hit, "{what}: last row {last}");
        last
    }

    fn idle(&mut self, id: &str) -> Value {
        self.until(id, "idle", |r| {
            r["lifecycle"]["state"] == "running" && r["status"] == "idle"
        })
    }

    fn spawn(&mut self, cwd: &Path, task: &str) -> String {
        let r = self.ok(
            "agents.spawn",
            json!({"task": task, "role": "worker", "cwd": cwd}),
        );
        r["id"].as_str().unwrap().to_owned()
    }

    fn transcript(&mut self, id: &str) -> Value {
        self.ok("transcript.get", json!({"id": id}))
    }

    /// The text of each message entry, as `(kind, text)`.
    fn messages(&mut self, id: &str) -> Vec<(String, String)> {
        self.transcript(id)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| {
                let u = &e["update"];
                let kind = u["sessionUpdate"].as_str()?;
                let text = u["content"]["text"].as_str()?;
                Some((kind.to_owned(), text.to_owned()))
            })
            .collect()
    }
}

fn fake(turn: Value) -> String {
    format!("fake:{turn}")
}

/// A reply streamed in `chunks` pieces, `ms` apart.
fn slow(reply: &str, chunks: usize, ms: u64) -> String {
    fake(json!({"reply": reply, "chunks": chunks, "delay_ms": ms}))
}

fn ask(method: &str, extra: Value) -> String {
    let mut a = json!({"method": method, "title": "Pick one", "options": ["red", "blue"]});
    for (k, v) in extra.as_object().unwrap() {
        a[k] = v.clone();
    }
    fake(
        json!({"tools": [{"name": "ask_user_question", "args": {}, "result": "answered", "ask": a}],
        "reply": "thanks"}),
    )
}

#[test]
fn spawn_send_stats_and_subscribe_since_a_cursor() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "hello");
    let row = c.idle(&id);
    assert_eq!(row["name"], "w1");
    assert!(
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "ok: hello".into()))
    );
    // Stats are requested once the turn settles.
    c.until(&id, "usage", |r| r["usage"]["input"].as_u64() > Some(0));

    let cursor = c.transcript(&id)["cursor"].clone();
    let mut sub = w.client();
    sub.ok(
        "events.subscribe",
        json!({"ids": [id], "since": {id.clone(): cursor.clone()}}),
    );
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "again"})),
        "sent"
    );
    let mut seen = Vec::new();
    while seen.len() < 50 {
        let n = sub.note().expect("notification");
        if n["method"] != "event" {
            continue;
        }
        let at = &n["params"]["cursor"];
        let key = |c: &Value| (c["launch"].as_u64(), c["seq"].as_u64(), c["idx"].as_u64());
        assert!(key(at) > key(&cursor), "{at} after {cursor}");
        if let Some(prev) = seen.last() {
            assert!(key(at) > key(prev), "strictly increasing");
        }
        seen.push(at.clone());
        let ev = &n["params"]["event"];
        if ev["type"] == "update" && ev["data"]["content"]["text"] == "ok: again" {
            break;
        }
    }
    // Our prompt was logged as an `i` record just before the run it started.
    let first_seq = seen[0]["seq"].as_u64().unwrap();
    let log = fs::read_to_string(w.agent_dir(&id).join("events.1.log")).unwrap();
    let prompt = log
        .lines()
        .find(|l| l.contains("\ti\t") && l.contains("again"))
        .expect("the prompt is in the log");
    let seq: u64 = prompt.split('\t').next().unwrap().parse().unwrap();
    assert!(seq < first_seq, "{prompt}");
}

#[test]
fn daemon_kill_mid_turn_replays_without_duplicates() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(
        &w.path("work"),
        &slow("one two three four five six", 6, 300),
    );
    c.until(&id, "thinking", |r| r["status"] == "thinking");
    assert!(wait(|| !c
        .messages(&id)
        .iter()
        .all(|(k, _)| k != "agent_message_chunk")));
    let before = c.transcript(&id)["cursor"].clone();

    w.kill_daemon();
    // The shim keeps the agent alive and logging while demid is down.
    std::thread::sleep(Duration::from_millis(400));
    w.start();
    let mut c = w.client();
    let row = c.idle(&id);
    assert_eq!(row["lifecycle"]["state"], "running");
    let replies: Vec<_> = c
        .messages(&id)
        .into_iter()
        .filter(|(k, _)| k == "agent_message_chunk")
        .collect();
    assert_eq!(
        replies,
        [(
            "agent_message_chunk".into(),
            "one two three four five six".into()
        )],
        "one merged reply, nothing doubled"
    );
    // A subscriber that saw events up to `before` gets only later ones.
    let mut sub = w.client();
    sub.ok("events.subscribe", json!({"since": {id.clone(): before}}));
    let n = sub.note().unwrap();
    let c0 = &n["params"]["cursor"];
    let b = &before;
    let key = |c: &Value| (c["launch"].as_u64(), c["seq"].as_u64(), c["idx"].as_u64());
    assert!(key(c0) > key(b), "{c0} > {b}");
}

#[test]
fn requests_survive_restart_and_answers_stay_answered() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    let reqs = c.ok("requests.list", json!({}));
    assert_eq!(reqs.as_array().unwrap().len(), 1, "{reqs}");
    let req_id = reqs[0]["id"].clone();

    w.kill_daemon();
    w.start();
    let mut c = w.client();
    let reqs = c.ok("requests.list", json!({"agentId": id}));
    assert_eq!(reqs[0]["id"], req_id, "the request survives the restart");
    assert_eq!(c.row(&id)["openRequests"], 1);

    let answer = json!({"kind": "elicitation", "response": {"action": "accept", "content": {"answer": "blue"}}});
    c.ok(
        "requests.respond",
        json!({"requestId": req_id, "response": answer}),
    );
    let again = c.call(
        "requests.respond",
        json!({"requestId": req_id, "response": answer}),
    );
    assert!(again.is_err(), "a second answer is refused: {again:?}");
    c.idle(&id);
    assert!(
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "thanks".into()))
    );

    // Restart again: the answer is in the log, so nothing reopens.
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    c.idle(&id);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    assert_eq!(c.row(&id)["openRequests"], 0);
}

#[test]
fn dialog_timeouts_expire_the_request() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &ask("confirm", json!({"timeout": 300})));
    c.idle(&id);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    assert_eq!(c.row(&id)["openRequests"], 0);
}

#[test]
fn park_then_send_relaunches_on_the_same_session() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "one");
    c.idle(&id);
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    assert!(wait(|| !w.runtime().join(format!("s/{id}.sock")).exists()));

    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "two"})),
        "relaunched"
    );
    c.idle(&id);
    let msgs = c.messages(&id);
    for want in ["ok: one", "ok: two"] {
        assert!(
            msgs.contains(&("agent_message_chunk".into(), want.into())),
            "{msgs:?}"
        );
    }
    assert!(w.agent_dir(&id).join("events.2.log").exists());
    let session = w
        .path("home/data/demi/pi-sessions")
        .join(&id)
        .join(format!("{id}.jsonl"));
    assert!(session.exists(), "Pi was given its session file");
}

#[test]
fn an_interrupted_turn_resumes_only_on_request_with_the_resume_message() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &slow("a b c d e f g h", 8, 500));
    c.until(&id, "thinking", |r| r["status"] == "thinking");

    // demid and the shim both die; the harness sees stdin EOF and exits.
    w.kill_daemon();
    let mut shim = Client::connect(&w.runtime().join(format!("s/{id}.sock")));
    shim.w.write_all(b"{\"op\":\"status\"}\n").unwrap();
    let st = loop {
        let v = shim.line().unwrap();
        if v.get("op").is_some() {
            break v;
        }
    };
    let (shim_pid, child) = (
        st["shimPid"].as_i64().unwrap(),
        st["childPid"].as_i64().unwrap(),
    );
    kill(Pid::from_raw(shim_pid as i32), Signal::SIGKILL).unwrap();
    assert!(wait(|| kill(Pid::from_raw(child as i32), None).is_err()));

    w.start();
    let mut c = w.client();
    let row = c.row(&id);
    assert_eq!(row["lifecycle"]["state"], "interrupted");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        c.row(&id)["lifecycle"]["state"],
        "interrupted",
        "never resumed by itself"
    );

    c.ok("agents.resume", json!({"id": id}));
    c.idle(&id);
    let msgs = c.messages(&id);
    let resume = msgs.iter().find(|(k, t)| {
        k == "agent_message_chunk" && t.starts_with("ok: Demi: your previous turn was interrupted")
    });
    assert!(resume.is_some(), "{msgs:?}");
}

#[test]
fn one_daemon_per_user_and_hello_comes_first() {
    let mut w = World::new();
    w.start();
    let mut second = Command::new(BIN);
    second.arg("daemon").stderr(Stdio::piped());
    w.env(&mut second);
    let out = second.output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("already running"));

    let sock = w.runtime().join("demid.sock");
    let mut c = Client::connect(&sock);
    assert_eq!(c.call("agents.list", json!({})).unwrap_err()["code"], 2);
    assert_eq!(
        c.call("hello", json!({"client": "cli", "protocolVersion": 999}))
            .unwrap_err()["code"],
        2
    );
    c.ok(
        "hello",
        json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION}),
    );
    assert_eq!(c.ok("agents.list", json!({})), json!([]));
    assert_eq!(c.call("nope", json!({})).unwrap_err()["code"], -32601);
    let st = c.ok("daemon.status", json!({}));
    assert_eq!(st["agents"], 0);
    let mode = |p: &Path| {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    };
    assert_eq!(mode(&sock), 0o600);
    assert_eq!(mode(&w.runtime()), 0o700);
    assert_eq!(mode(&w.path("home/state/demi")), 0o700);
}

impl Client {
    /// Every event a fresh subscriber gets from the ring, until it goes
    /// quiet: `(cursor, event)` pairs.
    fn history(sock: &Path, id: &str) -> Vec<(Value, Value)> {
        let mut c = Client::connect(sock);
        c.ok(
            "hello",
            json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION}),
        );
        let zero = json!({"launch": 0, "seq": 0, "idx": 0});
        c.ok(
            "events.subscribe",
            json!({"ids": [id], "since": {id: zero}}),
        );
        c.r.get_ref()
            .set_read_timeout(Some(Duration::from_millis(400)))
            .unwrap();
        let mut out = Vec::new();
        while let Some(n) = c.note() {
            if n["method"] == "event" {
                out.push((n["params"]["cursor"].clone(), n["params"]["event"].clone()));
            }
        }
        out
    }
}

/// Review finding 1/2: a dialog that timed out and one that was answered
/// replay to exactly the live events, cursors included, however long after
/// the deadlines demid restarts.
#[test]
fn replay_after_deadlines_reproduces_the_live_events() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let timed = json!({"method": "confirm", "title": "Quick?", "timeout": 300});
    let picked = json!({"method": "select", "title": "Pick", "options": ["red", "blue"]});
    let task = fake(json!({"tools": [
        {"name": "ask_user_question", "args": {}, "result": "a", "ask": timed},
        {"name": "ask_user_question", "args": {}, "result": "b", "ask": picked}],
        "reply": "done"}));
    let id = c.spawn(&w.path("work"), &task);
    let req = loop {
        let reqs = c.ok("requests.list", json!({}));
        if let Some(r) = reqs
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["body"]["request"]["message"] == "Pick")
        {
            break r["id"].clone();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let answer = json!({"kind": "elicitation", "response": {"action": "accept", "content": {"answer": "red"}}});
    c.ok(
        "requests.respond",
        json!({"requestId": req, "response": answer}),
    );
    c.idle(&id);
    let sock = w.runtime().join("demid.sock");
    let live = Client::history(&sock, &id);
    let closes: Vec<&Value> = live
        .iter()
        .filter(|(_, e)| e["type"] == "interaction_close")
        .map(|(_, e)| &e["data"]["outcome"])
        .collect();
    assert_eq!(closes, [&json!("expired"), &json!("answered")], "{live:?}");

    for _ in 0..2 {
        w.kill_daemon();
        std::thread::sleep(Duration::from_millis(350));
        w.start();
        w.client().idle(&id);
        assert_eq!(Client::history(&sock, &id), live, "replay == live");
    }
}

/// Review finding 3: a launch that fails doesn't block the next one.
#[test]
fn a_failed_relaunch_does_not_block_the_next() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let dir = w.path("work/gone");
    fs::create_dir(&dir).unwrap();
    let id = c.spawn(&dir, "one");
    c.idle(&id);
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    fs::remove_dir(&dir).unwrap();
    assert!(
        c.call("agents.send", json!({"id": id, "text": "two"}))
            .is_err()
    );
    fs::create_dir(&dir).unwrap();
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "three"})),
        "relaunched"
    );
    c.idle(&id);
    assert!(
        w.agent_dir(&id).join("events.3.log").exists(),
        "launch 2 failed, 3 ran"
    );
}
