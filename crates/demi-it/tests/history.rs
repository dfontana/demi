//! Ticket 15: real daemon/shim/fake, isolated HOME, no harness credentials.
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use demi_protocol::PROTOCOL_VERSION;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_demi-it");
const WAIT: Duration = Duration::from_secs(15);

struct World {
    tmp: TempDir,
    daemon: Option<Child>,
    starts: usize,
}
impl World {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        for dir in ["home", "work", "home/config/demi"] {
            fs::create_dir_all(tmp.path().join(dir)).unwrap();
        }
        fs::write(
            tmp.path().join("jj.toml"),
            "[user]\nname = 'Test'\nemail = 'test@example.invalid'\n",
        )
        .unwrap();
        Self {
            tmp,
            daemon: None,
            starts: 0,
        }
    }
    fn path(&self, p: &str) -> PathBuf {
        self.tmp.path().join(p)
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(BIN);
        c.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.path("home"))
            .env("XDG_STATE_HOME", self.path("home/state"))
            .env("XDG_DATA_HOME", self.path("home/data"))
            .env("XDG_CONFIG_HOME", self.path("home/config"))
            .env("DEMI_RUNTIME_DIR", self.path("rt"))
            .env("DEMI_PI_COMMAND", json!([BIN, "fake-pi"]).to_string())
            .env("DEMI_SHIM_COMMAND", json!([BIN, "shim"]).to_string())
            .env("JJ_CONFIG", self.path("jj.toml"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(self.path("work"));
        c
    }
    fn start(&mut self) {
        self.starts += 1;
        let log = fs::File::create(self.path(&format!("daemon.{}.log", self.starts))).unwrap();
        self.daemon = Some(
            self.cmd()
                .arg("daemon")
                .stdin(Stdio::null())
                .stderr(log)
                .spawn()
                .unwrap(),
        );
        until(|| UnixStream::connect(self.path("rt/demid.sock")).is_ok());
    }
    fn kill_daemon(&mut self) {
        if let Some(mut c) = self.daemon.take() {
            c.kill().unwrap();
            c.wait().unwrap();
        }
        let _ = fs::remove_file(self.path("rt/demid.sock"));
    }
    fn client(&self) -> Client {
        let s = UnixStream::connect(self.path("rt/demid.sock")).unwrap();
        s.set_read_timeout(Some(WAIT)).unwrap();
        let mut c = Client {
            r: BufReader::new(s.try_clone().unwrap()),
            w: s,
            next: 0,
            agents: self.path("home/state/demi/agents"),
        };
        c.ok(
            "hello",
            json!({"client":"cli", "protocolVersion":PROTOCOL_VERSION}),
        );
        c
    }
    fn dir(&self, id: &str) -> PathBuf {
        self.path("home/state/demi/agents").join(id)
    }
    fn jj(&self, args: &[&str]) -> String {
        let template = self.cmd();
        let envs = template.get_envs().filter_map(|(k, v)| v.map(|v| (k, v)));
        let out = Command::new("jj")
            .env_clear()
            .envs(envs)
            .current_dir(self.path("work"))
            .arg("--config=snapshot.auto-update-stale=false")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "jj {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
    fn cli(&self, args: &[&str]) -> String {
        let out = self.cmd().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}
impl Drop for World {
    fn drop(&mut self) {
        self.kill_daemon();
        let _ = Command::new("pkill")
            .args(["-9", "-f"])
            .arg(self.tmp.path())
            .status();
    }
}
fn until(mut predicate: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while Instant::now() < end {
        if predicate() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(predicate(), "condition did not become true");
}
struct Client {
    r: BufReader<UnixStream>,
    w: UnixStream,
    next: usize,
    agents: PathBuf,
}
impl Client {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.next += 1;
        let id = self.next;
        writeln!(
            self.w,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        loop {
            let mut text = String::new();
            assert!(self.r.read_line(&mut text).unwrap() > 0);
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["id"] == id {
                return if let Some(e) = v.get("error") {
                    Err(e.clone())
                } else {
                    Ok(v["result"].clone())
                };
            }
        }
    }
    fn ok(&mut self, m: &str, p: Value) -> Value {
        self.call(m, p).unwrap_or_else(|e| panic!("{m}: {e}"))
    }
    fn spawn(&mut self, w: &World, name: &str, task: &str) -> String {
        self.ok(
            "agents.spawn",
            json!({"name":name,"role":"worker","cwd":w.path("work"),"task":task}),
        )["id"]
            .as_str()
            .unwrap()
            .into()
    }
    fn idle(&mut self, id: &str) {
        until(|| {
            let v = self.ok("agents.get", json!({"id":id}));
            v["row"]["lifecycle"]["state"] == "running" && v["row"]["status"] == "idle"
        });
    }
    fn park(&mut self, id: &str) {
        self.ok("agents.stop", json!({"id":id,"mode":"park"}));
        until(|| self.ok("agents.get", json!({"id":id}))["row"]["lifecycle"]["state"] == "parked");
        until(|| !lock_held(&self.agents.join(id)));
    }
}

#[test]
fn pages_across_relaunches_and_restart_without_duplicate_chunks() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(
        &w,
        "pages",
        "fake:{\"reply\":\"one-two-three\",\"chunks\":3,\"delay_ms\":1}",
    );
    c.idle(&id);
    c.park(&id);
    for task in ["two", "three"] {
        c.ok("agents.send", json!({"id":id,"text":task}));
        c.idle(&id);
        c.park(&id);
    }
    let full = c.ok("transcript.get", json!({"id":id,"limit":1000}));
    assert_eq!(full["entries"].as_array().unwrap().len(), 6, "{full}");
    assert_eq!(
        full["entries"][1]["update"]["content"]["text"],
        "one-two-three"
    );
    w.kill_daemon();
    w.start();
    c = w.client();
    let mut entries = Vec::new();
    let mut before = Value::Null;
    loop {
        let page = c.ok("transcript.get", json!({"id":id,"limit":1,"before":before}));
        assert_eq!(
            page["cursor"], full["cursor"],
            "page {page}; before {before}"
        );
        assert_eq!(page["unavailableLaunches"], json!([]));
        let mut older = page["entries"].as_array().unwrap().clone();
        older.append(&mut entries);
        entries = older;
        before = page["before"].clone();
        if before.is_null() {
            break;
        }
    }
    assert_eq!(Value::Array(entries), full["entries"]);
    for limit in [0, 1001] {
        assert!(
            c.call("transcript.get", json!({"id":id,"limit":limit}))
                .is_err()
        );
    }
    // Missing history is explicit, not silently represented as an empty session.
    fs::remove_file(w.dir(&id).join("events.1.log")).unwrap();
    let page = c.ok("transcript.get", json!({"id":id}));
    assert_eq!(page["unavailableLaunches"], json!([1]));
    assert_eq!(page["entries"].as_array().unwrap().len(), 4);
}

#[test]
fn live_restart_reads_only_the_current_launch_not_older_logs() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w, "live-only", "old launch");
    c.idle(&id);
    c.park(&id);
    c.ok("agents.send", json!({"id":id,"text":"live launch"}));
    c.idle(&id);
    let old = w.dir(&id).join("events.1.log");
    let saved = w.dir(&id).join("saved-history");
    fs::rename(&old, &saved).unwrap();
    fs::create_dir(&old).unwrap(); // deterministic read failure if restore touches history
    w.kill_daemon();
    w.start();
    c = w.client();
    // This waits for the live codec to catch up. Old restore would fail on
    // events.1.log, and then refuse to launch over the existing live shim.
    c.ok("agents.send", json!({"id":id,"text":"after restart"}));
    fs::remove_dir(&old).unwrap();
    fs::rename(saved, &old).unwrap();
    until(|| {
        c.ok("transcript.get", json!({"id":id}))["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["update"]["content"]["text"] == "ok: after restart")
    });
    c.idle(&id);
    c.park(&id);
    let t = c.ok("transcript.get", json!({"id":id}));
    assert_eq!(t["entries"].as_array().unwrap().len(), 6, "{t}");
}

#[test]
fn live_launch_is_served_from_memory_and_pages_into_finished_launches() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w, "live-mem", "finished launch");
    c.idle(&id);
    c.park(&id);
    c.ok("agents.send", json!({"id":id,"text":"live one"}));
    c.idle(&id);
    // Reading the live log now fails; transcript.get must not need it.
    let live = w.dir(&id).join("events.2.log");
    fs::set_permissions(&live, fs::Permissions::from_mode(0o000)).unwrap();
    c.ok("agents.send", json!({"id":id,"text":"live two"}));
    until(|| {
        c.ok("transcript.get", json!({"id":id}))["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["update"]["content"]["text"] == "ok: live two")
    });
    c.idle(&id);
    let full = c.ok("transcript.get", json!({"id":id}));
    let texts: Vec<_> = full["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["update"]["content"]["text"].clone())
        .collect();
    assert_eq!(texts.len(), 6, "{full}");
    assert_eq!(texts[5], "ok: live two");
    let mut entries = Vec::new();
    let mut before = Value::Null;
    loop {
        let page = c.ok("transcript.get", json!({"id":id,"limit":1,"before":before}));
        let mut older = page["entries"].as_array().unwrap().clone();
        older.append(&mut entries);
        entries = older;
        before = page["before"].clone();
        if before.is_null() {
            break;
        }
    }
    assert_eq!(Value::Array(entries), full["entries"]);
    fs::set_permissions(&live, fs::Permissions::from_mode(0o600)).unwrap();
    c.park(&id);
}

#[test]
fn cli_show_pages_to_the_start() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    // Three launches of 400 tool rows: more than one 1000-entry page.
    let tools: Vec<_> = (0..400).map(|_| json!({"name":"t","result":"r"})).collect();
    let task = |n: usize| {
        format!(
            "fake:{}",
            json!({"reply":format!("done {n}"),"tools":tools})
        )
    };
    let id = c.spawn(&w, "long", &task(1));
    c.idle(&id);
    c.park(&id);
    for n in [2, 3] {
        c.ok("agents.send", json!({"id":id,"text":task(n)}));
        until(|| {
            c.ok("transcript.get", json!({"id":id,"limit":1}))["entries"][0]["update"]["content"]["text"]
                == format!("done {n}")
        });
        c.idle(&id);
        c.park(&id);
    }
    let out = w.cmd().args(["show", "long"]).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.starts_with("> fake:"), "{}", &stdout[..80]);
    assert_eq!(stdout.lines().count(), 3 * 402, "{stdout}");
    assert!(stdout.ends_with("done 3\n"));
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_remove_refuses_live_then_reuses_name_and_never_deletes_sessions() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w, "reuse", "hello");
    c.idle(&id);
    assert!(c.call("agents.remove", json!({"id":id})).is_err());
    c.park(&id);
    let session_dir = w.path("home/data/demi/pi-sessions").join(&id);
    let sessions: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert!(!sessions.is_empty());
    fs::write(w.dir(&id).join("unowned-marker"), "keep").unwrap();
    // The shim may still be exiting after ack; refusal is safe and retriable.
    until(|| c.call("agents.remove", json!({"id":id})).is_ok());
    assert!(sessions.iter().all(|p| p.is_file()));
    assert!(w.dir(&id).join("unowned-marker").is_file());
    assert!(!w.dir(&id).join("events.1.log").exists());
    assert!(c.call("transcript.get", json!({"id":id})).is_err());
    let id2 = c.spawn(&w, "reuse", "again");
    assert_ne!(id, id2);
    c.idle(&id2);
    c.park(&id2);
    until(|| !lock_held(&w.dir(&id2)));
    assert!(w.cli(&["remove", "reuse"]).contains("reuse: removed"));
    assert!(w.cli(&["ls", "--json"]).contains("[]"));
}

