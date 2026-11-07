use super::*;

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
fn director(c: &mut Client, _w: &World) -> String {
    let id = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&id);
    c.ok("agents.send", json!({"id":id, "text":"seed director"}));
    // The prompt receipt precedes agent_start: idle alone can still describe
    // the state before the seed turn, racing the next compact/send.
    assert!(wait(|| c.messages(&id).iter().any(|(kind, text)| {
        kind == "agent_message_chunk" && text == "ok: seed director"
    })));
    c.idle(&id);
    id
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
    assert!(
        c.ok("agents.wait", json!({"ids":[id],"timeoutMs":0}))["deliveries"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(c.call("agents.wait", json!({"timeoutMs":120001})).is_err());
    assert!(
        c.call("agents.wait", json!({"ids":["missing"],"timeoutMs":0}))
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
    let parent = director(&mut c, &w);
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

/// Runs the actual bridge `wait` tool under Node against this daemon, aborts
/// it, and keeps that bridge process (and its shared connection) alive while
/// a covered worker settles afterwards.
#[test]
fn aborted_native_wait_rejects_promptly_and_releases_coverage() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = director(&mut c, &w);
    c.idle(&parent);
    let bridge = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bridge/src");
    let script = w.path("abort-wait.mts");
    fs::write(
        &script,
        format!(
            r#"import {{ createBridgeClient }} from {client};
import {{ registerDemiTools }} from {tools};
const [socketPath, agentId] = process.argv.slice(2);
const tools = new Map();
const builder = new Proxy({{}}, {{ get: () => () => ({{}}) }});
const client = createBridgeClient({{ socketPath, agentId }});
registerDemiTools({{ registerTool: (tool) => tools.set(tool.name, tool) }}, client, builder);
// Keep the shared bridge connection live for the whole run.
await client.call("agents.list");
const controller = new AbortController();
const pending = tools.get("wait").execute("call", {{ timeout_ms: 60000 }}, controller.signal, undefined, {{ cwd: "/" }});
await new Promise((resolve) => setTimeout(resolve, 300));
const started = Date.now();
controller.abort();
let outcome = "pending";
await Promise.race([
  pending.then(() => {{ outcome = "resolved"; }}, () => {{ outcome = "rejected"; }}),
  new Promise((resolve) => setTimeout(resolve, 2000)),
]);
console.log(JSON.stringify({{ outcome, ms: Date.now() - started }}));
process.stdin.resume();
process.stdin.on("end", () => {{ client.stop(); process.exit(0); }});
"#,
            client = json!(bridge.join("client.ts").to_str().unwrap()),
            tools = json!(bridge.join("tools.ts").to_str().unwrap()),
        ),
    )
    .unwrap();
    let mut node = Command::new("node");
    node.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", w.path("home"))
        .args(["--experimental-strip-types", "--no-warnings"])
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
fn result_push_idle_new_turn_busy_follow_up_and_batch() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = director(&mut c, &w);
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
    assert!(wait(|| {
        fs::read_to_string(w.agent_dir(&parent).join("events.1.log"))
            .unwrap()
            .lines()
            .any(|l| l.contains("\ti\t") && l.contains(&busy) && l.contains("followUp"))
    }));
    c.idle(&parent);
    assert!(pushes(&mut c, &parent).iter().any(|t| t.contains(&busy)));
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
    let parent = c.ok(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work"),"env":{"DEMI_TEST_RECEIPT_GATE":gate}}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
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
    let parent = director(&mut c, &w);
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
        wait(|| w.daemon_log().contains("accept-to-mark regression")),
        "must observe acceptance then failed mark"
    );
    assert!(pushes(&mut c, &parent).iter().any(|t| t.contains(&worker)));
    w.kill_daemon();
    sql(&w, "DROP TRIGGER fail_delivery_mark");
    w.start();
    c = w.client();
    assert!(
        wait(|| pushes(&mut c, &parent)
            .iter()
            .filter(|t| t.contains(&worker) && t.contains("turn=\"1\""))
            .count()
            >= 2),
        "restart must repeat the accepted result"
    );
    assert_eq!(result(&mut c, &worker)["turn"], 1);
    assert!(wait(|| sql(
        &w,
        "SELECT state FROM deliveries WHERE parent_id IS NOT NULL"
    )[0][0]
        == "delivered"));
}

#[test]
fn queued_follow_up_push_is_delivered_only_when_consumed_and_survives_interrupt_and_kill() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = director(&mut c, &w);
    let mut owner = w.agent_client(&parent);
    let state = |w: &World, worker: &str| {
        sql(
            w,
            &format!("SELECT state FROM deliveries WHERE worker_id='{worker}'"),
        )[0][0]
            .clone()
    };
    let queued = |w: &World, worker: &str| {
        let log = fs::read_to_string(w.agent_dir(&parent).join("events.1.log")).unwrap();
        log.lines()
            .any(|l| l.contains("\ti\t") && l.contains(worker) && l.contains("followUp"))
    };

    // Busy director: the result waits in Pi's follow-up queue, which is not
    // consumption, so the row stays pending (reserved) rather than delivered.
    c.ok(
        "agents.send",
        json!({"id":parent,"text":slow("busy parent",40,100)}),
    );
    c.until(&parent, "busy", |r| r["status"] == "thinking");
    let first = owner.spawn(&w.path("work"), "interrupted child");
    c.idle(&first);
    assert!(wait(|| queued(&w, &first)));
    c.ok(
        "agents.send",
        json!({"id":parent,"text":"owner later","mode":"follow_up"}),
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(state(&w, &first), "pending", "queued is not delivered");

    // The owner's interrupt clears Pi's queue: only the owner's own queued
    // text returns to the draft; Demi's push goes back to pending and is
    // pushed again to the now idle director.
    assert_eq!(
        c.ok("agents.interrupt", json!({"id":parent})),
        json!({"cleared": ["owner later"]})
    );
    assert!(
        wait(|| pushes(&mut c, &parent).iter().any(|t| t.contains(&first))),
        "the cleared result was not pushed again"
    );
    assert!(wait(|| state(&w, &first) == "delivered"));
    c.idle(&parent);
    assert_eq!(
        pushes(&mut c, &parent)
            .iter()
            .filter(|t| t.contains(&first))
            .count(),
        1,
        "the cleared follow-up never reached the session; the re-push did once"
    );

    // Killing a busy director with a queued push leaves the row pending for
    // the replacement director.
    c.ok(
        "agents.send",
        json!({"id":parent,"text":slow("busy again",40,100)}),
    );
    c.until(&parent, "busy again", |r| r["status"] == "thinking");
    let second = owner.spawn(&w.path("work"), "killed child");
    c.idle(&second);
    assert!(wait(|| queued(&w, &second)));
    c.ok("agents.stop", json!({"id":parent,"mode":"kill"}));
    c.until(&parent, "killed", |r| r["lifecycle"]["state"] == "stopped");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(state(&w, &second), "pending");
    let next = c.ok("director.new", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        wait(|| pushes(&mut c, &next).iter().any(|t| t.contains(&second))),
        "the killed director's queued result reaches its replacement"
    );
    assert!(wait(|| state(&w, &second) == "delivered"));
}

#[test]
fn error_and_rate_limited_result_pushes_carry_the_error_text() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = director(&mut c, &w);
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
fn refused_push_to_a_compacting_director_backs_off() {
    let mut w = World::new();
    w.start_with_pi(json!([
        "env",
        "DEMI_FAKE_COMPACT_DELAY_MS=3000",
        BIN,
        "fake-pi"
    ]));
    let mut c = w.client();
    let parent = director(&mut c, &w);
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
    // Every 100 ms would be ~25 refusals in this window; the capped
    // exponential backoff (0.2, 0.4, 0.8, 1.6, 2 s…) needs a handful.
    assert!((1..=8).contains(&refused), "{refused} refused pushes");
}
