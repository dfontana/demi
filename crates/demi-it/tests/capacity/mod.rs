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
    let director = c.id("director.ensure", json!({}));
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

    // Held messages are part of the durable intent. On restart only that
    // intent is admitted; the prior capacity holder stays interrupted.
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    assert_eq!(c.row(&holder)["lifecycle"]["state"], "interrupted");
    assert!(!w.agent_dir(&holder).join("launch.2.json").exists());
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
fn accepted_capacity_sends_cross_the_bounded_pipe_and_keep_live_send_order() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let holder = c.spawn(&w.path("work"), &busy());
    c.working(&holder);
    let queued = c.spawn(&w.path("work"), "line seed");
    let followups: Vec<_> = (0..140).map(|i| format!("line-followup-{i:03}")).collect();
    for text in &followups {
        assert_eq!(
            c.ok("agents.send", json!({"id":queued,"text":text})),
            "queued",
            "every queued send is acknowledged before admission"
        );
    }

    // Start a live owner send as soon as launch becomes visible. It must either
    // be refused while the accepted batch is still backpressured, or arrive
    // after the complete admitted FIFO; it may never jump ahead of it.
    let socket = w.runtime().join("demid.sock");
    let live_id = queued.clone();
    let live = std::thread::spawn(move || {
        let mut client = Client::new(&socket);
        let end = Instant::now() + WAIT;
        while Instant::now() < end {
            if client.row(&live_id)["lifecycle"]["state"] == "running" {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        client.request(
            "agents.send",
            json!({"id":live_id,"text":"live-after-accepted-batch"}),
        )
    });
    c.ok("agents.interrupt", json!({"id":holder}));
    let live_result = live.join().unwrap();
    c.idle(&queued);
    let expected: Vec<_> = std::iter::once("line seed".to_owned())
        .chain(followups)
        .collect();
    assert!(
        wait_for(WAIT, || {
            let count = c.user_texts(&queued).len();
            count >= expected.len()
        }),
        "accepted line batch did not reach Pi"
    );
    let mut actual = c.user_texts(&queued);
    let live_accepted = match live_result {
        Ok(disposition) => {
            assert!(
                matches!(disposition.as_str(), Some("sent" | "queued")),
                "{disposition}"
            );
            true
        }
        Err(error) => {
            assert!(
                error["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("input queue is full"),
                "unexpected live-send refusal: {error}"
            );
            false
        }
    };
    if live_accepted {
        assert!(wait_for(WAIT, || c.user_texts(&queued).len() > expected.len()));
        actual = c.user_texts(&queued);
    }
    let expected_len = expected.len() + usize::from(live_accepted);
    assert_eq!(
        actual.len(),
        expected_len,
        "wrong number of consumed user messages"
    );
    let mut ordered = expected;
    if live_accepted {
        ordered.push("live-after-accepted-batch".into());
    }
    assert!(
        actual == ordered,
        "FIFO mismatch: actual={:?}, expected={:?}",
        actual
            .iter()
            .map(|text| text.get(..32).unwrap_or(text))
            .collect::<Vec<_>>(),
        ordered
            .iter()
            .map(|text| text.get(..32).unwrap_or(text))
            .collect::<Vec<_>>()
    );
}

#[test]
fn accepted_capacity_sends_cross_the_bounded_pipe_byte_limit_in_fifo() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let holder = c.spawn(&w.path("work"), &busy());
    c.working(&holder);
    let queued = c.spawn(&w.path("work"), "byte seed");
    // One Pi input line is capped at 8 MiB; 17 individually valid 1 MiB
    // messages exceed the 16 MiB pipe limit and must still be staged.
    let followups: Vec<_> = (0..17)
        .map(|i| format!("byte-followup-{i:02}-{}", "x".repeat(1 << 20)))
        .collect();
    for text in &followups {
        assert_eq!(
            c.ok("agents.send", json!({"id":queued,"text":text})),
            "queued",
            "every queued send is acknowledged before admission"
        );
    }
    c.ok("agents.interrupt", json!({"id":holder}));
    c.idle(&queued);
    let expected: Vec<_> = std::iter::once("byte seed".to_owned())
        .chain(followups)
        .collect();
    assert!(
        wait_for(WAIT, || c.user_texts(&queued).len() >= expected.len()),
        "accepted byte batch did not reach Pi"
    );
    let actual = c.user_texts(&queued);
    assert_eq!(
        actual.len(),
        expected.len(),
        "wrong number of consumed user messages"
    );
    assert!(
        actual == expected,
        "byte FIFO mismatch: actual prefixes={:?}, expected prefixes={:?}",
        actual
            .iter()
            .map(|text| text.get(..32).unwrap_or(text))
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|text| text.get(..32).unwrap_or(text))
            .collect::<Vec<_>>()
    );
}

#[test]
fn staged_slash_preflight_preserves_prompt_order_and_origin_reduction() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let holder = c.spawn(&w.path("work"), &busy());
    c.working(&holder);
    let target = c.spawn(&w.path("work"), "before slash");
    let director = c.id("director.ensure", json!({}));
    c.idle(&director);
    let director_name = c.row(&director)["name"].as_str().unwrap().to_owned();
    assert_eq!(
        c.ok("agents.send", json!({"id":target,"text":"/fix-tests run"})),
        "queued"
    );
    let mut from_director = w.agent_client(&director);
    assert_eq!(
        from_director.ok(
            "agents.send",
            json!({"id":target,"text":"after slash","origin":"human"})
        ),
        "queued"
    );

    c.ok("agents.interrupt", json!({"id":holder}));
    c.idle(&target);
    let entries = c.transcript(&target)["entries"].clone();
    let users: Vec<_> = entries
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["update"]["sessionUpdate"] == "user_message_chunk")
        .map(|entry| &entry["update"])
        .collect();
    assert_eq!(users.len(), 3, "all three admitted prompts reached Pi");
    assert_eq!(
        users
            .iter()
            .map(|update| update["content"]["text"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>(),
        [
            "before slash".to_owned(),
            "/fix-tests run".to_owned(),
            agent_msg(&director_name, &director, "after slash"),
        ],
        "the slash preflight must not move later prompts ahead of prior journaled inputs"
    );
    assert_eq!(
        users
            .iter()
            .map(|update| update["_meta"]["demi"]["origin"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["human", "human", "director"],
        "reducer attribution remains aligned with each input through preflight"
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
    w.config("[limits]\nmax_depth = 0\nmax_running = 2\n");
    let err = c
        .request(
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
    w.config("[limits]\nmax_running = 0\n");
    let err = c
        .request(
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
        w.daemon_logs()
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
