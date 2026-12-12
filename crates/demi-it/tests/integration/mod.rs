//! Cross-ticket regressions through the real daemon and scripted Pi RPC.
use super::*;

mod base;
mod director_name;
mod replay_and_retry;
mod requests;

use common::{pi_pid, pi_telemetry, pi_text_exchange, restored_resume_text, wait_for_child_exit};

fn delivered(c: &mut Client, child: &str, turn: u32, text: &str, output: &str) -> Value {
    let row = c.row(child);
    let name = row["name"].as_str().unwrap();
    let message = format!(
        "<agent-result id=\"{child}\" name=\"{name}\" turn=\"{turn}\" status=\"done\">\n{text}\n</agent-result>"
    );
    let mut exchange = pi_text_exchange(&message, output);
    exchange["expect"]["streamingBehavior"] = json!("followUp");
    exchange
}

fn hold(task: &str) -> Value {
    json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}}
    ]})
}

#[test]
fn delayed_rate_limit_exit_survives_restart_and_explicit_resume_or_send_continues() {
    for action in ["resume", "send"] {
        let mut w = World::new();
        let gate = w.pi_gate("delay Pi exit after its rate-limit settlement");
        w.expect_case("worker", vec![json!({"expect":{"type":"prompt","message":"hit rate limit","streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":"hit rate limit"}}},
            {"record":{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"429 rate limit"}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}},
            {"wait":gate.path()}
        ]})]);
        w.start();
        let mut c = w.client();
        let id = c.spawn(&w.path("work"), "hit rate limit");
        let delayed = gate.wait_for_peer();
        let pid = pi_pid(&w, &id, 1);
        let terminal = json!({"state":"stopped", "reason":"rate_limited"});
        c.until(&id, "rate-limited stop", |row| row["lifecycle"] == terminal);
        let launches = sql(&w, "SELECT COUNT(*) FROM launches");
        assert_eq!(
            serde_json::from_str::<Value>(
                sql(&w, "SELECT stop_intent FROM agents")[0][0]
                    .as_str()
                    .unwrap()
            )
            .unwrap(),
            json!({"mode":"park"})
        );
        assert!(common::process_alive(pid));
        assert!(!w.agent_dir(&id).join("exit.1.json").exists());
        assert!(c.request("agents.resume", json!({"id":id})).is_err());
        assert!(
            c.request("agents.send", json!({"id":id,"text":"too early"}))
                .is_err()
        );

        // Do not release the fixture: the guard must reap it independently
        // of EOF/normal Pi exit, and reconcile must preserve the stop reason.
        w.kill_daemon();
        w.start();
        c = w.client();
        assert_eq!(c.row(&id)["lifecycle"], terminal);
        wait_for_child_exit(pid);
        drop(delayed);
        let proof = w.agent_dir(&id).join("writer.headless-1.proof");
        assert!(wait(
            || fs::read_to_string(&proof).is_ok_and(|p| p == "headless-1 reaped\n")
        ));
        assert!(wait(
            || sql(&w, "SELECT stop_intent FROM agents")[0][0].is_null()
        ));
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

        let mut expected =
            restored_resume_text(&w, &id, "the previous turn stopped on a rate limit");
        if action == "send" {
            expected.push_str("\n\nowner continuation");
        }
        // No task from launch 1 is valid against the second launch's script.
        w.scripted(json!({"reusable":pi_telemetry(),"steps":[pi_text_exchange(&expected,"continued safely")]}));
        if action == "resume" {
            c.ok("agents.resume", json!({"id":id}));
        } else {
            c.ok("agents.send", json!({"id":id,"text":"owner continuation"}));
        }
        assert!(wait(|| c.messages(&id).iter().any(|(kind, text)| kind
            == "agent_message_chunk"
            && text == "continued safely")));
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
        c.ok("agents.stop", json!({"id":id,"mode":"park"}));
        w.assert_script_exit(&id, 2);
    }
}

