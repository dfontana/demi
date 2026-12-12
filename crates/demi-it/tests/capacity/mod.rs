//! Capacity after the 2026-11-05 dogfood: only workers mid-turn (and not
//! blocked in a native `wait`) hold slots; sends to queued agents are held;
//! `[limits]` reloads without a restart; usage refreshes mid-run.

use super::*;

mod lifecycle;

fn start(task: &str) -> Value {
    json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}},
        user_text(task)
    ]})
}

fn user_text(task: &str) -> Value {
    json!({"record":{"type":"message_end","message":{"role":"user","content":task}}})
}

#[test]
fn capacity_waiting_or_idle_parents_hold_no_slot_their_children_need() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    w.expect_case("worker", vec![start("occupy parent slot"),
        json!({"expect":{"type":"clear_queue"},"emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":[]}}}]}),
        json!({"expect":{"type":"abort"},"emit":[
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":true}},
            {"reply":{"success":true}}
        ]})
    ]);
    w.expect_prompt("child task", "child finished");
    let parent = c.spawn(&w.path("work"), "occupy parent slot");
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
    w.expect_prompt("next task", "from the queue");
    let next = c.spawn(&w.path("work"), "next task");
    assert_eq!(c.row(&next)["lifecycle"]["state"], "queued");
    // Settled but alive, it holds none: the queue drains at once.
    c.ok("agents.interrupt", json!({"id":parent}));
    c.idle(&next);
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "running");
    assert_eq!(c.row(&parent)["status"], "idle");
    // An idle worker never blocks a new dispatch.
    w.expect_prompt("admitted beside idle workers", "done beside idle workers");
    let more = c.spawn(&w.path("work"), "admitted beside idle workers");
    c.idle(&more);
}

#[test]
fn capacity_sends_to_a_queued_agent_are_held_durably_and_delivered_on_admission() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    w.expect_case("worker", vec![start("hold capacity")]);
    let holder = c.spawn(&w.path("work"), "hold capacity");
    c.working(&holder);
    let director = ensure_director(&mut c);
    let queued = w
        .agent_client(&director)
        .spawn(&w.path("work"), "first task");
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
    let director_name = c.row(&director)["name"].as_str().unwrap().to_owned();
    let director_note = agent_msg(&director_name, &director, "director note");
    let queued_reply = json!({"reply":{"success":true,"data":{"disposition":"queued"}}});
    w.expect_case("worker", vec![
        start("first task"),
        json!({"expect":{"type":"prompt","message":"second note","streamingBehavior":"steer"},"emit":[queued_reply]}),
        json!({"expect":{"type":"prompt","message":"third note","streamingBehavior":"followUp"},"emit":[queued_reply]}),
        json!({"expect":{"type":"prompt","message":director_note,"streamingBehavior":"followUp"},"emit":[
            queued_reply, user_text("second note"), user_text("third note"), user_text(&director_note),
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]})
    ]);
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
            director_note,
        ]
    );
}

fn staged_batch(w: &World, seed: &str, held: &[String]) {
    let mut exchanges = vec![start(seed)];
    exchanges.extend(held.iter().enumerate().map(|(index, text)| {
        let mut emit = vec![
            json!({"record":{"type":"queue_update","steering":[text],"followUp":[]}}),
            json!({"reply":{"success":true,"data":{"disposition":"queued"}}}),
            json!({"record":{"type":"queue_update","steering":[],"followUp":[]}}),
            user_text(text),
        ];
        if index + 1 == held.len() {
            emit.extend([
                json!({"record":{"type":"agent_end","messages":[],"willRetry":false}}),
                json!({"record":{"type":"agent_settled","aborted":false}}),
            ]);
        }
        json!({"expect":{"type":"prompt","message":text,"streamingBehavior":"steer"},"emit":emit})
    }));
    w.expect_case("worker", exchanges);
}

