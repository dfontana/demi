use super::*;

fn seeded_director(c: &mut Client) -> String {
    let id = ensure_director(c);
    // The send returns with the row running: idle means the seed settled.
    c.ok("agents.send", json!({"id":id, "text":"seed director"}));
    c.idle(&id);
    id
}
/// Whether demid wrote anything mentioning `needle` to `parent`'s Pi.
fn written_to(w: &World, parent: &str, needle: &str) -> bool {
    fs::read_to_string(w.agent_dir(parent).join("events.1.log"))
        .unwrap()
        .lines()
        .any(|l| l.contains("\ti\t") && l.contains(needle))
}
fn routes(w: &World, asker: &str, state: &str) -> i64 {
    sql(
        w,
        &format!("SELECT COUNT(*) FROM request_routes r JOIN requests q ON q.id = r.request_id WHERE q.agent_id='{asker}' AND r.state='{state}'"),
    )[0][0]
        .as_i64()
        .unwrap()
}
/// A director turn held open by a select dialog until [`release`].
fn hold_director(c: &mut Client, parent: &str) {
    let task = fake(
        json!({"tools":[{"name":"ask_user_question","args":{},"result":"answered","ask":{"method":"select","title":"Hold","options":["a","b"]}}],"reply":"released"}),
    );
    c.ok("agents.send", json!({"id":parent,"text":task}));
    c.until(parent, "holding", |r| r["status"] == "waiting_input");
}
/// Answer the dialog [`hold_director`] opened; the director's turn ends.
fn release(c: &mut Client, parent: &str) {
    let open = c.ok("requests.list", json!({"agentId":parent}));
    let id = open[0]["id"].as_str().unwrap().to_owned();
    c.ok(
        "requests.respond",
        json!({"requestId":id,"response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"a"}}}}),
    );
}
fn pending_results(w: &World) -> i64 {
    sql(
        w,
        "SELECT COUNT(*) FROM deliveries WHERE state='pending' AND parent_id IS NOT NULL",
    )[0][0]
        .as_i64()
        .unwrap()
}
fn result(c: &mut Client, id: &str) -> Value {
    c.ok("agents.result", json!({"id":id}))
}
fn pushes(c: &mut Client, id: &str) -> Vec<String> {
    c.messages(id)
        .into_iter()
        .filter(|(kind, text)| kind == "user_message_chunk" && text.starts_with("<agent-result"))
        .map(|(_, text)| text)
        .collect()
}

#[test]
fn human_wait_cap_full_relaunch_restart_and_history_never_duplicate_results() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let text = format!("{}終{}", "a".repeat(16383), "é".repeat(1000));
    let id = c.spawn(&w.path("work"), &fake(json!({"reply":text})));
    c.idle(&id);
    let first = result(&mut c, &id);
    assert_eq!(first["turn"], 1);
    assert_eq!(first["status"], "done");
    assert_eq!(first["text"].as_str().unwrap().len(), 16383);
    assert_eq!(first["truncated"], true);
    assert!(first["usage"]["output"].as_u64().unwrap() > 0);
    assert_eq!(
        c.ok("agents.result", json!({"id":id,"full":true}))["text"],
        text
    );
    let settled = c.ok("agents.wait", json!({"ids":[id],"timeoutMs":0}));
    assert_eq!(settled["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(settled["deliveries"][0]["parentId"], Value::Null);
    let deliveries: Vec<demi_protocol::delivery::Delivery> =
        serde_json::from_value(settled["deliveries"].clone()).unwrap();
    assert_eq!(
        settled["renderedResults"].as_str().unwrap(),
        demi_protocol::envelope::format_results(&deliveries),
        "wait rendering is byte-identical to the Rust envelope formatter"
    );
    let empty_wait = c.ok("agents.wait", json!({"ids":[id],"timeoutMs":0}));
    assert!(empty_wait["deliveries"].as_array().unwrap().is_empty());
    assert_eq!(empty_wait["renderedResults"].as_str(), Some(""));
    assert!(
        c.request("agents.wait", json!({"timeoutMs":120001}))
            .is_err()
    );
    assert!(
        c.request("agents.wait", json!({"ids":["missing"],"timeoutMs":0}))
            .is_err()
    );
    c.ok("agents.stop", json!({"id":id,"mode":"park"}));
    for _ in 0..2 {
        c.transcript(&id);
    }
    assert_eq!(result(&mut c, &id)["turn"], 1);
    w.kill_daemon();
    w.start();
    c = w.client();
    assert_eq!(result(&mut c, &id)["turn"], 1);
    c.ok("agents.send", json!({"id":id,"text":"second"}));
    assert!(wait(|| result(&mut c, &id)["turn"] == 2));
    c.idle(&id);
    // Re-read an already persisted settle past a deliberately rewound cursor.
    // The (worker, launch, seq) key must keep it one result, not turn three.
    sql(&w, "UPDATE launches SET last_seq=0");
    w.kill_daemon();
    w.start();
    c = w.client();
    assert_eq!(c.row(&id)["lifecycle"]["state"], "interrupted");
    assert_eq!(result(&mut c, &id)["turn"], 2);
    assert_eq!(sql(&w, "SELECT COUNT(*) FROM deliveries")[0][0], 2);
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert_eq!(result(&mut c, &id)["turn"], 2);
    c.ok("agents.send", json!({"id":id,"text":"third"}));
    assert!(wait(|| result(&mut c, &id)["turn"] == 3));
    c.idle(&id);
    assert_eq!(sql(&w, "SELECT COUNT(*) FROM deliveries")[0][0], 3);
    assert!(
        pushes(&mut c, &id).is_empty(),
        "human-parented workers get no push"
    );
}

#[test]
fn pending_wait_has_priority_atomic_claims_and_disconnected_wait_releases() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&mut c);
    c.idle(&parent);
    let mut owner = w.agent_client(&parent);
    // Register a default descendants wait before dispatch. A disconnected
    // waiter must not suppress push or claim a later result.
    let mut gone = w.agent_client(&parent);
    writeln!(
        gone.w,
        "{}",
        json!({"jsonrpc":"2.0","id":77,"method":"agents.wait","params":{}})
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    drop(gone);
    let worker = owner.spawn(&w.path("work"), &slow("covered", 5, 100));
    let mut waiter1 = w.agent_client(&parent);
    let mut waiter2 = w.agent_client(&parent);
    let handle1 = std::thread::spawn(move || waiter1.ok("agents.wait", json!({"timeoutMs":1200})));
    let id2 = worker.clone();
    let handle2 = std::thread::spawn(move || {
        waiter2.ok("agents.wait", json!({"ids":[id2],"timeoutMs":1200}))
    });
    let one = handle1.join().unwrap();
    let two = handle2.join().unwrap();
    assert_eq!(
        one["deliveries"].as_array().unwrap().len() + two["deliveries"].as_array().unwrap().len(),
        1
    );
    c.idle(&worker);
    assert!(
        pushes(&mut c, &parent).is_empty(),
        "a covered pending wait wins over push"
    );
    assert_eq!(
        sql(
            &w,
            "SELECT state FROM deliveries WHERE parent_id IS NOT NULL"
        )[0][0],
        "claimed"
    );
    let mut child_caller = w.agent_client(&worker);
    let grandchild = child_caller.spawn(&w.path("work"), &slow("descendant", 5, 100));
    let unrelated = c.spawn(&w.path("work"), "unrelated human worker");
    let descendants = owner.ok("agents.wait", json!({"timeoutMs":1000}));
    assert_eq!(descendants["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(
        descendants["deliveries"][0]["workerId"], grandchild,
        "default scope includes grandchildren but not unrelated workers"
    );
    assert_eq!(
        c.ok("agents.wait", json!({"ids":[unrelated],"timeoutMs":1000}))["deliveries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(pushes(&mut c, &worker).is_empty());
    let worker2 = owner.spawn(&w.path("work"), &slow("disconnect", 4, 100));
    let mut pending = w.agent_client(&parent);
    writeln!(
        pending.w,
        "{}",
        json!({"jsonrpc":"2.0","id":88,"method":"agents.wait","params":{"ids":[worker2]}})
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(75));
    drop(pending);
    assert!(
        wait(|| !pushes(&mut c, &parent).is_empty()),
        "disconnect must not eat the result"
    );
}

/// Runs the dependency-free real bridge wait operation under Node against
/// this daemon, aborts it, and keeps its client process alive while a covered
/// worker settles afterwards.
#[test]
fn aborted_native_wait_rejects_promptly_and_releases_coverage() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&mut c);
    c.idle(&parent);
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bridge/test/wait-operation.ts");
    let mut node = w.cmd("node");
    node.args(["--experimental-strip-types", "--no-warnings"])
        .arg(&script)
        .arg(w.runtime().join("demid.sock"))
        .arg(&parent)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut node = node.spawn().expect("Node 22.19+ runs the bridge");
    let mut line = String::new();
    BufReader::new(node.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let outcome: Value = serde_json::from_str(&line)
        .unwrap_or_else(|e| panic!("bridge script output {line:?}: {e}"));
    assert_eq!(outcome["outcome"], "rejected", "abort must reject the wait");
    assert!(
        outcome["ms"].as_u64().unwrap() < 1000,
        "abort must reject promptly: {outcome}"
    );
    // The aborted wait's process is still alive. A descendant that settles
    // now must not be claimed by it: normal push delivers it.
    let mut owner = w.agent_client(&parent);
    let worker = owner.spawn(&w.path("work"), "after the aborted wait");
    c.idle(&worker);
    assert!(
        wait(|| pushes(&mut c, &parent).iter().any(|t| t.contains(&worker))),
        "the result settled after abort must be pushed, not claimed"
    );
    assert!(wait(|| sql(
        &w,
        &format!("SELECT state FROM deliveries WHERE worker_id='{worker}'")
    )[0][0]
        == "delivered"));
    assert_eq!(result(&mut c, &worker)["status"], "done");
    drop(node.stdin.take());
    assert!(node.wait().unwrap().success());
}

#[test]
fn result_push_idle_new_turn_busy_held_until_idle_and_batch() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&mut c);
    c.idle(&parent);
    let mut owner = w.agent_client(&parent);
    let worker = owner.spawn(&w.path("work"), "idle child");
    c.idle(&worker);
    assert!(
        wait(|| pushes(&mut c, &parent).iter().any(|t| t.contains(&worker))),
        "idle director not woken"
    );
    c.idle(&parent);
    // Temporarily classify the idle parent interrupted to accumulate two
    // rows; the router must not auto-resume it. Then restore running.
    sql(
        &w,
        &format!("UPDATE agents SET lifecycle='{{\"state\":\"interrupted\"}}' WHERE id='{parent}'"),
    );
    let w2 = owner.spawn(&w.path("work"), "batch A");
    let w3 = owner.spawn(&w.path("work"), "batch B");
    c.idle(&w2);
    c.idle(&w3);
    assert_eq!(
        sql(
            &w,
            "SELECT COUNT(*) FROM deliveries WHERE state='pending' AND parent_id IS NOT NULL"
        )[0][0],
        2
    );
    sql(
        &w,
        &format!("UPDATE agents SET lifecycle='{{\"state\":\"running\"}}' WHERE id='{parent}'"),
    );
    assert!(
        wait(|| pushes(&mut c, &parent)
            .iter()
            .any(|t| t.contains(&w2) && t.contains(&w3))),
        "results were not batched"
    );
    c.idle(&parent);
    c.ok(
        "agents.send",
        json!({"id":parent,"text":slow("busy parent",30,80)}),
    );
    c.until(&parent, "busy", |r| r["status"] == "thinking");
    let busy = owner.spawn(&w.path("work"), "busy child");
    c.idle(&busy);
    // A busy parent is not handed a follow-up: the row waits in demid and
    // reaches the parent as a new turn once its run ends.
    let written = written_to(&w, &parent, &busy);
    assert!(
        !(written && c.row(&parent)["status"] == "thinking"),
        "a busy parent's result must not be queued as a follow-up"
    );
    c.idle(&parent);
    assert!(wait(|| pushes(&mut c, &parent)
        .iter()
        .any(|t| t.contains(&busy))));
    // Actual fake Pi session file, not only the daemon's reduced transcript.
    let session = w.path(&format!(
        "home/data/demi/pi-sessions/{parent}/{parent}.jsonl"
    ));
    let transcript = fs::read_to_string(session).unwrap();
    assert!(transcript.contains("<agent-result") && transcript.contains("busy child"));
    assert!(wait(|| sql(
        &w,
        "SELECT COUNT(*) FROM deliveries WHERE state='pending' AND parent_id IS NOT NULL"
    )[0][0]
        == 0));
}

#[test]
fn shim_write_is_not_harness_acceptance() {
    let mut w = World::new();
    let wrapper = w.path("receipt-gate.py");
    fs::write(
        &wrapper,
        r#"import subprocess,sys,os,json,time
child=subprocess.Popen([sys.argv[1],'fake-pi']+sys.argv[2:],stdin=sys.stdin,stdout=subprocess.PIPE)
for line in child.stdout:
    record=json.loads(line)
    gate=os.environ.get('DEMI_TEST_RECEIPT_GATE')
    if gate and record.get('type')=='response' and record.get('command')=='prompt':
        open(gate+'.seen','w').close()
        while not os.path.exists(gate+'.release'): time.sleep(0.01)
    sys.stdout.buffer.write(line); sys.stdout.buffer.flush()
child.wait()
"#,
    )
    .unwrap();
    w.start_with_pi(json!(["python3", wrapper, BIN]));
    let mut c = w.client();
    let gate = w.path("receipt");
    let parent = c.id(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"env":{"DEMI_TEST_RECEIPT_GATE":gate}}),
    );
    c.until(&parent, "parent launched", |r| {
        r["lifecycle"]["state"] == "running"
    });
    let mut owner = w.agent_client(&parent);
    let worker = owner.spawn(&w.path("work"), "receipt test");
    c.idle(&worker);
    assert!(wait(|| w.path("receipt.seen").exists()));
    assert_eq!(
        sql(
            &w,
            "SELECT state FROM deliveries WHERE parent_id IS NOT NULL"
        )[0][0],
        "pending",
        "shim write and actual harness work are insufficient without the receipt"
    );
    fs::write(w.path("receipt.release"), "").unwrap();
    assert!(wait(|| sql(
        &w,
        "SELECT state FROM deliveries WHERE parent_id IS NOT NULL"
    )[0][0]
        == "delivered"));
}