#[test]
fn director_ensure_and_replacement_bypass_capacity_and_reparent_pending_results() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    w.expect_case("worker", vec![hold("slot occupied")]);
    let blocker = c.spawn(&w.path("work"), "slot occupied");
    c.working(&blocker);
    // Directors are exempt from max_running: ensure and replacement never queue.
    let old = c.id("director.ensure", json!({}));
    c.idle(&old);
    assert_eq!(c.ok("director.ensure", json!({}))["id"], old);
    let queued = w
        .agent_client(&old)
        .spawn(&w.path("work"), "queue a child of the old director");
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    let current = c.id("director.new", json!({}));
    assert_ne!(current, old);
    assert_eq!(c.row(&old)["role"], "worker");
    assert_eq!(c.row(&old)["lifecycle"]["state"], "stopped");
    c.idle(&current);
    assert_eq!(c.row(&queued)["parentId"], current);
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    assert_eq!(c.row(&blocker)["lifecycle"]["state"], "running");
    c.ok("agents.stop", json!({"id":queued,"mode":"kill"}));
    c.ok("agents.stop", json!({"id":blocker,"mode":"kill"}));
    // Stop rather than park the director. Its worker settles a result that
    // must remain pending for manual recovery.
    c.ok("agents.stop", json!({"id":current,"mode":"kill"}));
    let mut owner = w.agent_client(&current);
    w.expect_prompt("pending across replacement", "pending result");
    let child = owner.spawn(&w.path("work"), "pending across replacement");
    c.idle(&child);
    assert!(wait(|| sql(
        &w,
        &format!(
            "SELECT COUNT(*) FROM result_routes WHERE parent_id='{current}' AND state='pending'"
        )
    )[0][0]
        == 1));
    // The pending result moves to (and is accepted by) the fresh director.
    w.expect_case(
        "director",
        vec![delivered(
            &mut c,
            &child,
            1,
            "pending result",
            "result received",
        )],
    );
    let fresh = c.id("director.new", json!({}));
    assert_ne!(c.row(&fresh)["lifecycle"]["state"], "queued");
    assert_eq!(c.row(&child)["parentId"], fresh);
    assert_eq!(
        sql(
            &w,
            &format!("SELECT COUNT(*) FROM result_routes WHERE parent_id='{current}'")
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
        &format!(
            "SELECT state FROM result_routes route JOIN turn_results r ON route.result_id=r.id WHERE worker_id='{child}'"
        )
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
    w.config("[defaults]\nworkspace = 'isolated'\n");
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
    let d = c.id("director.ensure", json!({}));
    c.idle(&d);
    let mut director = w.agent_client(&d);
    let child = director.id("agents.spawn", json!({"role":"worker","cwd":repo}));
    let row = c.idle(&child);
    assert!(row["workspaceId"].is_string(), "{row}");
    assert_ne!(
        std::fs::canonicalize(row["cwd"].as_str().unwrap()).unwrap(),
        repo.canonicalize().unwrap(),
        "child runs in its own workspace"
    );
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
    w.expect_prompt("parent idle", "ready");
    let parent = c.spawn(&w.path("work"), "parent idle");
    c.idle(&parent);
    c.ok("agents.stop", json!({"id":parent,"mode":"park"}));
    let mut owner = w.agent_client(&parent);
    let release = w.pi_gate("child settlement");
    let mut work = pi_text_exchange("finish child", "child result");
    work["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":release.path()}));
    w.expect_case("worker", vec![work]);
    let child = owner.spawn(&w.path("work"), "finish child");
    c.working(&child);
    // Busy once admitted, so it holds the only slot ahead of the parent.
    w.expect_case("worker", vec![hold("occupy ahead")]);
    let ahead = c.spawn(&w.path("work"), "occupy ahead");
    assert_eq!(c.row(&ahead)["lifecycle"]["state"], "queued");
    w.expect_case(
        "worker",
        vec![delivered(
            &mut c,
            &child,
            1,
            "child result",
            "parent received",
        )],
    );
    release.release();
    c.idle(&child);
    c.until(&parent, "delivery relaunch waiting for capacity", |row| {
        row["lifecycle"]["state"] == "queued"
    });
    assert!(!w.agent_dir(&parent).join("launch.2.json").exists());
    c.ok("agents.stop", json!({"id":child,"mode":"park"}));
    c.working(&ahead);
    let prior_pid = pi_pid(&w, &ahead, 1);
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "queued");
    w.kill_daemon();
    w.start();
    c = w.client();
    assert_eq!(c.row(&ahead)["lifecycle"]["state"], "interrupted");
    wait_for_child_exit(prior_pid);
    // Restart drains the durable delivery intent once the old capacity
    // holder is interrupted, not by resuming any interrupted turn.
    assert!(wait(|| c.messages(&parent).iter().any(|(kind, text)| kind
        == "agent_message_chunk"
        && text == "parent received")));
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
    assert_eq!(
        sql(
            &w,
            "SELECT state FROM result_routes WHERE parent_id IS NOT NULL"
        )[0][0],
        "delivered"
    );
    c.ok("agents.stop", json!({"id":parent,"mode":"park"}));
    w.assert_script_exit(&parent, 2);
}

#[test]
fn a_queued_slash_send_preflights_after_restart_and_never_reaches_the_model() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let mut telemetry = pi_telemetry();
    let commands = telemetry
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|exchange| exchange["expect"]["type"] == "get_commands")
        .unwrap();
    commands["emit"][0]["reply"]["data"]["commands"] =
        json!([{"name":"panel","source":"extension","description":"Uses ui.custom()"}]);
    w.scripted(json!({"reusable":telemetry,"cases":[]}));
    w.expect_prompt("idle", "ready");
    w.expect_case("worker", vec![hold("keep slot")]);
    let parent = c.spawn(&w.path("work"), "idle");
    c.idle(&parent);
    c.ok("agents.stop", json!({"id":parent,"mode":"park"}));
    let blocker = c.spawn(&w.path("work"), "keep slot");
    c.working(&blocker);
    assert_eq!(
        c.ok("agents.send", json!({"id":parent,"text":"/panel"})),
        "queued"
    );
    w.kill_daemon();
    w.start();
    c = w.client();
    assert_eq!(c.row(&blocker)["lifecycle"]["state"], "interrupted");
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
