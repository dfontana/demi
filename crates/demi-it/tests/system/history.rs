//! History and removal outcomes over the real daemon and explicit Pi wire scripts.
use crate::common;
use common::{BIN, Client, World, pi_pid, until, wait_for_child_exit};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

fn expect_task(world: &World, input: &str) {
    world.expect_prompt(input, "history task complete");
}

fn tool_batch(input: &str, output: &str, count: usize) -> Vec<serde_json::Value> {
    let mut emit = vec![
        json!({"reply":{"success":true,"data":{"disposition":"started"}}}),
        json!({"record":{"type":"agent_start"}}),
        json!({"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":input}]}}}),
    ];
    for index in 0..count {
        let id = format!("t{index}");
        emit.push(json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":id,"toolName":"t"}}}));
        emit.push(json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_end","toolCall":{"type":"toolCall","id":id,"name":"t","arguments":{}}}}}));
        emit.push(json!({"record":{"type":"tool_execution_start","toolCallId":id,"toolName":"t","args":{}}}));
        emit.push(json!({"record":{"type":"tool_execution_end","toolCallId":id,"toolName":"t","isError":false,"result":{"content":[{"type":"text","text":"r"}]}}}));
    }
    emit.extend([
        json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
        json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":output}}}),
        json!({"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":output}]}}}),
        json!({"record":{"type":"agent_end","messages":[],"willRetry":false}}),
        json!({"record":{"type":"agent_settled","aborted":false}}),
    ]);
    vec![json!({
        "expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},
        "emit":emit
    })]
}

impl World {
    fn for_history() -> Self {
        let world = Self::socket_only();
        fs::create_dir_all(world.path("home/config/demi")).unwrap();
        world
    }
    fn start_history(&mut self) {
        self.start_daemon(&[]);
    }
    fn kill_and_unlink_socket(&mut self) {
        self.kill_daemon();
        let _ = fs::remove_file(self.path("rt/demid.sock"));
    }
    fn work_jj(&self, args: &[&str]) -> String {
        self.jj(&self.path("work"), args)
    }
}
impl Client {
    fn park(&mut self, world: &World, id: &str) {
        self.ok("agents.stop", json!({"id":id,"mode":"park"}));
        until(|| self.ok("agents.get", json!({"id":id}))["row"]["lifecycle"]["state"] == "parked");
        until(|| !lock_held(&world.agent_dir(id)));
    }
}

#[test]
fn pages_across_relaunches_and_restart_without_duplicate_chunks() {
    let mut w = World::for_history();
    w.start_history();
    let mut c = w.client();
    w.expect_prompt("first history launch", "one-two-three");
    w.expect_prompt("second history launch", "reply to second launch");
    w.expect_prompt("third history launch", "reply to third launch");
    let id = c.spawn_named(&w.path("work"), "first history launch", "pages");
    c.idle(&id);
    c.park(&w, &id);
    for task in ["second history launch", "third history launch"] {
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
    w.start_history();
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
            .request("transcript.get", json!({"id":id,"limit":limit}))
            .unwrap_err();
        assert_eq!(error["code"], -32602, "limit {limit}: {error}");
        assert_eq!(
            error["message"], "transcript limit must be between 1 and 1000",
            "limit {limit}: {error}"
        );
    }
    // Missing history is explicit, not silently represented as an empty session.
    fs::remove_file(w.agent_dir(&id).join("events.1.log")).unwrap();
    let page = c.ok("transcript.get", json!({"id":id}));
    assert_eq!(page["unavailableLaunches"], json!([1]));
    assert_eq!(page["entries"].as_array().unwrap().len(), 4);
}