#[test]
fn restart_after_accept_before_successful_mark_repeats_same_worker_turn_not_loss() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&mut c);
    c.idle(&parent);
    // Reproduce the mandated boundary deterministically: prevent successful
    // delivered marking while allowing the harness to accept the message.
    sql(
        &w,
        "CREATE TRIGGER fail_delivery_mark BEFORE UPDATE OF state ON deliveries WHEN NEW.state='delivered' BEGIN SELECT RAISE(ABORT, 'accept-to-mark regression'); END",
    );
    let mut owner = w.agent_client(&parent);
    let worker = owner.spawn(&w.path("work"), "one result");
    c.idle(&worker);
    assert!(
        wait(|| w.daemon_logs().contains("accept-to-mark regression")),
        "must observe acceptance then failed mark"
    );
    assert!(pushes(&mut c, &parent).iter().any(|t| t.contains(&worker)));
    w.kill_daemon();
    sql(&w, "DROP TRIGGER fail_delivery_mark");
    w.start();
    c = w.client();
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "interrupted");
    // The pending result is durable, but restart does not adopt the parent.
    // Explicit resume reoffers the same worker/turn after the failed mark.
    c.ok("agents.resume", json!({"id":parent}));
    assert!(
        wait(|| pushes(&mut c, &parent)
            .iter()
            .filter(|t| t.contains(&worker) && t.contains("turn=\"1\""))
            .count()
            >= 2),
        "explicit resume must repeat the accepted result"
    );
    c.idle(&parent);
    assert_eq!(result(&mut c, &worker)["turn"], 1);
    assert!(wait(|| sql(
        &w,
        "SELECT state FROM deliveries WHERE parent_id IS NOT NULL"
    )[0][0]
        == "delivered"));
}