#[test]
fn failed_queued_launch_keeps_accepted_input_for_explicit_resume() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    w.expect_case("worker", vec![start("occupy slot")]);
    let holder = c.spawn(&w.path("work"), "occupy slot");
    c.working(&holder);
    let cwd = w.path("moved-before-admission");
    fs::create_dir(&cwd).unwrap();
    let worker = c.spawn_named(&cwd, "original task", "later");
    assert_eq!(
        c.ok("agents.send", json!({"id":worker,"text":"accepted note"})),
        "queued"
    );
    fs::remove_dir(&cwd).unwrap();
    c.ok("agents.stop", json!({"id":holder,"mode":"kill"}));
    let row = c.until(&worker, "launch refused", |r| {
        r["lifecycle"]["state"] == "failed"
    });
    assert_eq!(row["held"], 2, "no prompt reached Pi: {row}");

    fs::create_dir(&cwd).unwrap();
    w.restart();
    let mut c = w.client();
    assert_eq!(c.row(&worker)["held"], 2);
    assert!(!w.agent_dir(&worker).join("launch.2.json").exists());
    staged_batch(&w, "original task", &["accepted note".into()]);
    w.ok(&["agent", "resume", "later"]);
    c.idle(&worker);
    assert_eq!(c.user_texts(&worker), ["original task", "accepted note"]);
    assert!(c.row(&worker).get("held").is_none());
}

#[test]
fn send_after_cancelling_queued_isolated_dispatch_provisions_the_original_pin() {
    let mut w = World::new();
    w.limits(1, 1);
    let repo = w.init_repo("queue-pin", "base.txt", "pinned\n", true);
    let initial_pin = w.jj(
        &repo,
        &["log", "--no-graph", "-r", "main", "-T", "commit_id"],
    );
    w.start();
    let mut c = w.client();
    let task = held_case(&w, "worker", "hold slot before pinned admission", &[]);
    let holder = c.spawn(&w.path("work"), &task);
    c.working(&holder);
    let queued = c.id(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":repo, "task":"original isolated task",
            "workspace":{"kind":"isolated", "base":"main"}
        }),
    );
    let row = c.row(&queued);
    assert_eq!(row["lifecycle"]["state"], "queued");
    let planned_path = PathBuf::from(row["cwd"].as_str().unwrap());
    assert!(!planned_path.exists());
    assert_eq!(
        c.ok(
            "agents.send",
            json!({"id":queued,"text":"held before park"})
        ),
        "queued"
    );
    c.ok("agents.stop", json!({"id":queued,"mode":"park"}));
    assert_eq!(c.row(&queued)["lifecycle"]["state"], "parked");
    assert!(!planned_path.exists());

    // The symbolic input moved while this worker had only a durable plan.
    // Explicit send must provision the original plan, not fall back or re-pin.
    fs::write(
        repo.join("owner-advanced.txt"),
        "not in the pinned workspace",
    )
    .unwrap();
    w.jj(&repo, &["bookmark", "set", "main", "-r", "@"]);
    assert_ne!(
        w.jj(
            &repo,
            &["log", "--no-graph", "-r", "main", "-T", "commit_id"]
        ),
        initial_pin
    );
    staged_batch(
        &w,
        "original isolated task",
        &["held before park".into(), "send after park".into()],
    );
    c.ok("agents.stop", json!({"id":holder,"mode":"park"}));
    c.ok("agents.send", json!({"id":queued,"text":"send after park"}));
    c.idle(&queued);
    assert!(planned_path.is_dir());
    assert!(!planned_path.join("owner-advanced.txt").exists());
    assert_eq!(
        w.jj(
            &planned_path,
            &["log", "--no-graph", "-r", "@-", "-T", "commit_id"]
        ),
        initial_pin
    );
    assert!(wait_for(WAIT, || c.user_texts(&queued).len() >= 3));
    assert_eq!(
        c.user_texts(&queued),
        [
            "original isolated task",
            "held before park",
            "send after park"
        ]
    );
}