#[test]
fn restart_and_explicit_relaunch_do_not_need_older_logs() {
    let mut w = World::for_history();
    w.expect_prompt("old launch", "old reply");
    w.expect_prompt("live launch", "live reply");
    w.expect_prompt("after restart", "reply after daemon restart");
    w.start_history();
    let mut c = w.client();
    let id = c.spawn_named(&w.path("work"), "old launch", "live-only");
    c.idle(&id);
    c.park(&w, &id);
    w.assert_script_exit(&id, 1);
    c.ok("agents.send", json!({"id":id,"text":"live launch"}));
    c.idle(&id);
    let pid = pi_pid(&w, &id, 2);
    let old = w.agent_dir(&id).join("events.1.log");
    let saved = w.agent_dir(&id).join("saved-history");
    fs::rename(&old, &saved).unwrap();
    fs::create_dir(&old).unwrap(); // deterministic read failure if restore touches history
    w.restart();
    wait_for_child_exit(pid);
    c = w.client();
    assert_eq!(c.row(&id)["lifecycle"]["state"], "interrupted");
    assert!(!w.agent_dir(&id).join("launch.3.json").exists());
    // Neither reconciliation nor launching on a new send may need the old
    // journal; only transcript queries read historical launches.
    c.ok("agents.send", json!({"id":id,"text":"after restart"}));
    c.idle(&id);
    assert!(w.agent_dir(&id).join("launch.3.json").is_file());
    fs::remove_dir(&old).unwrap();
    fs::rename(saved, &old).unwrap();
    until(|| {
        c.ok("transcript.get", json!({"id":id}))["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["update"]["content"]["text"] == "reply after daemon restart")
    });
    c.idle(&id);
    c.park(&w, &id);
    w.assert_script_exit(&id, 3);
    let t = c.ok("transcript.get", json!({"id":id}));
    let texts: Vec<_> = t["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["update"]["content"]["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        [
            "old launch",
            "old reply",
            "live launch",
            "live reply",
            "after restart",
            "reply after daemon restart"
        ]
    );
}

#[test]
fn live_launch_is_served_from_memory_and_pages_into_finished_launches() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = World::for_history();
    w.start_history();
    let mut c = w.client();
    w.expect_prompt("finished launch", "finished reply");
    w.expect_prompt("live one", "live one reply");
    w.expect_prompt("live two", "ok: live two");
    let id = c.spawn_named(&w.path("work"), "finished launch", "live-mem");
    c.idle(&id);
    c.park(&w, &id);
    // The send returns with the row running, so the next send can't steer
    // this turn once the row is idle again.
    c.ok("agents.send", json!({"id":id,"text":"live one"}));
    c.idle(&id);
    // Reading the live log now fails; transcript.get must not need it.
    let live = w.agent_dir(&id).join("events.2.log");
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
    let mut w = World::for_history();
    w.start_history();
    let mut c = w.client();
    // Three launches of 400 tool rows: more than one 1000-entry page.
    for turn in 1..=3 {
        let input = format!("produce history page {turn}");
        w.expect_case("worker", tool_batch(&input, &format!("done {turn}"), 400));
    }
    let first = "produce history page 1";
    let id = c.spawn_named(&w.path("work"), first, "long");
    c.idle(&id);
    c.park(&w, &id);
    for n in [2, 3] {
        let task = format!("produce history page {n}");
        c.ok("agents.send", json!({"id":id,"text":task}));
        until(|| {
            c.ok("transcript.get", json!({"id":id,"limit":1}))["entries"][0]["update"]["content"]["text"]
                == format!("done {n}")
        });
        c.idle(&id);
        c.park(&w, &id);
    }
    let out = w
        .cmd(BIN)
        .args(["data", "transcript", "long"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.starts_with("> produce history page 1"),
        "{}",
        &stdout[..80]
    );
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
    let mut w = World::for_history();
    w.start_history();
    let mut c = w.client();
    expect_task(&w, "hello");
    expect_task(&w, "again");
    let id = c.spawn_named(&w.path("work"), "hello", "reuse");
    c.idle(&id);
    assert!(c.request("agents.remove", json!({"id":id})).is_err());
    c.park(&w, &id);
    // The strict protocol-6 peer does not implement Pi's on-disk session
    // manager. Plant a session artifact so this lifecycle check can still
    // prove that removal leaves harness-owned history untouched.
    let session_dir = w.path("home/data/demi/pi-sessions").join(&id);
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(session_dir.join("fixture.jsonl"), "scripted session\n").unwrap();
    let sessions: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert!(!sessions.is_empty());
    fs::write(w.agent_dir(&id).join("unowned-marker"), "keep").unwrap();
    // Writer cleanup may still be finishing after ack; refusal is safe and retriable.
    until(|| c.request("agents.remove", json!({"id":id})).is_ok());
    assert!(sessions.iter().all(|p| p.is_file()));
    assert!(w.agent_dir(&id).join("unowned-marker").is_file());
    assert!(!w.agent_dir(&id).join("events.1.log").exists());
    assert!(c.request("transcript.get", json!({"id":id})).is_err());
    let id2 = c.spawn_named(&w.path("work"), "again", "reuse");
    assert_ne!(id, id2);
    c.idle(&id2);
    c.park(&w, &id2);
    until(|| !lock_held(&w.agent_dir(&id2)));
    assert!(
        w.ok(&["agent", "remove", "reuse"])
            .contains("reuse: removed")
    );
    assert!(w.ok(&["agent", "ls", "--json"]).contains("[]"));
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
    let mut w = World::for_history();
    w.work_jj(&["git", "init", "--colocate"]);
    fs::write(w.path("work/source.txt"), "base\n").unwrap();
    w.work_jj(&["describe", "-m", "base"]);
    w.work_jj(&["bookmark", "create", "main", "-r", "@"]);
    w.start_history();
    let mut c = w.client();
    expect_task(&w, "own");
    expect_task(&w, "review");
    let owner = c.id("agents.spawn",json!({"name":"owner","role":"worker","cwd":w.path("work"),"task":"own","workspace":{"kind":"isolated","base":"main"}}));
    c.idle(&owner);
    let row = c.ok("agents.get", json!({"id":owner}))["row"].clone();
    let ws_path = PathBuf::from(row["cwd"].as_str().unwrap());
    let ws_id = row["workspaceId"].as_str().unwrap();
    let reviewer = c.id("agents.spawn",json!({"name":"reviewer","role":"worker","cwd":w.path("work"),"task":"review","workspace":{"kind":"join","workspace_id":ws_id}}));
    c.idle(&reviewer);
    c.park(&w, &owner);
    let refused = c
        .request("agents.remove", json!({"id":owner,"workspace":"forget"}))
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
        .request("agents.remove", json!({"id":owner,"workspace":"forget"}))
        .unwrap_err();
    assert!(refused["message"].as_str().unwrap().contains("reviewer"));
    // The TUI's forget-and-keep choice runs the same checks: a dormant user
    // refuses it, and nothing is forgotten.
    let refused = c
        .request(
            "agents.remove",
            json!({"id":owner,"workspace":"forget_keep_dir"}),
        )
        .unwrap_err();
    assert!(refused["message"].as_str().unwrap().contains("reviewer"));
    assert!(
        w.work_jj(&["workspace", "list"])
            .contains(row["jjWorkspace"].as_str().unwrap())
    );
    fs::write(ws_path.join("unsaved.txt"), "agent edit\n").unwrap();
    // Remove the joiner first; the creator then forgets its workspace.
    let out = w.ok(&["agent", "remove", "reviewer", "owner"]);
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
fn kept_workspace_message_and_default_cleanup_of_a_missing_workspace_dir() {
    let mut w = World::for_history();
    w.work_jj(&["git", "init", "--colocate"]);
    fs::write(w.path("work/source.txt"), "base\n").unwrap();
    w.work_jj(&["describe", "-m", "base"]);
    w.work_jj(&["bookmark", "create", "main", "-r", "@"]);
    w.start_history();
    let mut c = w.client();
    let mut isolated = |name: &str| {
        let task = format!("go {name}");
        expect_task(&w, &task);
        let id = c.id("agents.spawn",json!({"name":name,"role":"worker","cwd":w.path("work"),"task":task,"workspace":{"kind":"isolated","base":"main"}}));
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
    let pre_id = w.row("pre")["id"].as_str().unwrap().to_owned();
    c.ok("workspaces.forget", json!({"id":pre_id,"deleteDir":false}));
    let refused = w.demi(&["agent", "remove", "pre"]);
    assert!(!refused.status.success());
    let refusal = String::from_utf8_lossy(&refused.stderr);
    assert!(refusal.contains("workspace already forgotten"), "{refusal}");
    assert!(refusal.contains("--keep-workspace"), "{refusal}");
    let out = w.ok(&["agent", "remove", "pre", "--keep-workspace"]);
    assert!(!out.contains("Workspace kept"), "already forgotten: {out}");
    assert!(PathBuf::from(&pre).is_dir());
    let out = w.ok(&["agent", "remove", "kept", "--keep-workspace"]);
    assert!(
        out.contains(&format!("Workspace kept at {kept}."))
            && out.contains("Once no agent uses it and you've saved unmerged work, you can unregister it from its repo with"),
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
    assert!(w.ok(&["agent", "remove", "gone"]).contains("gone: removed"));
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
fn configured_zero_retention_prunes_finished_artifacts_but_preserves_fresh_live_launches() {
    let mut w = World::for_history();
    w.start_history();
    let mut c = w.client();
    expect_task(&w, "finished");
    expect_task(&w, "before restart");
    let old = c.spawn_named(&w.path("work"), "finished", "old");
    c.idle(&old);
    c.park(&w, &old);
    let interrupted = c.spawn_named(&w.path("work"), "before restart", "interrupted");
    c.idle(&interrupted);
    let pid = pi_pid(&w, &interrupted, 1);
    fs::write(w.agent_dir(&old).join("unknown.log"), "keep").unwrap();
    w.kill_and_unlink_socket();
    w.config("[logs]\nretention_days = 0\n");
    w.start_history();
    c = w.client();
    wait_for_child_exit(pid);
    until(|| !w.agent_dir(&old).join("events.1.log").exists());
    until(|| !w.agent_dir(&interrupted).join("events.1.log").exists());
    assert_eq!(c.row(&interrupted)["lifecycle"]["state"], "interrupted");
    assert!(!w.agent_dir(&interrupted).join("launch.2.json").exists());
    assert!(w.agent_dir(&old).join("unknown.log").is_file());
    assert!(w.path("home/data/demi/pi-sessions").join(&old).is_dir());
    let t = c.ok("transcript.get", json!({"id":old}));
    assert_eq!(t["unavailableLaunches"], json!([1]));
    assert!(t["entries"].as_array().unwrap().is_empty());
    let out = w
        .cmd(BIN)
        .args(["data", "transcript", "old"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "launch 1's history is incomplete (log missing or damaged; retention 0 days). Check Pi's session file for the original conversation.\n"
    );
    expect_task(&w, "fresh live");
    let fresh = c.spawn_named(&w.path("work"), "fresh live", "fresh");
    c.idle(&fresh);
    assert!(w.agent_dir(&fresh).join("events.1.log").is_file());
    c.park(&w, &fresh);
}
