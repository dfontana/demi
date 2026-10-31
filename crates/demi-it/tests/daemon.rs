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

#[path = "delivery/mod.rs"]
mod delivery_cases;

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
        fs::write(
            tmp.path().join("jj.toml"),
            "[snapshot]\nauto-update-stale = false\n",
        )
        .unwrap();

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
        c.current_dir(self.path("work"))
            .env_clear()
            .env("JJ_CONFIG", self.path("jj.toml"))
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
        self.start_with_pi(json!([BIN, "fake-pi"]));
    }

    fn start_with_pi(&mut self, command: Value) {
        self.starts += 1;
        let log = fs::File::create(self.path(&format!("demid.{}.log", self.starts))).unwrap();
        let mut c = Command::new(BIN);
        c.arg("daemon").stdin(Stdio::null()).stderr(log);
        self.env(&mut c);
        c.env("DEMI_PI_COMMAND", command.to_string());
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

    fn agent_client(&self, agent_id: &str) -> Client {
        let mut c = Client::connect(&self.runtime().join("demid.sock"));
        c.call(
            "hello",
            json!({
                "client": "bridge",
                "protocolVersion": PROTOCOL_VERSION,
                "agentId": agent_id,
            }),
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

fn spawn_director(c: &mut Client, w: &World, name: &str) -> String {
    c.ok(
        "agents.spawn",
        json!({"role":"director", "name":name, "task":"seed director", "cwd":w.path("work")}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn request_pushes(c: &mut Client, id: &str) -> Vec<String> {
    c.messages(id)
        .into_iter()
        .filter(|(kind, text)| kind == "user_message_chunk" && text.starts_with("<agent-request"))
        .map(|(_, text)| text)
        .collect()
}

fn spawn_script(c: &mut Client, w: &World, name: &str, task: &str, turn: Value) -> String {
    let script = w.path(&format!("{name}.jsonl"));
    fs::write(&script, format!("{turn}\n")).unwrap();
    let result = c.ok(
        "agents.spawn",
        json!({"role":"worker", "name":name, "cwd":w.path("work"), "task":task,
            "env":{"DEMI_FAKE_SCRIPT":script}}),
    );
    result["id"].as_str().unwrap().to_owned()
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
fn caller_identity_derives_tree_depth_and_message_origin() {
    let mut world = World::new();
    world.start();
    let mut human = world.client();
    let director = human.ok(
        "agents.spawn",
        json!({
            "role": "director", "cwd": world.path("work"),
            "parentId": "forged-parent", "origin": "agent"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let director_row = human.row(&director);
    assert_eq!(director_row["parentId"], Value::Null);
    assert_eq!(director_row["depth"], 0, "a root director is depth zero");

    let root = human.ok(
        "agents.spawn",
        json!({
            "role": "worker", "cwd": world.path("work"),
            "task": fake(json!({"reply": "human task"})),
            "parentId": director, "origin": "director", "name": "human-root"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let root_row = human.idle(&root);
    assert_eq!(
        root_row["parentId"],
        Value::Null,
        "human parent claims are ignored"
    );
    assert_eq!(root_row["depth"], 1);
    let prompt = |id: &str, message: &str| {
        let log = fs::read_to_string(world.agent_dir(id).join("events.1.log")).unwrap();
        log.lines()
            .filter(|line| line.contains("\"type\":\"prompt\""))
            .filter_map(|line| {
                let payload = line.splitn(4, '\t').nth(3)?;
                serde_json::from_str::<Value>(payload).ok()
            })
            .find(|value| value["message"] == message)
            .unwrap_or_else(|| panic!("prompt {message:?} missing from {log}"))
    };
    assert_eq!(
        prompt(&root, "fake:{\"reply\":\"human task\"}")["_meta"]["demi"]["origin"],
        "human"
    );

    human.ok(
        "agents.send",
        json!({"id": root, "text": "human send", "origin": "director"}),
    );
    assert!(wait(|| human
        .messages(&root)
        .iter()
        .any(|(_, text)| text == "ok: human send")));
    assert_eq!(
        prompt(&root, "human send")["_meta"]["demi"]["origin"],
        "human"
    );

    let mut from_director = world.agent_client(&director);
    from_director.ok(
        "agents.send",
        json!({"id": root, "text": "director send", "origin": "human"}),
    );
    assert!(wait(|| human
        .messages(&root)
        .iter()
        .any(|(_, text)| text == "ok: director send")));
    assert_eq!(
        prompt(&root, "director send")["_meta"]["demi"]["origin"],
        "director"
    );
    let child = from_director.ok(
        "agents.spawn",
        json!({
            "role": "worker", "cwd": world.path("work"),
            "task": fake(json!({"reply": "director task"})),
            "parentId": root, "origin": "human", "name": "director-child"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child_row = human.idle(&child);
    assert_eq!(child_row["parentId"], director);
    assert_eq!(child_row["depth"], 1);
    assert_eq!(
        prompt(&child, "fake:{\"reply\":\"director task\"}")["_meta"]["demi"]["origin"],
        "director"
    );

    let mut from_child = world.agent_client(&child);
    let grandchild = from_child.ok(
        "agents.spawn",
        json!({
            "role": "worker", "cwd": world.path("work"),
            "task": fake(json!({"reply": "worker task"})),
            "parentId": director, "origin": "human", "name": "worker-grandchild"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let grandchild_row = human.idle(&grandchild);
    assert_eq!(grandchild_row["parentId"], child);
    assert_eq!(grandchild_row["depth"], 2);
    assert_eq!(
        prompt(&grandchild, "fake:{\"reply\":\"worker task\"}")["_meta"]["demi"]["origin"],
        "agent"
    );
    from_child.ok(
        "agents.send",
        json!({"id": grandchild, "text": "worker send", "origin": "director"}),
    );
    assert!(wait(|| human
        .messages(&grandchild)
        .iter()
        .any(|(_, text)| text == "ok: worker send")));
    assert_eq!(
        prompt(&grandchild, "worker send")["_meta"]["demi"]["origin"],
        "agent"
    );

    let mut from_grandchild = world.agent_client(&grandchild);
    let refused = from_grandchild.call(
        "agents.spawn",
        json!({"role": "worker", "cwd": world.path("work"), "task": "third level"}),
    );
    let error = refused.unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("maximum dispatch depth 2"),
        "{error}"
    );
    let tree = human.ok("agents.list", json!({}));
    assert_eq!(
        tree.as_array().unwrap().len(),
        4,
        "refused child was not recorded"
    );
}

#[test]
fn configured_max_depth_is_enforced_before_recording_a_child() {
    let mut world = World::new();
    fs::create_dir_all(world.path("home/config/demi")).unwrap();
    fs::write(
        world.path("home/config/demi/config.toml"),
        "[limits]\nmax_depth = 1\n",
    )
    .unwrap();
    world.start();
    let mut human = world.client();
    let root = human.ok(
        "agents.spawn",
        json!({"role": "worker", "cwd": world.path("work"), "name": "root"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(human.row(&root)["depth"], 1);
    let mut worker = world.agent_client(&root);
    let error = worker
        .call(
            "agents.spawn",
            json!({"role": "worker", "cwd": world.path("work"), "task": "too deep"}),
        )
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("maximum dispatch depth 1")
    );
    assert_eq!(
        human.ok("agents.list", json!({})).as_array().unwrap().len(),
        1
    );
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
fn pending_parent_request_route_survives_daemon_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = spawn_director(&mut c, &w, "director");
    c.idle(&parent);
    c.ok("agents.stop", json!({"id":parent,"mode":"kill"}));
    c.until(&parent, "stopped director", |r| {
        r["lifecycle"]["state"] == "stopped"
    });

    // A stopped parent cannot accept the route yet, leaving it persisted as
    // pending while the child asks its question.
    let mut director = w.agent_client(&parent);
    let worker = director.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&worker, "worker question", |r| {
        r["status"] == "waiting_input"
    });
    assert!(request_pushes(&mut c, &parent).is_empty());
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );

    w.kill_daemon();
    w.start();
    c = w.client();
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "stopped");

    c.ok("agents.resume", json!({"id":parent}));
    c.idle(&parent);
    assert!(
        wait(|| request_pushes(&mut c, &parent).len() == 1),
        "the persisted pending route is delivered when the parent returns"
    );
}

#[test]
fn child_question_is_pushed_to_its_fake_director_and_answer_closes_owner_inbox() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = spawn_director(&mut c, &w, "director");
    c.idle(&parent);
    let mut director = w.agent_client(&parent);
    let worker = director.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&worker, "worker question", |r| {
        r["status"] == "waiting_input"
    });

    let request = loop {
        let requests = c.ok("requests.list", json!({}));
        if let Some(request) = requests.as_array().unwrap().first() {
            break request.clone();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let request_id = request["id"].as_str().unwrap().to_owned();
    assert_eq!(request["agentId"], worker);
    assert_eq!(
        director.ok("requests.list", json!({}))[0]["id"],
        request_id,
        "the child request is visible in the parent's native inbox"
    );
    assert!(
        wait(|| request_pushes(&mut c, &parent)
            .iter()
            .any(|text| text.contains(&request_id))),
        "the director did not receive the routed request"
    );
    c.idle(&parent);
    assert_eq!(request_pushes(&mut c, &parent).len(), 1);

    // A daemon restart replays the child's open request but must not re-push
    // a route already accepted by the fake director.
    w.kill_daemon();
    w.start();
    c = w.client();
    c.idle(&parent);
    assert_eq!(request_pushes(&mut c, &parent).len(), 1);
    assert_eq!(
        c.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );

    let mut director = w.agent_client(&parent);
    let answer =
        json!({"kind":"elicitation", "response":{"action":"accept", "content":{"answer":"red"}}});
    director.ok(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    c.idle(&worker);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    let late = c.call(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    assert_eq!(late.unwrap_err()["message"], "already answered");
}

#[test]
fn owner_answer_wins_over_parent_answer() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let parent = spawn_director(&mut owner, &w, "director");
    owner.idle(&parent);
    let mut director = w.agent_client(&parent);
    let worker = director.spawn(&w.path("work"), &ask("select", json!({})));
    owner.until(&worker, "worker question", |r| {
        r["status"] == "waiting_input"
    });
    let request_id = loop {
        let requests = owner.ok("requests.list", json!({}));
        if let Some(request) = requests.as_array().unwrap().first() {
            break request["id"].as_str().unwrap().to_owned();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(wait(|| request_pushes(&mut owner, &parent)
        .iter()
        .any(|text| text.contains(&request_id))));

    let answer =
        json!({"kind":"elicitation", "response":{"action":"accept", "content":{"answer":"blue"}}});
    owner.ok(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    let late = director.call(
        "requests.respond",
        json!({"requestId":request_id,"response":answer}),
    );
    assert_eq!(late.unwrap_err()["message"], "already answered");
    owner.idle(&worker);
    assert_eq!(owner.ok("requests.list", json!({})), json!([]));
}

#[test]
fn concurrent_owner_and_parent_answers_are_serialized_first_wins() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = spawn_director(&mut c, &w, "director");
    c.idle(&parent);
    let mut director = w.agent_client(&parent);
    let worker = director.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&worker, "worker question", |r| {
        r["status"] == "waiting_input"
    });
    let request_id = loop {
        let requests = c.ok("requests.list", json!({}));
        if let Some(request) = requests.as_array().unwrap().first() {
            break request["id"].as_str().unwrap().to_owned();
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(wait(|| request_pushes(&mut c, &parent)
        .iter()
        .any(|text| text.contains(&request_id))));

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let owner_barrier = barrier.clone();
    let owner_id = request_id.clone();
    let mut owner_client = w.client();
    let owner_join = std::thread::spawn(move || {
        owner_barrier.wait();
        owner_client.call(
            "requests.respond",
            json!({"requestId":owner_id,"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"red"}}}}),
        )
    });
    let parent_barrier = barrier.clone();
    let parent_id = request_id.clone();
    let mut parent_client = w.agent_client(&parent);
    let parent_join = std::thread::spawn(move || {
        parent_barrier.wait();
        parent_client.call(
            "requests.respond",
            json!({"requestId":parent_id,"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"blue"}}}}),
        )
    });
    let results = [owner_join.join().unwrap(), parent_join.join().unwrap()];
    assert_eq!(
        results.iter().filter(|result| result.is_ok()).count(),
        1,
        "{results:?}"
    );
    let refused: Vec<_> = results
        .iter()
        .filter_map(|result| result.as_ref().err())
        .collect();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["message"], "already answered");
    c.idle(&worker);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
}

#[test]
fn agent_inbox_lists_only_descendant_requests_and_humans_see_all() {
    let mut w = World::new();
    w.start();
    let mut owner = w.client();
    let director_a = spawn_director(&mut owner, &w, "director-a");
    let director_b = spawn_director(&mut owner, &w, "director-b");
    owner.idle(&director_a);
    owner.idle(&director_b);

    let mut a = w.agent_client(&director_a);
    let child = a.spawn(&w.path("work"), &ask("select", json!({})));
    owner.until(&child, "child question", |r| r["status"] == "waiting_input");
    let mut child_client = w.agent_client(&child);
    let grandchild = child_client.spawn(&w.path("work"), &ask("confirm", json!({})));
    owner.until(&grandchild, "grandchild question", |r| {
        r["status"] == "waiting_input"
    });
    let mut b = w.agent_client(&director_b);
    let unrelated = b.spawn(&w.path("work"), &ask("input", json!({})));
    owner.until(&unrelated, "unrelated question", |r| {
        r["status"] == "waiting_input"
    });

    assert_eq!(
        a.ok("requests.list", json!({})).as_array().unwrap().len(),
        2
    );
    assert_eq!(
        a.ok("requests.list", json!({"agentId":child,"subtree":true}))
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let outside = a.call("requests.list", json!({"agentId":unrelated}));
    assert!(
        outside.unwrap_err()["message"]
            .as_str()
            .unwrap()
            .contains("outside the caller's subtree")
    );
    let outside_answer = a.call(
        "requests.respond",
        json!({"requestId":owner.ok("requests.list", json!({"agentId":unrelated}))[0]["id"],"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"no"}}}}),
    );
    assert!(
        outside_answer.unwrap_err()["message"]
            .as_str()
            .unwrap()
            .contains("outside the caller's subtree")
    );
    assert_eq!(
        b.ok("requests.list", json!({})).as_array().unwrap().len(),
        1
    );
    assert_eq!(
        owner
            .ok("requests.list", json!({}))
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        owner
            .ok("requests.list", json!({"agentId":unrelated}))
            .as_array()
            .unwrap()
            .len(),
        1,
        "a same-user human can inspect any agent's request"
    );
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
fn daemon_passes_configured_rate_limit_patterns_to_pi() {
    let mut w = World::new();
    let config = w.path("home/config/demi/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[rate_limit]\npatterns = ['custom window']\n").unwrap();
    w.start();
    let mut c = w.client();

    let custom = spawn_script(
        &mut c,
        &w,
        "configured-limit",
        "custom limit error",
        json!({"error":"CUSTOM WINDOW reached"}),
    );
    c.until(&custom, "custom rate limit", |row| {
        row["lifecycle"]["state"] == "stopped" && row["lifecycle"]["reason"] == "rate_limited"
    });

    let outside_config = spawn_script(
        &mut c,
        &w,
        "outside-configured-limit",
        "default pattern is overridden",
        json!({"error":"429 rate limit"}),
    );
    let row = c.until(&outside_config, "ordinary error", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");
}

#[test]
fn scripted_pi_rate_limits_stop_but_aborted_retries_do_not() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();

    // Codex's rewritten usage-limit text has no auto_retry events in Pi 1.4.
    let codex = spawn_script(
        &mut c,
        &w,
        "codex-limit",
        "codex request",
        json!({"error":"You have hit your ChatGPT usage limit (Plus plan). Try again in ~5 min."}),
    );
    let row = c.until(&codex, "rate limited", |row| {
        row["lifecycle"]["state"] == "stopped" && row["lifecycle"]["reason"] == "rate_limited"
    });
    assert!(row["lifecycle"]["resetsAt"].is_null());
    assert!(wait(|| !w
        .runtime()
        .join(format!("s/{codex}.sock"))
        .exists()));

    // An exhausted retry exposes the same failure through auto_retry_end and
    // the assistant message, but Demi records one notice and parks the child.
    let exhausted = spawn_script(
        &mut c,
        &w,
        "exhausted-limit",
        "retry request",
        json!({"retry":{"initial_error":"429 rate limit", "final_error":"429 TOO MANY REQUESTS"}}),
    );
    c.until(&exhausted, "rate limited", |row| {
        row["lifecycle"]["state"] == "stopped" && row["lifecycle"]["reason"] == "rate_limited"
    });
    assert!(wait(|| !w
        .runtime()
        .join(format!("s/{exhausted}.sock"))
        .exists()));
    let notices = c.transcript(&exhausted)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["update"]["sessionUpdate"] == "notice")
        .count();
    assert_eq!(notices, 1, "an exhausted retry has one notice");

    let normal = spawn_script(
        &mut c,
        &w,
        "ordinary-error",
        "ordinary failure",
        json!({"error":"provider exploded"}),
    );
    let row = c.until(&normal, "settled", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");
    let notices = c.transcript(&normal)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["update"]["sessionUpdate"] == "notice")
        .count();
    assert_eq!(notices, 1, "a normal failure remains a single error notice");

    let backoff = spawn_script(
        &mut c,
        &w,
        "backoff-abort",
        "abort while waiting to retry",
        json!({"retry":{"initial_error":"429 rate limit", "final_error":"429 rate limit", "backoff_ms":5000}}),
    );
    c.until(&backoff, "retrying", |row| row["status"] == "retrying");
    c.ok("agents.interrupt", json!({"id":backoff}));
    let row = c.until(&backoff, "interrupted retry settled", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");

    let streaming = spawn_script(
        &mut c,
        &w,
        "stream-abort",
        "abort streamed retry",
        json!({"retry":{"initial_error":"429 rate limit", "final_error":"429 rate limit", "stream_delay_ms":5000}}),
    );
    assert!(
        wait(|| {
            c.messages(&streaming)
                .iter()
                .any(|(_, text)| text == "retrying")
        }),
        "the retry entered its streamed response"
    );
    c.ok("agents.interrupt", json!({"id":streaming}));
    let row = c.until(&streaming, "streaming retry abort settled", |row| {
        row["lifecycle"]["state"] == "running" && row["status"] == "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");
    for id in [backoff, streaming] {
        let transcript = c.transcript(&id);
        let errors = transcript["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["update"]["sessionUpdate"] == "notice")
            .count();
        assert_eq!(
            errors, 0,
            "an aborted retry isn't an error or rate limit: {id}"
        );
    }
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
    // An M1 (protocol 3) client gets the version-mismatch error, whose
    // message the client prints with its "different version" hint.
    let m1 = c
        .call("hello", json!({"client": "cli", "protocolVersion": 3}))
        .unwrap_err();
    assert_eq!(m1["code"], 2);
    assert_eq!(
        m1["message"],
        format!("protocol 3 != daemon {PROTOCOL_VERSION}; run `demi daemon restart`")
    );
    assert_eq!(
        c.call(
            "hello",
            json!({"client": "bridge", "protocolVersion": PROTOCOL_VERSION, "agentId": "unknown-agent"}),
        )
        .unwrap_err()["code"],
        1,
        "caller identities must name an existing agent"
    );
    c.ok(
        "hello",
        json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION}),
    );
    assert_eq!(c.ok("agents.list", json!({})), json!([]));
    assert_eq!(c.call("nope", json!({})).unwrap_err()["code"], -32601);
    assert_eq!(
        c.ok("agents.wait", json!({"timeoutMs":0})),
        json!({"deliveries":[]})
    );
    assert_eq!(
        c.call("agents.result", json!({})).unwrap_err()["code"],
        -32602
    );
    assert_eq!(
        c.call("deliveries.ack", json!({"ids":[]})).unwrap_err()["code"],
        1
    );
    // Remaining protocol 4 methods are served by later M2 tickets.
    for method in [
        "agents.commands",
        "agents.compact",
        "agents.configure",
        "agents.models",
        "profiles.list",
        "mcp.catalog",
    ] {
        assert_eq!(c.call(method, json!({})).unwrap_err()["code"], -32601);
    }
    assert_eq!(
        c.call(
            "hello",
            json!({"client": "bridge", "protocolVersion": PROTOCOL_VERSION})
        )
        .unwrap_err()["code"],
        1,
        "a successful hello fixes this connection's caller identity"
    );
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

fn key(c: &Value) -> (u64, u64, u64) {
    (
        c["launch"].as_u64().unwrap(),
        c["seq"].as_u64().unwrap(),
        c["idx"].as_u64().unwrap(),
    )
}

fn cursor(launch: u64, seq: u64, idx: u64) -> Value {
    json!({"launch": launch, "seq": seq, "idx": idx})
}

impl Client {
    /// A subscriber whose replay is read until it goes quiet: `(cursor, event)`.
    fn replay(sock: &Path, id: &str, since: Value) -> (Client, Vec<(Value, Value)>) {
        let mut c = Client::connect(sock);
        c.ok(
            "hello",
            json!({"client": "cli", "protocolVersion": PROTOCOL_VERSION}),
        );
        c.ok("events.subscribe", json!({"since": {id: since}}));
        c.r.get_ref()
            .set_read_timeout(Some(Duration::from_millis(400)))
            .unwrap();
        let mut out = Vec::new();
        while let Some(n) = c.note() {
            if n["method"] == "event" && n["params"]["agentId"] == id {
                out.push((n["params"]["cursor"].clone(), n["params"]["event"].clone()));
            }
        }
        c.r.get_ref().set_read_timeout(Some(WAIT)).unwrap();
        (c, out)
    }

    /// Notifications until one satisfies `f` (which is returned).
    fn note_until(&mut self, f: impl Fn(&Value) -> bool) -> Value {
        loop {
            let n = self.note().expect("notification");
            if f(&n) {
                return n;
            }
        }
    }
}

/// Ticket 16: a cursor older than the ring replays from the logs, across a
/// finished launch into the live one, exactly as the ring would serve it,
/// then continues live without repeats.
#[test]
fn subscribe_since_an_old_cursor_replays_the_logs_then_goes_live() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "two"})),
        "relaunched"
    );
    c.idle(&id);
    let sock = w.runtime().join("demid.sock");
    // Launch 2 is live: the ring serves it from its start; the logs serve all.
    let (_, ring) = Client::replay(&sock, &id, cursor(2, 0, 0));
    let (_, all) = Client::replay(&sock, &id, cursor(0, 0, 0));
    let live: Vec<_> = all
        .iter()
        .filter(|(c, _)| c["launch"] == 2)
        .cloned()
        .collect();
    assert!(!ring.is_empty());
    assert_eq!(ring, live, "ring == log replay");
    assert!(all.windows(2).all(|p| key(&p[0].0) < key(&p[1].0)));
    // The park closed launch 1's dialog with a synthetic close; it is there.
    let closes: Vec<_> = all
        .iter()
        .filter(|(c, e)| c["launch"] == 1 && e["type"] == "interaction_close")
        .collect();
    assert_eq!(closes.len(), 1, "{all:?}");

    let mid = all.len() / 3;
    assert_eq!(all[mid].0["launch"], 1);
    let (mut sub, tail) = Client::replay(&sock, &id, all[mid].0.clone());
    assert_eq!(tail, all[mid + 1..], "no gap, no repeat");
    c.ok("agents.send", json!({"id": id, "text": "three"}));
    let last = key(&tail.last().unwrap().0);
    let n = sub.note_until(|n| {
        n["method"] == "event" && n["params"]["event"]["data"]["content"]["text"] == "ok: three"
    });
    assert!(key(&n["params"]["cursor"]) > last);
}

#[test]
fn synthetic_exit_closes_replay_with_the_live_cursors_even_after_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    let since = c.transcript(&id)["cursor"].clone();
    let sock = w.runtime().join("demid.sock");
    let (mut sub, mut live) = Client::replay(&sock, &id, since.clone());
    c.ok("agents.stop", json!({"id":id,"mode":"kill"}));
    loop {
        let n = sub.note().expect("exit closes must be pushed");
        if n["method"] != "event" {
            continue;
        }
        let e = &n["params"]["event"];
        live.push((n["params"]["cursor"].clone(), e.clone()));
        if e["type"] == "interaction_close" {
            break;
        }
    }
    c.until(&id, "stopped", |r| r["lifecycle"]["state"] == "stopped");
    assert!(
        live.iter().any(|(_, e)| e["data"]["status"] == "failed"),
        "open tool also closes"
    );
    assert_eq!(Client::replay(&sock, &id, since.clone()).1, live);
    w.kill_daemon();
    w.start();
    assert_eq!(Client::replay(&sock, &id, since).1, live);
}

/// A single live launch really overflows the 10k ring, then resumes from
/// its start through disk replay (not a truncated in-memory suffix).
#[test]
fn subscribe_replays_a_live_launch_after_the_ring_really_overflows() {
    let mut w = World::new();
    w.start();
    let script = w.path("turn.jsonl");
    let tools = vec![json!({"name":"bash", "args":{"command":"true"}, "result":"ok"}); 1800];
    fs::write(
        &script,
        format!("{}\n", json!({"tools":tools,"reply":"done"})),
    )
    .unwrap();
    let mut c = w.client();
    let spawned = c.ok(
        "agents.spawn",
        json!({"role":"worker", "cwd":w.path("work"),
        "task":"large scripted turn", "env":{"DEMI_FAKE_SCRIPT":script}}),
    );
    let id = spawned["id"].as_str().unwrap();
    c.idle(id);
    let (_, events) = Client::replay(&w.runtime().join("demid.sock"), id, cursor(1, 0, 0));
    assert!(events.len() > 10_000, "more than a ring: {}", events.len());
    assert!(events.windows(2).all(|p| key(&p[0].0) < key(&p[1].0)));
    let user = events
        .iter()
        .find(|(_, e)| e["data"]["sessionUpdate"] == "user_message_chunk")
        .unwrap();
    assert_eq!(
        user.1["data"]["content"]["text"], "large scripted turn",
        "the evicted prefix is present"
    );
    let completed = events
        .iter()
        .filter(|(_, e)| {
            e["data"]["sessionUpdate"] == "tool_call_update" && e["data"]["status"] == "completed"
        })
        .count();
    assert_eq!(
        completed, 1800,
        "every tool completion, including the prefix"
    );
}

/// Ticket 16: when logs are gone the subscriber is told to resync instead of
/// silently missing events; removal and synthetic closes are pushed live.
#[test]
fn pruned_logs_resync_and_closes_and_removals_are_pushed() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "one");
    c.idle(&id);
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    c.until(&id, "parked", |r| r["lifecycle"]["state"] == "parked");
    c.ok(
        "agents.send",
        json!({"id": id, "text": &ask("select", json!({}))}),
    );
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    fs::remove_file(w.agent_dir(&id).join("events.1.log")).unwrap();

    let mut sub = w.client();
    sub.ok(
        "events.subscribe",
        json!({"since": {id.clone(): cursor(1, 1, 0)}}),
    );
    let n = sub.note_until(|n| n["method"] != "row");
    assert_eq!(
        n,
        json!({"jsonrpc": "2.0", "method": "resync", "params": {"id": id}})
    );

    // A kill mid-dialog: the expiry demid synthesizes reaches subscribers.
    c.ok("agents.stop", json!({"id": id, "mode": "kill"}));
    let n = sub.note_until(|n| n["params"]["event"]["type"] == "interaction_close");
    assert_eq!(n["params"]["event"]["data"]["outcome"], "expired");
    let n = sub.note_until(|n| n["method"] == "row");
    assert_eq!(n["params"]["id"], id.as_str());
    c.until(&id, "stopped", |r| r["lifecycle"]["state"] == "stopped");

    c.ok("agents.remove", json!({"id": id}));
    let n = sub.note_until(|n| n["method"] == "row_removed");
    assert_eq!(n["params"]["id"], id.as_str());
}

/// The pid of the agent's fake Pi (its argv names the agent's session),
/// not its shim's (whose argv ends with the same command).
fn harness_pid(id: &str) -> i32 {
    let out = Command::new("pgrep")
        .args(["-f", &format!("^[^ ]+ fake-pi --mode rpc --session .*{id}")])
        .output()
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .next()
        .expect("fake pi running")
        .parse()
        .unwrap()
}

#[test]
fn a_harness_killed_mid_turn_is_interrupted_with_its_reason_and_send_resumes_it() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &slow("a b c d e f g h", 8, 500));
    c.until(&id, "thinking", |r| r["status"] == "thinking");
    let mut stderr = fs::OpenOptions::new()
        .append(true)
        .open(w.agent_dir(&id).join("stderr.1.log"))
        .unwrap();
    for n in 0..30 {
        writeln!(stderr, "trace line {n}").unwrap();
    }
    writeln!(stderr, "FATAL: out of memory").unwrap();
    kill(Pid::from_raw(harness_pid(&id)), Signal::SIGKILL).unwrap();
    let row = c.until(&id, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    let reason = row["lifecycle"]["reason"].as_str().unwrap();
    assert!(reason.starts_with("killed by SIGKILL\n"), "{reason}");
    assert!(reason.ends_with("FATAL: out of memory"), "{reason}");
    assert_eq!(reason.lines().count(), 21, "headline and a 20-line tail");

    // A send to an agent cut off mid-turn carries the resume context.
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "carry on"})),
        "relaunched"
    );
    c.idle(&id);
    let msgs = c.messages(&id);
    let resumed = msgs.iter().any(|(k, t)| {
        k == "agent_message_chunk"
            && t.starts_with(
                "ok: Demi: your previous turn was interrupted (its process ended: killed by SIGKILL",
            )
            && t.ends_with("carry on")
    });
    assert!(resumed, "{msgs:?}");

    // A crash at idle is interrupted too, but nothing was cut off: resume
    // sends no resume message.
    let pid = harness_pid(&id);
    kill(Pid::from_raw(pid), Signal::SIGKILL).unwrap();
    let row = c.until(&id, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    assert!(
        row["lifecycle"]["reason"]
            .as_str()
            .unwrap()
            .starts_with("killed by SIGKILL")
    );
    c.ok("agents.resume", json!({"id": id}));
    c.idle(&id);
    assert_eq!(
        c.messages(&id)
            .iter()
            .filter(|(_, t)| t.contains("Demi: your previous turn"))
            .count(),
        2,
        "an idle crash is resumed without a resume message: {:?}",
        c.messages(&id)
    );
}

/// Ticket 18's crash classification and ticket 16's synthetic closes must
/// agree live, from logs, and after restart (no actor for this dead launch).
#[test]
fn crash_reason_and_synthetic_closes_survive_push_replay_and_restart() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&id, "waiting", |r| r["status"] == "waiting_input");
    let since = c.transcript(&id)["cursor"].clone();
    let sock = w.runtime().join("demid.sock");
    let (mut sub, mut live) = Client::replay(&sock, &id, since.clone());
    kill(Pid::from_raw(harness_pid(&id)), Signal::SIGKILL).unwrap();
    loop {
        let n = sub.note().expect("crash closes must be pushed");
        if n["method"] == "event" && n["params"]["agentId"] == id {
            live.push((n["params"]["cursor"].clone(), n["params"]["event"].clone()));
        }
        if n["method"] == "row" && n["params"]["lifecycle"]["state"] == "interrupted" {
            assert_eq!(n["params"]["lifecycle"]["reason"], "killed by SIGKILL");
            break;
        }
    }
    assert!(live.iter().any(|(_, e)| e["data"]["status"] == "failed"));
    assert!(
        live.iter().any(|(_, e)| {
            e["type"] == "interaction_close" && e["data"]["outcome"] == "expired"
        })
    );
    assert_eq!(Client::replay(&sock, &id, since.clone()).1, live);
    w.kill_daemon();
    w.start();
    assert_eq!(Client::replay(&sock, &id, since).1, live);
}

#[test]
fn nonzero_exit_across_restart_resumes_with_context_but_clean_idle_exit_is_exited() {
    let mut w = World::new();
    let script = w.path("exiting-pi.py");
    fs::write(&script, r#"
import json, os, pathlib, sys, time
home = pathlib.Path(os.environ['HOME'])
ident = os.environ['DEMI_AGENT_ID']
finished = home/('finished-'+ident)
if finished.exists(): os.execv(sys.argv[1], [sys.argv[1], 'fake-pi']+sys.argv[2:])
code = int(os.environ.get('DEMI_TEST_EXIT', '0'))
for line in sys.stdin:
    r = json.loads(line)
    if r['type'] != 'prompt': continue
    for event in [dict(type='response', command='prompt', id=r['id'], success=True, data={'disposition':'started'}), dict(type='agent_start')]:
        print(json.dumps(event), flush=True)
    if code:
        while not (home/('exit-'+ident)).exists(): time.sleep(.01)
        print('FATAL: fake startup failed', file=sys.stderr, flush=True)
    else:
        print(json.dumps(dict(type='agent_settled', aborted=False)), flush=True)
    finished.touch()
    sys.exit(code)
"#).unwrap();
    let pi = json!(["python3", script, BIN]);
    w.start_with_pi(pi.clone());
    let mut c = w.client();
    let id = c.ok(
        "agents.spawn",
        json!({"task":"work", "role":"worker", "cwd":w.path("work"), "env":{"DEMI_TEST_EXIT":"7"}}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.until(&id, "thinking", |r| r["status"] == "thinking");
    w.kill_daemon();
    fs::write(w.path(&format!("home/exit-{id}")), "").unwrap();
    assert!(wait(|| w.agent_dir(&id).join("exit.1.json").is_file()));
    w.start_with_pi(pi);
    let mut c = w.client();
    let row = c.until(&id, "interrupted", |r| {
        r["lifecycle"]["state"] == "interrupted"
    });
    assert_eq!(
        row["lifecycle"]["reason"],
        "exit code 7\nFATAL: fake startup failed"
    );
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert!(
        c.messages(&id)
            .iter()
            .any(|(k, t)| k == "agent_message_chunk"
                && t.contains("previous turn was interrupted (its process ended: exit code 7")
                && t.contains("Re-check the current state"))
    );

    let clean = c.spawn(&w.path("work"), "clean idle exit");
    let row = c.until(&clean, "exited", |r| r["lifecycle"]["state"] == "exited");
    assert_eq!(row["status"], "idle");
}

#[test]
fn interrupt_returns_the_cleared_queue() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &slow("a b c d e f g h", 8, 500));
    c.until(&id, "thinking", |r| r["status"] == "thinking");
    for text in ["later one", "later two"] {
        c.ok(
            "agents.send",
            json!({"id": id, "text": text, "mode": "follow_up"}),
        );
    }
    // The merged interrupt API must not disturb pushed event cursors: the
    // clear_queue receipt is driver output, not an indexed AgentEvent.
    let since = c.transcript(&id)["cursor"].clone();
    let sock = w.runtime().join("demid.sock");
    let (mut sub, mut live) = Client::replay(&sock, &id, since.clone());
    let r = c.ok("agents.interrupt", json!({"id": id}));
    assert_eq!(r, json!({"cleared": ["later one", "later two"]}));
    c.idle(&id);
    assert_eq!(
        c.ok("agents.interrupt", json!({"id": id})),
        json!({"cleared": []})
    );
    c.ok("agents.stop", json!({"id": id, "mode": "park"}));
    loop {
        let n = sub.note().expect("pushes through park");
        if n["method"] == "event" && n["params"]["agentId"] == id {
            live.push((n["params"]["cursor"].clone(), n["params"]["event"].clone()));
        }
        if n["method"] == "row" && n["params"]["lifecycle"]["state"] == "parked" {
            break;
        }
    }
    assert!(!live.is_empty());
    assert!(live.windows(2).all(|p| key(&p[0].0) < key(&p[1].0)));
    assert_eq!(Client::replay(&sock, &id, since.clone()).1, live);
    w.kill_daemon();
    w.start();
    assert_eq!(Client::replay(&sock, &id, since).1, live);
}

#[test]
fn oversized_records_end_the_turn_and_replay_bounded() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let big = 9 << 20;
    let id = c.spawn(
        &w.path("work"),
        &fake(json!({"reply": "done", "blob_bytes": big, "agent_end_bytes": big})),
    );
    c.idle(&id);
    let warnings = |c: &mut Client| {
        let entries = c.transcript(&id)["entries"].clone();
        let all = entries.as_array().unwrap();
        assert!(all.iter().all(|e| e.to_string().len() < 4096), "bounded");
        all.iter()
            .filter(|e| e.to_string().contains("dropped an oversized Pi record"))
            .count()
    };
    assert!(
        c.messages(&id)
            .contains(&("agent_message_chunk".into(), "done".into()))
    );
    assert_eq!(warnings(&mut c), 1, "the blob warns; agent_end is silent");
    let log = w.agent_dir(&id).join("events.1.log");
    assert!(
        fs::metadata(&log).unwrap().len() < 1 << 20,
        "never logged whole"
    );
    let text = fs::read_to_string(&log).unwrap();
    assert_eq!(text.matches("\tx\t").count(), 2, "{}", &text[..2000]);

    // A restarted daemon replays the same log to the same transcript.
    let before = c.transcript(&id)["entries"].clone();
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    c.idle(&id);
    assert_eq!(c.transcript(&id)["entries"], before);
    assert_eq!(
        c.ok("agents.send", json!({"id": id, "text": "again"})),
        "sent"
    );
    assert!(wait(|| c
        .messages(&id)
        .contains(&("agent_message_chunk".into(), "ok: again".into()))));
}
