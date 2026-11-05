//! Capacity after the 2026-11-05 dogfood: only workers mid-turn (and not
//! blocked in a native `wait`) hold slots; sends to queued agents are held;
//! `[limits]` reloads without a restart; usage refreshes mid-run.

use super::*;

#[test]
fn capacity_waiting_or_idle_parents_hold_no_slot_their_children_need() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let parent = c.spawn(&w.path("work"), &busy());
    c.working(&parent);
    let child = w.agent_client(&parent).spawn(&w.path("work"), "child task");
    assert_eq!(
        c.row(&child)["lifecycle"]["state"],
        "queued",
        "a parent mid-turn holds the only slot"
    );

    // The parent blocks in a native wait on its child: it frees its slot,
    // so the child is admitted (by the periodic re-check) and settles.
    let sock = w.runtime().join("demid.sock");
    let (parent_id, child_id) = (parent.clone(), child.clone());
    let waiter = std::thread::spawn(move || {
        let mut p = Client::connect(&sock);
        p.ok(
            "hello",
            json!({"client":"bridge","protocolVersion":PROTOCOL_VERSION,"agentId":parent_id}),
        );
        p.ok("agents.wait", json!({"ids":[child_id],"timeoutMs":30_000}))
    });
    c.idle(&child);
    assert!(c.user_texts(&child).iter().any(|t| t == "child task"));
    let woke = waiter.join().unwrap();
    assert_eq!(woke["deliveries"][0]["workerId"], child, "{woke}");

    // Back from its wait and still mid-turn, the parent holds the slot again.
    let next = c.spawn(&w.path("work"), "next task");
    assert_eq!(c.row(&next)["lifecycle"]["state"], "queued");
    // Settled but alive, it holds none: the queue drains at once.
    c.ok("agents.interrupt", json!({"id":parent}));
    c.idle(&next);
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "running");
    assert_eq!(c.row(&parent)["status"], "idle");
    // An idle worker never blocks a new dispatch.
    let more = c.spawn(&w.path("work"), "admitted beside idle workers");
    c.idle(&more);
}

#[test]
fn capacity_sends_to_a_queued_agent_are_held_durably_and_delivered_on_admission() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let holder = c.spawn(&w.path("work"), &busy());
    c.working(&holder);
    let queued = c.spawn(&w.path("work"), "first task");
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    assert_eq!(
        c.ok("agents.send", json!({"id":queued,"text":"second note"})),
        "queued"
    );
    assert_eq!(
        c.ok(
            "agents.send",
            json!({"id":queued,"text":"third note","mode":"follow_up"})
        ),
        "queued"
    );
    // An agent's send is held already attributed; the owner's stay plain.
    let director = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let director_name = c.row(&director)["name"].as_str().unwrap().to_owned();
    assert_eq!(
        w.agent_client(&director).ok(
            "agents.send",
            json!({"id":queued,"text":"director note","mode":"follow_up"})
        ),
        "queued"
    );
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    assert!(!w.agent_dir(&queued).exists(), "nothing launched yet");

    // Held messages are part of the durable intent.
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    c.ok("agents.stop", json!({"id":holder,"mode":"kill"}));
    c.until(&queued, "all held messages delivered", |r| {
        r["lifecycle"]["state"] == "running" && r["status"] == "idle"
    });
    let texts = wait_for(WAIT, || c.user_texts(&queued).len() >= 4);
    assert!(texts, "{:?}", c.user_texts(&queued));
    assert_eq!(
        c.user_texts(&queued),
        [
            "first task".to_owned(),
            "second note".to_owned(),
            "third note".to_owned(),
            agent_msg(&director_name, &director, "director note"),
        ]
    );
}

#[test]
fn capacity_limits_reload_from_config_without_a_restart() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let holder = c.spawn(&w.path("work"), &busy());
    c.working(&holder);
    let queued = c.spawn(&w.path("work"), "waits for a raised limit");
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "queued");

    // Raising the limit admits the queue with no restart and no other event.
    w.limits(2, 2);
    c.idle(&queued);
    assert_eq!(c.row(&holder)["lifecycle"]["state"], "running");

    // max_depth reloads too; an invalid edit keeps the last good limits.
    let config = w.path("home/config/demi/config.toml");
    fs::write(&config, "[limits]\nmax_depth = 0\nmax_running = 2\n").unwrap();
    let err = c
        .call(
            "agents.spawn",
            json!({"role":"worker","cwd":w.path("work"),"task":"too deep"}),
        )
        .unwrap_err();
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("maximum dispatch depth 0"),
        "{err}"
    );
    fs::write(&config, "[limits]\nmax_running = 0\n").unwrap();
    let err = c
        .call(
            "agents.spawn",
            json!({"role":"worker","cwd":w.path("work"),"task":"still too deep"}),
        )
        .unwrap_err();
    assert!(
        err["message"]
            .as_str()
            .unwrap()
            .contains("maximum dispatch depth 0"),
        "{err}"
    );
    assert!(
        w.daemon_log()
            .contains("config reload kept the previous [limits]")
    );
}

#[test]
fn usage_and_context_refresh_at_turn_end_while_the_run_continues() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), &slow("first turn", 1, 1_000));
    c.working(&id);
    // Queued behind the first turn: the run continues into a long second turn.
    c.ok(
        "agents.send",
        json!({"id":id,"text":busy(),"mode":"follow_up"}),
    );
    let row = c.until(&id, "usage while still mid-run", |r| {
        r["usage"]["context"]["window"].is_u64() && r["status"] != "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");
}