fn lock_held(dir: &std::path::Path) -> bool {
    use nix::fcntl::{Flock, FlockArg};
    let Ok(f) = fs::OpenOptions::new()
        .write(true)
        .open(dir.join("shim.lock"))
    else {
        return false;
    };
    Flock::lock(f, FlockArg::LockExclusiveNonblock).is_err()
}

#[test]
fn removal_offers_workspace_forget_but_refuses_an_active_shared_user() {
    let mut w = World::new();
    w.jj(&["git", "init", "--colocate"]);
    fs::write(w.path("work/source.txt"), "base\n").unwrap();
    w.jj(&["describe", "-m", "base"]);
    w.jj(&["bookmark", "create", "main", "-r", "@"]);
    w.start();
    let mut c = w.client();
    let owner = c.ok("agents.spawn",json!({"name":"owner","role":"worker","cwd":w.path("work"),"task":"own","workspace":{"kind":"isolated","base":"main"}}))["id"].as_str().unwrap().to_owned();
    c.idle(&owner);
    let row = c.ok("agents.get", json!({"id":owner}))["row"].clone();
    let ws_path = PathBuf::from(row["cwd"].as_str().unwrap());
    let ws_id = row["workspaceId"].as_str().unwrap();
    let reviewer = c.ok("agents.spawn",json!({"name":"reviewer","role":"worker","cwd":w.path("work"),"task":"review","workspace":{"kind":"join","workspace_id":ws_id}}))["id"].as_str().unwrap().to_owned();
    c.idle(&reviewer);
    c.park(&owner);
    let refused = c
        .call("agents.remove", json!({"id":owner,"workspace":"forget"}))
        .unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("still used by agent(s): reviewer"),
        "{refused}"
    );
    assert!(ws_path.is_dir());
    c.park(&reviewer);
    // A parked agent can still be resumed there: removing another agent
    // must not delete the workspace under it.
    let refused = c
        .call("agents.remove", json!({"id":owner,"workspace":"forget"}))
        .unwrap_err();
    assert!(refused["message"].as_str().unwrap().contains("reviewer"));
    fs::write(ws_path.join("unsaved.txt"), "agent edit\n").unwrap();
    // Removed together, the shared workspace is forgotten by its last user.
    let out = w.cli(&["remove", "reviewer", "owner", "--forget-workspace"]);
    assert!(
        out.contains("reviewer: removed") && out.contains("owner: removed"),
        "{out}"
    );
    assert!(!ws_path.exists());
    let log = w.jj(&[
        "log",
        "-r",
        "all()",
        "--summary",
        "--no-graph",
        "-T",
        "\"\"",
    ]);
    assert!(
        log.contains("unsaved.txt"),
        "removal's forget snapshots before deleting: {log}"
    );
    assert!(
        w.path("work/source.txt").is_file(),
        "owner's checkout untouched"
    );
}

