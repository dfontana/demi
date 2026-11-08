//! Ticket 15: real daemon/shim/fake, isolated HOME, no harness credentials.
use serde_json::{Value, json};
use std::fs;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Stdio;
mod common;
use common::{BIN, Client, World, until};

impl World {
    fn new() -> Self {
        let mut world = Self::socket_only();
        fs::create_dir_all(world.path("home/config/demi")).unwrap();
        world
            .extra_env
            .push(("DEMI_SHIM_COMMAND".into(), json!([BIN, "shim"]).to_string()));
        world
    }
    fn start(&mut self) {
        self.starts += 1;
        let log = fs::File::create(self.path(&format!("daemon.{}.log", self.starts))).unwrap();
        self.daemon = Some(
            self.cmd(BIN)
                .arg("daemon")
                .stdin(Stdio::null())
                .stderr(log)
                .spawn()
                .unwrap(),
        );
        until(|| UnixStream::connect(self.path("rt/demid.sock")).is_ok());
    }
    fn kill_and_unlink_socket(&mut self) {
        self.kill_daemon();
        let _ = fs::remove_file(self.path("rt/demid.sock"));
    }
    fn dir(&self, id: &str) -> PathBuf {
        self.agent_dir(id)
    }
    fn work_jj(&self, args: &[&str]) -> String {
        self.jj(&self.path("work"), args)
    }
    fn cli(&self, args: &[&str]) -> String {
        let out = self.cmd(BIN).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}
impl Client {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, Value> {
        self.request(method, params)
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
    fn park(&mut self, world: &World, id: &str) {
        self.ok("agents.stop", json!({"id":id,"mode":"park"}));
        until(|| self.ok("agents.get", json!({"id":id}))["row"]["lifecycle"]["state"] == "parked");
        until(|| !lock_held(&world.agent_dir(id)));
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
    c.park(&w, &id);
    for task in ["two", "three"] {
        c.ok("agents.send", json!({"id":id,"text":task}));
        c.idle(&id);
        c.park(&w, &id);
    }
    let full = c.ok("transcript.get", json!({"id":id,"limit":1000}));
    assert_eq!(full["entries"].as_array().unwrap().len(), 6, "{full}");
    assert_eq!(
        full["entries"][1]["update"]["content"]["text"],
        "one-two-three"
    );
    w.kill_and_unlink_socket();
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
        let error = c
            .call("transcript.get", json!({"id":id,"limit":limit}))
            .unwrap_err();
        assert_eq!(error["code"], -32602, "limit {limit}: {error}");
        assert_eq!(
            error["message"], "transcript limit must be between 1 and 1000",
            "limit {limit}: {error}"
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
    c.park(&w, &id);
    c.ok("agents.send", json!({"id":id,"text":"live launch"}));
    c.idle(&id);
    let old = w.dir(&id).join("events.1.log");
    let saved = w.dir(&id).join("saved-history");
    fs::rename(&old, &saved).unwrap();
    fs::create_dir(&old).unwrap(); // deterministic read failure if restore touches history
    w.kill_and_unlink_socket();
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
    c.park(&w, &id);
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
    c.park(&w, &id);
    c.ok("agents.send", json!({"id":id,"text":"live one"}));
    // A send's receipt can precede agent_start, while the row is still idle.
    // Wait for this reply before the next send can steer the same turn.
    until(|| {
        c.ok("transcript.get", json!({"id":id}))["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["update"]["content"]["text"] == "ok: live one")
    });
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
    c.park(&w, &id);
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
    c.park(&w, &id);
    for n in [2, 3] {
        c.ok("agents.send", json!({"id":id,"text":task(n)}));
        until(|| {
            c.ok("transcript.get", json!({"id":id,"limit":1}))["entries"][0]["update"]["content"]["text"]
                == format!("done {n}")
        });
        c.idle(&id);
        c.park(&w, &id);
    }
    let out = w.cmd(BIN).args(["show", "long"]).output().unwrap();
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
    c.park(&w, &id);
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
    c.park(&w, &id2);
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
    w.work_jj(&["git", "init", "--colocate"]);
    fs::write(w.path("work/source.txt"), "base\n").unwrap();
    w.work_jj(&["describe", "-m", "base"]);
    w.work_jj(&["bookmark", "create", "main", "-r", "@"]);
    w.start();
    let mut c = w.client();
    let owner = c.ok("agents.spawn",json!({"name":"owner","role":"worker","cwd":w.path("work"),"task":"own","workspace":{"kind":"isolated","base":"main"}}))["id"].as_str().unwrap().to_owned();
    c.idle(&owner);
    let row = c.ok("agents.get", json!({"id":owner}))["row"].clone();
    let ws_path = PathBuf::from(row["cwd"].as_str().unwrap());
    let ws_id = row["workspaceId"].as_str().unwrap();
    let reviewer = c.ok("agents.spawn",json!({"name":"reviewer","role":"worker","cwd":w.path("work"),"task":"review","workspace":{"kind":"join","workspace_id":ws_id}}))["id"].as_str().unwrap().to_owned();
    c.idle(&reviewer);
    c.park(&w, &owner);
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
    c.park(&w, &reviewer);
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
    let log = w.work_jj(&[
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
    w.work_jj(&["git", "init", "--colocate"]);
    fs::write(w.path("work/source.txt"), "base\n").unwrap();
    w.work_jj(&["describe", "-m", "base"]);
    w.work_jj(&["bookmark", "create", "main", "-r", "@"]);
    w.start();
    let mut c = w.client();
    let mut isolated = |name: &str| {
        let id = c.ok("agents.spawn",json!({"name":name,"role":"worker","cwd":w.path("work"),"task":"go","workspace":{"kind":"isolated","base":"main"}}))["id"].as_str().unwrap().to_owned();
        c.idle(&id);
        let cwd = c.ok("agents.get", json!({"id":id}))["row"]["cwd"]
            .as_str()
            .unwrap()
            .to_owned();
        c.park(&w, &id);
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
    let names = w.work_jj(&["workspace", "list", "-T", "name ++ \"\\n\""]);
    assert_eq!(
        names
            .lines()
            .filter(|n| n.starts_with("demi-"))
            .collect::<Vec<_>>(),
        [jj_name],
        "{names}"
    );
    w.work_jj(&["workspace", "forget", jj_name]);
}

#[test]
fn configured_zero_retention_prunes_only_finished_launch_artifacts() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let old = c.spawn(&w, "old", "finished");
    c.idle(&old);
    c.park(&w, &old);
    let live = c.spawn(&w, "live", "still here");
    c.idle(&live);
    fs::write(w.dir(&old).join("unknown.log"), "keep").unwrap();
    w.kill_and_unlink_socket();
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
    let out = w.cmd(BIN).args(["show", "old"]).output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "launch 1's log expired after 0 days (logs.retention_days); Pi's session file still has it\n"
    );
    c.idle(&live);
    c.park(&w, &live);
}