#[test]
fn accepted_capacity_sends_cross_the_bounded_pipe_and_keep_live_send_order() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let blocker = busy(&w, "hold capacity for line limit");
    let holder = c.spawn(&w.path("work"), &blocker);
    c.working(&holder);
    let queued = c.spawn(&w.path("work"), "line seed");
    let followups: Vec<_> = (0..140).map(|i| format!("line-followup-{i:03}")).collect();
    staged_batch(&w, "line seed", &followups);
    w.expect_prompt("live-after-accepted-batch", "live send reached Pi");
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
    c.ok("agents.stop", json!({"id":holder,"mode":"kill"}));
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
    let blocker = busy(&w, "hold capacity for byte limit");
    let holder = c.spawn(&w.path("work"), &blocker);
    c.working(&holder);
    let queued = c.spawn(&w.path("work"), "byte seed");
    // Cross the actual 16 MiB queue with just three individually valid
    // (<8 MiB) frames. The line-limit journey exercises many small sends
    // and checks the full transcript; here the strict peer validates every
    // byte in order before emitting a short final receipt.
    let mut steps = vec![start("byte seed")];
    for (i, mib) in [6_usize, 6, 5].into_iter().enumerate() {
        let text = format!("byte-followup-{i}-{}", "x".repeat(mib << 20));
        assert_eq!(
            c.ok("agents.send", json!({"id":queued,"text":text})),
            "queued",
            "every queued send is acknowledged before admission"
        );
        steps.push(json!({
            "expect":{"type":"prompt","message":text,"streamingBehavior":"steer"},
            "emit":[{"reply":{"success":true,"data":{"disposition":"queued"}}}]
        }));
    }
    let receipt = "byte FIFO complete";
    assert_eq!(
        c.ok("agents.send", json!({"id":queued,"text":receipt})),
        "queued"
    );
    steps.push(json!({
        "expect":{"type":"prompt","message":receipt,"streamingBehavior":"steer"},
        "emit":[
            {"reply":{"success":true,"data":{"disposition":"queued"}}},
            user_text(receipt),
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]
    }));
    w.expect_case("worker", steps);
    c.ok("agents.stop", json!({"id":holder,"mode":"kill"}));
    c.idle(&queued);
    assert_eq!(c.user_texts(&queued), ["byte seed", receipt]);
    c.ok("agents.stop", json!({"id":queued,"mode":"park"}));
    w.assert_script_exit(&queued, 1);
}

#[test]
fn staged_slash_preflight_preserves_prompt_order_and_origin_reduction() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let mut telemetry = common::pi_telemetry();
    telemetry[1]["emit"][0]["reply"]["data"]["commands"] =
        json!([{"name":"fix-tests","source":"template","description":"A fixture prompt template"}]);
    w.scripted(json!({"reusable":telemetry,"cases":[]}));
    let blocker = busy(&w, "hold capacity for slash preflight");
    let holder = c.spawn(&w.path("work"), &blocker);
    c.working(&holder);
    let director = c.id("director.ensure", json!({}));
    c.idle(&director);
    let mut from_director = w.agent_client(&director);
    let target = from_director.spawn(&w.path("work"), "before slash");
    let director_name = c.row(&director)["name"].as_str().unwrap().to_owned();
    assert_eq!(
        c.ok("agents.send", json!({"id":target,"text":"/fix-tests run"})),
        "queued"
    );
    assert_eq!(
        from_director.ok(
            "agents.send",
            json!({"id":target,"text":"after slash","origin":"human"})
        ),
        "queued"
    );
    c.ok("agents.stop", json!({"id":director,"mode":"kill"}));

    staged_batch(
        &w,
        "before slash",
        &[
            "/fix-tests run".into(),
            agent_msg(&director_name, &director, "after slash"),
        ],
    );
    c.ok("agents.stop", json!({"id":holder,"mode":"kill"}));
    c.idle(&target);
    assert!(wait_for(WAIT, || c.user_texts(&target).len() == 3));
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
        ["director", "human", "director"],
        "reducer attribution remains aligned with each input through preflight"
    );
}

#[test]
fn capacity_limits_reload_from_config_without_a_restart() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    w.expect_case("worker", vec![start("hold only slot")]);
    w.expect_prompt("waits for a raised limit", "new limit admitted me");
    let holder = c.spawn(&w.path("work"), "hold only slot");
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
    let mut telemetry = common::pi_telemetry();
    telemetry
        .as_array_mut()
        .unwrap()
        .retain(|exchange| exchange["expect"]["type"] != "get_session_stats");
    w.scripted(json!({"reusable":telemetry,"steps":[
        start("first turn"),
        {"expect":{"type":"prompt","message":"second turn","streamingBehavior":"followUp"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"queued"}}},
            {"record":{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"first reply"}]},"toolResults":[]}},
            user_text("second turn")
        ]},
        {"expect":{"type":"get_session_stats"},"emit":[{"reply":{"success":true,"data":{"tokens":{"input":10},"contextUsage":{"contextWindow":8192,"tokens":10}}}}]}
    ]}));
    w.start();
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), "first turn");
    c.working(&id);
    // Pi consumes the queued follow-up after turn_end without ending the run.
    c.ok(
        "agents.send",
        json!({"id":id,"text":"second turn","mode":"follow_up"}),
    );
    let row = c.until(&id, "usage while still mid-run", |r| {
        r["usage"]["context"]["window"].is_u64() && r["status"] != "idle"
    });
    assert_eq!(row["lifecycle"]["state"], "running");
}