#[test]
fn kept_workspace_message_and_forgetting_a_missing_workspace_dir() {
    let mut w = World::new();
    w.jj(&["git", "init", "--colocate"]);
    fs::write(w.path("work/source.txt"), "base\n").unwrap();
    w.jj(&["describe", "-m", "base"]);
    w.jj(&["bookmark", "create", "main", "-r", "@"]);
    w.start();
    let mut c = w.client();
    let mut isolated = |name: &str| {
        let id = c.ok("agents.spawn",json!({"name":name,"role":"worker","cwd":w.path("work"),"task":"go","workspace":{"kind":"isolated","base":"main"}}))["id"].as_str().unwrap().to_owned();
        c.idle(&id);
        let cwd = c.ok("agents.get", json!({"id":id}))["row"]["cwd"]
            .as_str()
            .unwrap()
            .to_owned();
        c.park(&id);
        cwd
    };
    let kept = isolated("kept");
    let gone = isolated("gone");
    let pre = isolated("pre");
    assert!(w.cli(&["forget", "pre"]).contains("pre: forgotten"));
    let out = w.cli(&["remove", "pre"]);
    assert!(!out.contains("Workspace kept"), "already forgotten: {out}");
    assert!(PathBuf::from(&pre).is_dir());
    let out = w.cli(&["remove", "kept"]);
    assert!(
        out.contains(&format!(
            "Workspace kept at {kept}; forget it from its repo with `jj workspace forget demi-"
        )),
        "{out}"
    );
    assert!(
        out.contains("run `demi forget kept` before `demi remove`"),
        "{out}"
    );
    assert!(PathBuf::from(&kept).is_dir());
    let jj_name = out
        .split("`jj workspace forget ")
        .nth(1)
        .unwrap()
        .split('`')
        .next()
        .unwrap();
    // A workspace directory deleted by hand is still forgotten in jj.
    fs::remove_dir_all(&gone).unwrap();
    assert!(
        w.cli(&["remove", "gone", "--forget-workspace"])
            .contains("gone: removed")
    );
    let names = w.jj(&["workspace", "list", "-T", "name ++ \"\\n\""]);
    assert_eq!(
        names
            .lines()
            .filter(|n| n.starts_with("demi-"))
            .collect::<Vec<_>>(),
        [jj_name],
        "{names}"
    );
    w.jj(&["workspace", "forget", jj_name]);
}

#[test]
fn configured_zero_retention_prunes_only_finished_launch_artifacts() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let old = c.spawn(&w, "old", "finished");
    c.idle(&old);
    c.park(&old);
    let live = c.spawn(&w, "live", "still here");
    c.idle(&live);
    fs::write(w.dir(&old).join("unknown.log"), "keep").unwrap();
    w.kill_daemon();
    fs::write(
        w.path("home/config/demi/config.toml"),
        "[logs]\nretention_days = 0\n",
    )
    .unwrap();
    w.start();
    c = w.client();
    until(|| !w.dir(&old).join("events.1.log").exists());
    assert!(w.dir(&live).join("events.1.log").is_file());
    assert!(w.dir(&old).join("unknown.log").is_file());
    assert!(w.path("home/data/demi/pi-sessions").join(&old).is_dir());
    let t = c.ok("transcript.get", json!({"id":old}));
    assert_eq!(t["unavailableLaunches"], json!([1]));
    assert!(t["entries"].as_array().unwrap().is_empty());
    let out = w.cmd().args(["show", "old"]).output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "launch 1's log expired after 0 days (logs.retention_days); Pi's session file still has it\n"
    );
    c.idle(&live);
    c.park(&live);
}