#[test]
fn a_busy_directors_held_result_survives_interrupt_and_kill() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&mut c);
    let mut owner = w.agent_client(&parent);
    let state = |w: &World, worker: &str| {
        sql(
            w,
            &format!("SELECT state FROM deliveries WHERE worker_id='{worker}'"),
        )[0][0]
            .clone()
    };

    // Busy director: the result waits in demid, not in Pi's queue, so an
    // interrupt clears only the owner's own queued text.
    c.ok(
        "agents.send",
        json!({"id":parent,"text":slow("busy parent",40,100)}),
    );
    c.until(&parent, "busy", |r| r["status"] == "thinking");
    let first = owner.spawn(&w.path("work"), "interrupted child");
    c.idle(&first);
    c.ok(
        "agents.send",
        json!({"id":parent,"text":"owner later","mode":"follow_up"}),
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(state(&w, &first), "pending", "held while busy");
    assert!(!written_to(&w, &parent, &first));
    assert_eq!(
        c.ok("agents.interrupt", json!({"id":parent})),
        json!({"cleared": ["owner later"]})
    );
    assert!(
        wait(|| pushes(&mut c, &parent).iter().any(|t| t.contains(&first))),
        "the held result reaches the interrupted, now idle director"
    );
    assert!(wait(|| state(&w, &first) == "delivered"));
    c.idle(&parent);
    assert_eq!(
        pushes(&mut c, &parent)
            .iter()
            .filter(|t| t.contains(&first))
            .count(),
        1
    );

    // Killing a busy director leaves its held row pending for the
    // replacement director.
    c.ok(
        "agents.send",
        json!({"id":parent,"text":slow("busy again",40,100)}),
    );
    c.until(&parent, "busy again", |r| r["status"] == "thinking");
    let second = owner.spawn(&w.path("work"), "killed child");
    c.idle(&second);
    c.ok("agents.stop", json!({"id":parent,"mode":"kill"}));
    c.until(&parent, "killed", |r| r["lifecycle"]["state"] == "stopped");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(state(&w, &second), "pending");
    let next = c.id("director.new", json!({}));
    assert!(
        wait(|| pushes(&mut c, &next).iter().any(|t| t.contains(&second))),
        "the killed director's held result reaches its replacement"
    );
    assert!(wait(|| state(&w, &second) == "delivered"));
}

