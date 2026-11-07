//! Cross-ticket regressions: use the real daemon/shim and fake harness only.
use super::*;

mod base;
mod director_name;
mod requests;

fn sql(w: &World, query: &str) -> Value {
    let out = Command::new("python3").args(["-c", "import sqlite3,json,sys; c=sqlite3.connect(sys.argv[1]); r=c.execute(sys.argv[2]).fetchall(); c.commit(); print(json.dumps(r))"])
        .arg(w.path("home/state/demi/demi.db")).arg(query).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn delayed_rate_limit_exit_survives_restart_and_explicit_resume_or_send_continues() {
    for action in ["resume", "send"] {
        let mut w = World::new();
        let wrapper = w.path("delayed-exit.py");
        fs::write(
            &wrapper,
            r#"import os,subprocess,sys,time
child=subprocess.Popen([sys.argv[1],'fake-pi']+sys.argv[2:],stdin=sys.stdin,stdout=sys.stdout)
code=child.wait()
gate=os.environ.get('DEMI_TEST_EXIT_GATE')
if gate and '--mode' in sys.argv:
    open(gate+'.closing','w').close()
    while not os.path.exists(gate+'.release'): time.sleep(.01)
sys.exit(code)
"#,
        )
        .unwrap();
        let command = json!(["python3", wrapper, BIN]);
        w.start_with_pi(command.clone());
        let mut c = w.client();
        let gate = w.path("exit-gate");
        let id = c.ok(
            "agents.spawn",
            json!({
                "role":"worker", "cwd":w.path("work"),
                "task":fake(json!({"error":"429 rate limit"})),
                "env":{"DEMI_TEST_EXIT_GATE":gate}
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(wait(|| w.path("exit-gate.closing").exists()));
        let terminal = json!({"state":"stopped", "reason":"rate_limited"});
        assert_eq!(c.row(&id)["lifecycle"], terminal);
        let launches = sql(&w, "SELECT COUNT(*) FROM launches");
        assert_eq!(sql(&w, "SELECT stop_intent FROM agents")[0][0], "\"park\"");
        assert!(
            !w.agent_dir(&id).join("exit.1.json").exists(),
            "supervised process is still closing"
        );

        w.kill_daemon();
        w.start_with_pi(command);
        c = w.client();
        // Query immediately while the deterministic gate is still closed:
        // reconciliation must not transiently erase the terminal reason.
        assert_eq!(c.row(&id)["lifecycle"], terminal);
        assert_eq!(sql(&w, "SELECT stop_intent FROM agents")[0][0], "\"park\"");
        fs::write(w.path("exit-gate.release"), "").unwrap();
        assert!(wait(
            || sql(&w, "SELECT stop_intent FROM agents")[0][0] == Value::Null
        ));
        assert_eq!(c.row(&id)["lifecycle"], terminal);
        assert_eq!(
            sql(&w, "SELECT COUNT(*) FROM launches"),
            launches,
            "no automatic relaunch"
        );
        assert_eq!(
            sql(
                &w,
                "SELECT COUNT(*) FROM admissions WHERE intent IS NOT NULL"
            )[0][0],
            0
        );
        assert_eq!(
            c.messages(&id)
                .iter()
                .filter(|(kind, _)| kind == "user_message_chunk")
                .count(),
            1
        );

        if action == "resume" {
            c.ok("agents.resume", json!({"id":id}));
        } else {
            c.ok("agents.send", json!({"id":id,"text":"owner continuation"}));
        }
        assert!(wait(|| c
            .messages(&id)
            .iter()
            .any(|(kind, text)| kind == "agent_message_chunk"
                && text.contains("Re-check the current state"))));
        c.idle(&id);
        let transcript = c.transcript(&id);
        let users: Vec<_> = transcript["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["update"]["sessionUpdate"] == "user_message_chunk")
            .collect();
        assert_eq!(
            users.len(),
            2,
            "one original task and one explicit continuation"
        );
        let continuation = &users[1]["update"];
        assert!(
            continuation["content"]["text"]
                .as_str()
                .unwrap()
                .contains("previous turn stopped on a rate limit")
        );
        assert_eq!(
            continuation["_meta"]["demi"]["origin"],
            if action == "resume" { "demi" } else { "human" }
        );
        if action == "send" {
            assert!(
                continuation["content"]["text"]
                    .as_str()
                    .unwrap()
                    .ends_with("owner continuation")
            );
        }
        assert_eq!(sql(&w, "SELECT COUNT(*) FROM launches")[0][0], 2);
        assert_eq!(c.ok("agents.result", json!({"id":id}))["turn"], 2);
    }
}

#[test]
fn director_ensure_and_replacement_bypass_capacity_and_reparent_pending_results() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let blocker = c.spawn(&w.path("work"), "slot occupied");
    c.idle(&blocker);
    // Directors are exempt from max_running: ensure and replacement never queue.
    let old = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&old);
    assert_eq!(c.ok("director.ensure", json!({}))["id"], old);
    let current = c.ok("director.new", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(current, old);
    assert_eq!(c.row(&old)["role"], "worker");
    assert_eq!(c.row(&old)["lifecycle"]["state"], "stopped");
    c.idle(&current);
    c.ok("agents.stop", json!({"id":blocker,"mode":"kill"}));
    // Stop rather than park the director. Its worker settles a result that
    // must remain pending for manual recovery.
    c.ok("agents.stop", json!({"id":current,"mode":"kill"}));
    let mut owner = w.agent_client(&current);
    let child = owner.spawn(&w.path("work"), "pending across replacement");
    c.idle(&child);
    assert!(wait(|| sql(
        &w,
        &format!("SELECT COUNT(*) FROM deliveries WHERE parent_id='{current}' AND state='pending'")
    )[0][0]
        == 1));
    // The child holds the only worker slot, and the fresh director still runs.
    let fresh = c.ok("director.new", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(c.row(&fresh)["lifecycle"]["state"], "queued");
    assert_eq!(c.row(&child)["parentId"], fresh);
    assert_eq!(
        sql(
            &w,
            &format!("SELECT COUNT(*) FROM deliveries WHERE parent_id='{current}'")
        )[0][0],
        0
    );
    assert!(wait(|| c
        .messages(&fresh)
        .iter()
        .any(|(kind, text)| kind == "user_message_chunk"
            && text.contains(&child)
            && text.contains("turn=\"1\""))));
    c.idle(&fresh);
    assert!(wait(|| sql(
        &w,
        &format!("SELECT state FROM deliveries WHERE worker_id='{child}'")
    )[0][0]
        == "delivered"));
    assert_eq!(
        sql(
            &w,
            &format!("SELECT COUNT(*) FROM launches WHERE agent_id='{current}'")
        )[0][0],
        1,
        "old director is never relaunched by its pending delivery"
    );
}

#[test]
fn director_dispatched_workers_use_the_configured_default_workspace() {
    let mut w = World::new();
    fs::create_dir_all(w.path("home/config/demi")).unwrap();
    fs::write(
        w.path("home/config/demi/config.toml"),
        "[defaults]\nworkspace = 'isolated'\n",
    )
    .unwrap();
    let repo = w.repo("repo");
    // The default isolated base is trunk(); give this disposable repo one.
    w.jj(
        &repo,
        &[
            "config",
            "set",
            "--repo",
            "revset-aliases.\"trunk()\"",
            "@-",
        ],
    );
    w.start();
    let mut c = w.client();
    let d = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&d);
    let mut director = w.agent_client(&d);
    let child = director.spawn(&repo, "director dispatch");
    let row = c.idle(&child);
    assert!(row["workspaceId"].is_string(), "{row}");
    assert_ne!(row["cwd"], json!(repo), "child runs in its own workspace");
    let spec: Value = serde_json::from_str(
        sql(&w, &format!("SELECT spec FROM agents WHERE id='{child}'"))[0][0]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(spec["workspace"]["kind"], "isolated", "{spec}");
}

#[test]
fn parked_parent_delivery_queues_behind_existing_admission_without_duplicate_prompt() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let parent = c.spawn(&w.path("work"), "parent idle");
    c.idle(&parent);
    c.ok("agents.stop", json!({"id":parent,"mode":"park"}));
    let mut owner = w.agent_client(&parent);
    let child = owner.spawn(&w.path("work"), &slow("child result", 4, 100));
    // Busy once admitted, so it holds the only slot ahead of the parent.
    let ahead = c.spawn(&w.path("work"), &busy());
    c.idle(&child);
    c.until(&parent, "delivery relaunch waiting for capacity", |row| {
        row["lifecycle"]["state"] == "queued"
    });
    assert!(!w.agent_dir(&parent).join("launch.2.json").exists());
    c.ok("agents.stop", json!({"id":child,"mode":"park"}));
    c.working(&ahead);
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "queued");
    w.kill_daemon();
    w.start();
    c = w.client();
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "queued");
    c.ok("agents.stop", json!({"id":ahead,"mode":"park"}));
    assert!(wait(|| c.messages(&parent).iter().any(|(kind, text)| kind
        == "user_message_chunk"
        && text.starts_with("<agent-result"))));
    c.idle(&parent);
    let pushes = c
        .messages(&parent)
        .iter()
        .filter(|(kind, text)| kind == "user_message_chunk" && text.starts_with("<agent-result"))
        .count();
    assert_eq!(
        pushes, 1,
        "one durable result, not a duplicated queued prompt"
    );
}

#[test]
fn a_queued_slash_send_preflights_after_restart_and_never_reaches_the_model() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let parent = c.spawn(&w.path("work"), "idle");
    c.idle(&parent);
    c.ok("agents.stop", json!({"id":parent,"mode":"park"}));
    let blocker = c.spawn(&w.path("work"), &busy());
    c.working(&blocker);
    assert_eq!(
        c.ok("agents.send", json!({"id":parent,"text":"/panel"})),
        "queued"
    );
    w.kill_daemon();
    w.start();
    c = w.client();
    c.ok("agents.stop", json!({"id":blocker,"mode":"park"}));
    c.idle(&parent);
    assert!(wait(|| fs::read_to_string(
        w.agent_dir(&parent).join("events.2.log")
    )
    .unwrap_or_default()
    .contains("\"command\":\"get_commands\"")));
    let log = fs::read_to_string(w.agent_dir(&parent).join("events.2.log")).unwrap();
    assert!(
        !log.contains("\"message\":\"/panel\""),
        "attach-only queued command must not become a prompt: {log}"
    );
}