#[test]
fn a_burst_of_results_and_a_request_reaches_a_busy_director_as_one_turn() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&mut c);
    let mut owner = w.agent_client(&parent);
    hold_director(&mut c, &parent);
    let workers: Vec<String> = (0..3)
        .map(|i| owner.spawn(&w.path("work"), &format!("burst {i}")))
        .collect();
    for worker in &workers {
        c.idle(worker);
    }
    let asker = owner.spawn(
        &w.path("work"),
        &fake(json!({"tools":[{"name":"ask_user_question","args":{},"result":"answered","ask":{"method":"select","title":"Which colour?","options":["red","blue"]}}],"reply":"asked"})),
    );
    c.until(&asker, "asking", |r| r["status"] == "waiting_input");
    assert!(wait(|| routes(&w, &asker, "pending") == 1));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(pending_results(&w), 3, "nothing reaches a busy director");
    for worker in &workers {
        assert!(!written_to(&w, &parent, worker));
    }

    release(&mut c, &parent);
    assert!(
        wait(|| pushes(&mut c, &parent)
            .iter()
            .any(|t| workers.iter().all(|worker| t.contains(worker)))),
        "the burst was not joined: {:?}",
        pushes(&mut c, &parent)
    );
    let joined: Vec<String> = pushes(&mut c, &parent)
        .into_iter()
        .filter(|t| workers.iter().any(|worker| t.contains(worker)))
        .collect();
    assert_eq!(joined.len(), 1, "one turn for the burst: {joined:?}");
    let text = &joined[0];
    assert_eq!(text.matches("<agent-result ").count(), 3);
    let request = text
        .find("<agent-request ")
        .expect("the request joins the results");
    assert!(
        text.rfind("</agent-result>").unwrap() < request,
        "results first"
    );
    assert!(text.contains("Which colour?"));
    assert!(wait(|| pending_results(&w) == 0));
    assert!(wait(|| routes(&w, &asker, "delivered") == 1));
    c.idle(&parent);
    assert_eq!(
        c.messages(&parent)
            .iter()
            .filter(|(kind, text)| kind == "user_message_chunk"
                && (text.contains("<agent-result") || text.contains("<agent-request")))
            .count(),
        1,
        "no result or request arrived separately"
    );
}

#[test]
fn held_results_survive_a_daemon_restart_and_arrive_joined_once() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&mut c);
    let mut owner = w.agent_client(&parent);
    hold_director(&mut c, &parent);
    let a = owner.spawn(&w.path("work"), "before restart A");
    let b = owner.spawn(&w.path("work"), "before restart B");
    c.idle(&a);
    c.idle(&b);
    assert_eq!(pending_results(&w), 2);
    drop(owner);
    w.kill_daemon();
    w.start();
    c = w.client();
    // The old dialog is dead and the director is interrupted; pending result
    // rows remain durable but are not sent until the owner explicitly resumes.
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "interrupted");
    assert_eq!(c.ok("requests.list", json!({"agentId":parent})), json!([]));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(pending_results(&w), 2);
    assert!(!written_to(&w, &parent, &a) && !written_to(&w, &parent, &b));
    c.ok("agents.resume", json!({"id":parent}));
    assert!(wait(|| pending_results(&w) == 0));
    c.idle(&parent);
    let joined: Vec<String> = pushes(&mut c, &parent)
        .into_iter()
        .filter(|t| t.contains(&a) || t.contains(&b))
        .collect();
    assert_eq!(joined.len(), 1, "{joined:?}");
    assert!(joined[0].contains(&a) && joined[0].contains(&b));
}

#[test]
fn an_owner_steered_workers_result_tells_its_parent_the_owner_prompted_it() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&mut c);
    let mut director = w.agent_client(&parent);
    let worker = director.spawn(&w.path("work"), "the director's task");
    c.idle(&worker);
    assert!(wait(|| pushes(&mut c, &parent)
        .iter()
        .any(|t| t.contains(&worker) && t.contains("turn=\"1\""))));
    assert!(
        !pushes(&mut c, &parent)[0].contains("prompted_by"),
        "a director-prompted turn is not attributed"
    );

    // The owner (a human client) steers the worker; the reply goes to the
    // director marked as the owner's, with an excerpt of what they said.
    c.ok(
        "agents.send",
        json!({"id":worker,"text":"also check\n  the \"docs\" & <tests>"}),
    );
    assert!(
        wait(|| {
            pushes(&mut c, &parent).iter().any(|t| t.contains(&worker)
        && t.contains("turn=\"2\" status=\"done\" prompted_by=\"owner\" prompt=\"also check the &quot;docs&quot; &amp; &lt;tests&gt;\">"))
        }),
        "{:?}",
        pushes(&mut c, &parent)
    );
    assert_eq!(
        result(&mut c, &worker)["ownerPrompt"],
        "also check the \"docs\" & <tests>"
    );
    c.idle(&parent);

    // The next director-prompted turn is not.
    director.ok("agents.send", json!({"id":worker,"text":"director again"}));
    assert!(wait(|| pushes(&mut c, &parent)
        .iter()
        .any(|t| t.contains(&worker) && t.contains("turn=\"3\""))));
    assert!(
        pushes(&mut c, &parent)
            .iter()
            .filter(|t| t.contains("turn=\"3\""))
            .all(|t| !t.contains("prompted_by")),
    );
    c.idle(&parent);

    // The owner steers a run the director started: the run's result is
    // the owner's too.
    // (An agent's send arrives wrapped, so a slow scripted turn needs a task.)
    let steered = director.spawn(&w.path("work"), &slow("director slow", 20, 100));
    c.until(&steered, "busy", |r| r["status"] == "thinking");
    c.ok(
        "agents.send",
        json!({"id":steered,"text":"steer: stop after this","mode":"steer"}),
    );
    assert!(
        wait(|| {
            pushes(&mut c, &parent).iter().any(|t| t.contains(&steered)
        && t.contains("turn=\"1\" status=\"done\" prompted_by=\"owner\" prompt=\"steer: stop after this\""))
        }),
        "{:?}",
        pushes(&mut c, &parent)
    );
    c.idle(&steered);
    c.idle(&parent);

    // A daemon restart after the owner's message was consumed mid-run must
    // not synthesize a result for an unfinished turn. Earlier settled turns
    // above retain their owner attribution and delivery evidence.
    c.ok(
        "agents.send",
        json!({"id":worker,"text":slow("owner slow",20,100)}),
    );
    assert!(wait(|| c.messages(&worker).iter().any(|(kind, text)| {
        kind == "user_message_chunk" && text.contains("owner slow")
    })));
    c.until(&worker, "busy", |r| r["status"] == "thinking");
    drop(director);
    w.kill_daemon();
    w.start();
    c = w.client();
    assert_eq!(c.row(&worker)["lifecycle"]["state"], "interrupted");
    assert_eq!(result(&mut c, &worker)["turn"], 3);
    assert!(
        pushes(&mut c, &parent)
            .iter()
            .all(|t| !t.contains("turn=\"4\""))
    );
    c.ok("agents.resume", json!({"id":worker}));
    c.idle(&worker);
    let resumed = result(&mut c, &worker);
    assert_eq!(resumed["turn"], 4);
    assert_eq!(resumed["ownerPrompt"], Value::Null);
    c.ok("agents.resume", json!({"id":parent}));
    c.idle(&parent);
    assert!(wait(|| pushes(&mut c, &parent)
        .iter()
        .any(|t| t.contains("turn=\"4\""))));

    // Only a new owner-originated run gets a new ownerPrompt after resume.
    c.ok(
        "agents.send",
        json!({"id":worker,"text":"owner after resume"}),
    );
    assert!(wait(|| pushes(&mut c, &parent).iter().any(|t| {
        t.contains("turn=\"5\"")
            && t.contains("prompted_by=\"owner\"")
            && t.contains("prompt=\"owner after resume\"")
    })));
    c.idle(&worker);
    c.idle(&parent);
    assert_eq!(result(&mut c, &worker)["ownerPrompt"], "owner after resume");
}

#[test]
fn error_and_rate_limited_result_pushes_carry_the_error_text() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&mut c);
    let mut owner = w.agent_client(&parent);
    let failed = owner.spawn(&w.path("work"), &fake(json!({"error":"provider exploded"})));
    assert!(
        wait(
            || pushes(&mut c, &parent).iter().any(|t| t.contains(&failed)
                && t.contains("status=\"error\"")
                && t.contains("error: provider exploded"))
        ),
        "{:?}",
        pushes(&mut c, &parent)
    );
    assert_eq!(result(&mut c, &failed)["error"], "provider exploded");
}

#[test]
fn a_compacting_director_gets_its_result_after_compaction_without_refusals() {
    let mut w = World::new();
    w.start_with_pi(json!([
        "env",
        "DEMI_FAKE_COMPACT_DELAY_MS=3000",
        BIN,
        "fake-pi"
    ]));
    let mut c = w.client();
    let parent = seeded_director(&mut c);
    let mut owner = w.agent_client(&parent);
    let mut compactor = w.client();
    let id = parent.clone();
    let compact = std::thread::spawn(move || compactor.ok("agents.compact", json!({"id":id})));
    c.until(&parent, "compacting", |r| r["status"] == "compacting");
    let worker = owner.spawn(&w.path("work"), "result during compaction");
    c.idle(&worker);
    compact.join().unwrap();
    assert!(wait(|| pushes(&mut c, &parent)
        .iter()
        .any(|t| t.contains(&worker))));
    let log = fs::read_to_string(w.agent_dir(&parent).join("events.1.log")).unwrap();
    let refused = log
        .lines()
        .filter(|l| l.contains("currently compacting"))
        .count();
    // A compacting director is mid-work: the result waits in demid rather
    // than being offered (and refused) until compaction ends. Refusals that
    // do happen back off per parent (unit-tested in demid's delivery module).
    assert_eq!(refused, 0, "{refused} refused pushes");
}
