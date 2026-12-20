use super::*;
use common::restored_resume_text;
use common::{PiGate, pi_pid, pi_telemetry, pi_text_exchange, wait_for_child_exit};
use demi_protocol::{delivery::AgentResult, interaction::RoutedRequest};

const RESTART_REASON: &str = "its process ended: demid stopped while the harness was running";

fn seeded_director(w: &World, c: &mut Client) -> String {
    let id = ensure_director(c);
    w.expect_case(
        "director",
        vec![pi_text_exchange("seed director", "director ready")],
    );
    c.ok("agents.send", json!({"id":id, "text":"seed director"}));
    c.idle(&id);
    id
}

fn delivery_exchange(text: &str, response: &str) -> Value {
    let mut exchange = pi_text_exchange(text, response);
    exchange["expect"]["streamingBehavior"] = json!("followUp");
    exchange
}

/// Assemble the exact expected result prompt from the owned fixture output
/// and registry-assigned identity, not from the actual outbound RPC.
fn result_text(c: &mut Client, worker: &str, turn: u32, attributes: &str, text: &str) -> String {
    let worker_row = c.row(worker);
    let name = worker_row["name"].as_str().unwrap();
    format!(
        "<agent-result id=\"{worker}\" name=\"{name}\" turn=\"{turn}\" {attributes}>\n{text}\n</agent-result>"
    )
}

fn declare_result(
    w: &World,
    c: &mut Client,
    role: &str,
    worker: &str,
    turn: u32,
    attributes: &str,
    text: &str,
) {
    let expected = result_text(c, worker, turn, attributes, text);
    w.expect_case(role, vec![delivery_exchange(&expected, "result received")]);
}

fn gated_text(w: &World, role: &str, task: &str, response: &str) -> PiGate {
    let gate = w.pi_gate(task);
    let mut exchange = pi_text_exchange(task, response);
    // Keep the original user message observable while settlement is held.
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":gate.path()}));
    w.expect_case(role, vec![exchange]);
    gate
}

fn spawn_gated(w: &World, owner: &mut Client, task: &str, response: &str) -> (String, PiGate) {
    let gate = gated_text(w, "worker", task, response);
    (owner.spawn(&w.path("work"), task), gate)
}

fn started(task: &str) -> Value {
    json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}}
    ]})
}

fn asked(task: &str, title: &str, options: &[&str]) -> Value {
    json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}},
        {"record":{"type":"extension_ui_request","method":"select","id":"delivery-dialog","title":title,"options":options}}
    ]})
}

fn pending_batch(w: &World, parent: &str, requests: &[RoutedRequest]) -> String {
    let rows = sql(
        w,
        &format!(
            "SELECT payload FROM turn_results r JOIN result_routes route ON route.result_id=r.id WHERE parent_id='{parent}' AND state='pending' ORDER BY route.rowid"
        ),
    );
    let mut messages = Vec::new();
    for row in rows.as_array().unwrap() {
        let result: AgentResult = serde_json::from_str(row[0].as_str().unwrap()).unwrap();
        assert_eq!(result.status.as_str(), "done");
        assert!(result.owner_prompt.is_none());
        messages.push(format!(
            "<agent-result id=\"{}\" name=\"{}\" turn=\"{}\" status=\"done\">\n{}\n</agent-result>",
            result.id, result.name, result.turn, result.text
        ));
    }
    if !requests.is_empty() {
        messages.push(demi_protocol::envelope::format_requests(requests));
    }
    messages.join("\n")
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
fn hold_director(w: &World, c: &mut Client, parent: &str) {
    let task = "hold the director with a question";
    w.expect_case("director", vec![asked(task,"Hold",&["a","b"]),
        json!({"expect":{"type":"extension_ui_response","id":"delivery-dialog","value":"a"},"emit":[
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"released"}]}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]})
    ]);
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
        "SELECT COUNT(*) FROM result_routes WHERE state='pending' AND parent_id IS NOT NULL",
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
    let text = format!("{}終{}", "a".repeat(16383), "é".repeat(1000));
    let task = "produce a long result";
    w.scripted(
        json!({"reusable":common::pi_telemetry(),"steps":[common::pi_text_exchange(task, &text)]}),
    );
    w.start_daemon(&[]);
    let mut c = w.client();
    let id = c.spawn(&w.path("work"), task);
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
    w.assert_script_exit(&id, 1);
    for _ in 0..2 {
        c.transcript(&id);
    }
    assert_eq!(result(&mut c, &id)["turn"], 1);
    w.kill_daemon();
    w.scripted(json!({"reusable":pi_telemetry(),"steps":[
        pi_text_exchange("second", "result after relaunch")
    ]}));
    w.start_daemon(&[]);
    c = w.client();
    assert_eq!(result(&mut c, &id)["turn"], 1);
    c.ok("agents.send", json!({"id":id,"text":"second"}));
    assert!(wait(|| result(&mut c, &id)["turn"] == 2));
    c.idle(&id);
    // A stale checkpoint must not turn history reads into live replay.
    // Keep both the exact transcript and the two durable deliveries.
    let before = c.messages(&id);
    let pid = pi_pid(&w, &id, 2);
    w.kill_daemon();
    sql(&w, "UPDATE launches SET last_seq=0 WHERE n=2");
    w.scripted(json!({"reusable":pi_telemetry(),"steps":[
        pi_text_exchange("third", "result after daemon restart")
    ]}));
    w.start_daemon(&[]);
    c = w.client();
    wait_for_child_exit(pid);
    assert_eq!(c.row(&id)["lifecycle"]["state"], "interrupted");
    assert!(!w.agent_dir(&id).join("launch.3.json").exists());
    for _ in 0..2 {
        assert_eq!(c.messages(&id), before);
    }
    assert_eq!(sql(&w, "SELECT last_seq FROM launches WHERE n=2")[0][0], 0);
    assert_eq!(result(&mut c, &id)["turn"], 2);
    assert_eq!(sql(&w, "SELECT COUNT(*) FROM turn_results")[0][0], 2);
    c.ok("agents.resume", json!({"id":id}));
    c.idle(&id);
    assert_eq!(result(&mut c, &id)["turn"], 2);
    c.ok("agents.send", json!({"id":id,"text":"third"}));
    assert!(wait(|| result(&mut c, &id)["turn"] == 3));
    c.idle(&id);
    assert_eq!(sql(&w, "SELECT COUNT(*) FROM turn_results")[0][0], 3);
    assert!(
        pushes(&mut c, &id).is_empty(),
        "human-parented workers get no push"
    );
    c.ok("agents.stop", json!({"id":id,"mode":"park"}));
    w.assert_script_exit(&id, 3);
}

#[test]
fn independent_director_sockets_contest_one_durable_worker_claim() {
    let mut w = World::new();
    w.limits(1, 1);
    w.start();
    let mut c = w.client();
    let parent = ensure_director(&mut c);
    // A real interactive parent holds pushes until its current turn ends.
    // That lets two independent director-bound sockets contest an already-durable result.
    hold_director(&w, &mut c, &parent);
    let mut director = w.agent_client(&parent);
    w.expect_prompt("contested child", "covered result");
    let worker = director.spawn(&w.path("work"), "contested child");
    c.idle(&worker);
    let read_delivery = || {
        sql(
            &w,
            &format!(
                "SELECT r.id, state FROM turn_results r JOIN result_routes route ON route.result_id=r.id WHERE worker_id='{worker}' AND parent_id='{parent}' AND launch_n=1 AND turn=1"
            ),
        )
    };
    let pending = read_delivery();
    let [row] = pending.as_array().unwrap().as_slice() else {
        panic!("expected one durable child result: {pending}")
    };
    let id = row[0].as_str().unwrap();
    assert_eq!(pending, json!([[id, "pending"]]));
    assert_eq!(c.row(&parent)["status"], "waiting_input");

    let mut any = w.agent_client(&parent);
    let mut exact = w.agent_client(&parent);
    let start = std::sync::Barrier::new(2);
    let replies = std::thread::scope(|threads| {
        let default = threads.spawn(|| {
            start.wait();
            any.ok("agents.wait", json!({"timeoutMs":1200}))
        });
        let scoped = threads.spawn(|| {
            start.wait();
            exact.ok("agents.wait", json!({"ids":[worker],"timeoutMs":1200}))
        });
        [default.join().unwrap(), scoped.join().unwrap()]
    });
    let deliveries = replies
        .iter()
        .flat_map(|r| r["deliveries"].as_array().unwrap())
        .collect::<Vec<_>>();
    let [claimed] = deliveries.as_slice() else {
        panic!("exactly one socket must receive the claim: {replies:?}")
    };
    assert_eq!(claimed["id"], id);
    assert_eq!(claimed["workerId"], worker);
    assert_eq!(claimed["parentId"], parent);
    assert_eq!(claimed["turn"], 1);
    assert_eq!(claimed["status"], "done");
    assert_eq!(claimed["text"], "covered result");
    assert!(
        wait(|| read_delivery() == json!([[id, "claimed"]])),
        "wait receipt must commit the same row"
    );
    assert!(pushes(&mut c, &parent).is_empty());
    release(&mut c, &parent);
    c.idle(&parent);
    assert_eq!(result(&mut c, &parent)["text"], "released");
    assert_eq!(read_delivery(), json!([[id, "claimed"]]));
    assert!(pushes(&mut c, &parent).is_empty());
}

/// Runs the dependency-free real bridge wait operation under Node against
/// this daemon, aborts it, and keeps its client process alive while a covered
/// worker settles afterwards.
#[test]
fn aborted_native_wait_rejects_promptly_and_releases_coverage() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&w, &mut c);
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
    let (worker, gate) = spawn_gated(
        &w,
        &mut owner,
        "after the aborted wait",
        "native wait released",
    );
    declare_result(
        &w,
        &mut c,
        "director",
        &worker,
        1,
        "status=\"done\"",
        "native wait released",
    );
    gate.release();
    c.idle(&worker);
    assert!(
        wait(|| pushes(&mut c, &parent).iter().any(|t| t.contains(&worker))),
        "the result settled after abort must be pushed, not claimed"
    );
    assert!(wait(|| sql(
        &w,
        &format!(
            "SELECT state FROM result_routes route JOIN turn_results r ON route.result_id=r.id WHERE worker_id='{worker}'"
        )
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
    let parent = seeded_director(&w, &mut c);
    c.idle(&parent);
    let mut owner = w.agent_client(&parent);
    let (worker, settled) = spawn_gated(&w, &mut owner, "idle child", "first result");
    declare_result(
        &w,
        &mut c,
        "director",
        &worker,
        1,
        "status=\"done\"",
        "first result",
    );
    settled.release();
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
    w.expect_prompt("batch A", "result A");
    w.expect_prompt("batch B", "result B");
    let w2 = owner.spawn(&w.path("work"), "batch A");
    let w3 = owner.spawn(&w.path("work"), "batch B");
    c.idle(&w2);
    c.idle(&w3);
    assert_eq!(
        sql(
            &w,
            "SELECT COUNT(*) FROM result_routes WHERE state='pending' AND parent_id IS NOT NULL"
        )[0][0],
        2
    );
    w.expect_case(
        "director",
        vec![delivery_exchange(
            &pending_batch(&w, &parent, &[]),
            "received both results",
        )],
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
    let release = gated_text(&w, "director", "hold the parent busy", "parent is done");
    c.ok(
        "agents.send",
        json!({"id":parent,"text":"hold the parent busy"}),
    );
    c.working(&parent);
    w.expect_prompt("busy child", "done while parent busy");
    let busy = owner.spawn(&w.path("work"), "busy child");
    c.idle(&busy);
    // A busy parent is not handed a follow-up: the row waits in demid and
    // reaches the parent as a new turn once its run ends.
    assert_eq!(pending_results(&w), 1, "the result waits in demid");
    assert!(!written_to(&w, &parent, &busy), "not queued in Pi");
    declare_result(
        &w,
        &mut c,
        "director",
        &busy,
        1,
        "status=\"done\"",
        "done while parent busy",
    );
    release.release();
    c.idle(&parent);
    assert!(wait(|| pushes(&mut c, &parent)
        .iter()
        .any(|t| t.contains(&busy))));
    assert!(
        written_to(&w, &parent, &busy),
        "demid wrote the result to Pi's wire"
    );
    assert!(wait(|| sql(
        &w,
        "SELECT COUNT(*) FROM result_routes WHERE state='pending' AND parent_id IS NOT NULL"
    )[0][0]
        == 0));
}

#[test]
fn stdio_write_is_not_harness_acceptance() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let gate = w.pi_gate("hold acceptance of the result prompt");
    let parent = c.id(
        "agents.spawn",
        json!({"role":"worker","cwd":w.path("work")}),
    );
    c.until(&parent, "parent launched", |r| {
        r["lifecycle"]["state"] == "running"
    });
    let mut owner = w.agent_client(&parent);
    let (worker, finish) = spawn_gated(&w, &mut owner, "receipt test", "child text");
    let expected = result_text(&mut c, &worker, 1, "status=\"done\"", "child text");
    let mut exchange = delivery_exchange(&expected, "accepted");
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"wait":gate.path()}));
    w.expect_case("worker", vec![exchange]);
    finish.release();
    c.idle(&worker);
    let receipt = gate.wait_for_peer();
    assert!(written_to(&w, &parent, &worker));
    assert_eq!(
        sql(
            &w,
            "SELECT state FROM result_routes WHERE parent_id IS NOT NULL"
        )[0][0],
        "pending",
        "matching request bytes are insufficient without the correlated receipt"
    );
    receipt.release();
    assert!(wait(|| sql(
        &w,
        "SELECT state FROM result_routes WHERE parent_id IS NOT NULL"
    )[0][0]
        == "delivered"));
}

#[test]
fn restart_after_accept_before_successful_mark_repeats_same_worker_turn_not_loss() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&w, &mut c);
    c.idle(&parent);
    // Reproduce the mandated boundary deterministically: prevent successful
    // delivered marking while allowing the harness to accept the message.
    sql(
        &w,
        "CREATE TRIGGER fail_delivery_mark BEFORE UPDATE OF state ON result_routes WHEN NEW.state='delivered' BEGIN SELECT RAISE(ABORT, 'accept-to-mark regression'); END",
    );
    let mut owner = w.agent_client(&parent);
    let (worker, gate) = spawn_gated(&w, &mut owner, "one result", "the stored result");
    let expected = result_text(&mut c, &worker, 1, "status=\"done\"", "the stored result");
    let settle = w.pi_gate("hold the first accepted delivery unsettled until crash");
    let mut first = delivery_exchange(&expected, "accepted before restart");
    first["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":settle.path()}));
    w.expect_case("director", vec![first]);
    gate.release();
    c.idle(&worker);
    assert!(
        wait(|| w.daemon_logs().contains("accept-to-mark regression")),
        "must observe acceptance then failed mark"
    );
    let release = settle.wait_for_peer();
    assert!(wait(|| pushes(&mut c, &parent) == [expected.clone()]));
    c.working(&parent);
    let pid = pi_pid(&w, &parent, 1);
    w.kill_daemon();
    sql(&w, "DROP TRIGGER fail_delivery_mark");
    w.start();
    c = w.client();
    wait_for_child_exit(pid);
    drop(release);
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "interrupted");
    assert_eq!(pending_results(&w), 1);
    assert_eq!(pushes(&mut c, &parent), std::slice::from_ref(&expected));
    assert!(!w.agent_dir(&parent).join("launch.2.json").exists());

    // Declare the same exact push only on the new process. The explicit
    // resume must precede delivery of the still-pending worker/turn.
    let continuation = restored_resume_text(&w, &parent, RESTART_REASON);
    w.scripted_role(
        "director",
        json!({"reusable":pi_telemetry(),"steps":[
            pi_text_exchange(&continuation, "director continued"),
            delivery_exchange(&expected, "accepted again after restart")
        ]}),
    );
    c.ok("agents.resume", json!({"id":parent}));
    assert!(wait(|| c.messages(&parent).iter().any(|(kind, text)| kind
        == "agent_message_chunk"
        && text == "accepted again after restart")));
    c.idle(&parent);
    assert_eq!(pushes(&mut c, &parent), [expected.clone(), expected]);
    assert_eq!(result(&mut c, &worker)["turn"], 1);
    assert_eq!(
        sql(
            &w,
            "SELECT state FROM result_routes WHERE parent_id IS NOT NULL"
        ),
        json!([["delivered"]])
    );
}

#[test]
fn a_busy_directors_held_result_survives_interrupt_and_kill() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&w, &mut c);
    let mut owner = w.agent_client(&parent);
    let state = |w: &World, worker: &str| {
        sql(
            w,
            &format!("SELECT state FROM result_routes route JOIN turn_results r ON route.result_id=r.id WHERE worker_id='{worker}'"),
        )[0][0]
            .clone()
    };

    // Busy director: the result waits in demid, not in Pi's queue, so an
    // interrupt clears only the owner's own queued text.
    w.expect_case("director", vec![started("busy before interrupt"),
        json!({"expect":{"type":"prompt","message":"owner later","streamingBehavior":"followUp"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"queued"}}},
            {"record":{"type":"queue_update","steering":[],"followUp":["owner later"]}}
        ]}),
        json!({"expect":{"type":"clear_queue"},"emit":[{"reply":{"success":true,"data":{"steering":[],"followUp":["owner later"]}}}]}),
        json!({"expect":{"type":"abort"},"emit":[
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":true}},
            {"reply":{"success":true}}
        ]})
    ]);
    c.ok(
        "agents.send",
        json!({"id":parent,"text":"busy before interrupt"}),
    );
    c.working(&parent);
    w.expect_prompt("interrupted child", "held through interrupt");
    let first = owner.spawn(&w.path("work"), "interrupted child");
    c.idle(&first);
    c.ok(
        "agents.send",
        json!({"id":parent,"text":"owner later","mode":"follow_up"}),
    );
    assert_eq!(state(&w, &first), "pending", "held while busy");
    assert!(!written_to(&w, &parent, &first));
    declare_result(
        &w,
        &mut c,
        "director",
        &first,
        1,
        "status=\"done\"",
        "held through interrupt",
    );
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
    w.expect_case("director", vec![started("busy before kill")]);
    c.ok(
        "agents.send",
        json!({"id":parent,"text":"busy before kill"}),
    );
    c.working(&parent);
    w.expect_prompt("killed child", "held through kill");
    let second = owner.spawn(&w.path("work"), "killed child");
    c.idle(&second);
    c.ok("agents.stop", json!({"id":parent,"mode":"kill"}));
    c.until(&parent, "killed", |r| r["lifecycle"]["state"] == "stopped");
    assert_eq!(state(&w, &second), "pending");
    declare_result(
        &w,
        &mut c,
        "director",
        &second,
        1,
        "status=\"done\"",
        "held through kill",
    );
    // The delivery pump can briefly hold the child's project permit while
    // checking the stopped recipient. Retry only this pre-replacement refusal.
    let coordinating = json!({
        "code": RpcError::REFUSED,
        "message": "project coordination is in flight; check again before replacing the director"
    });
    let mut next = None;
    assert!(
        wait(|| match c.request("director.new", json!({})) {
            Ok(reply) => {
                next = Some(reply["id"].as_str().unwrap().to_owned());
                true
            }
            Err(error) if error == coordinating => false,
            Err(error) => panic!("director.new: {error}"),
        }),
        "director.new: {coordinating}"
    );
    let next = next.unwrap();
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
    let parent = seeded_director(&w, &mut c);
    let mut owner = w.agent_client(&parent);
    hold_director(&w, &mut c, &parent);
    let workers: Vec<String> = (0..3)
        .map(|i| {
            let task = format!("burst {i}");
            w.expect_prompt(&task, &format!("result {i}"));
            owner.spawn(&w.path("work"), &task)
        })
        .collect();
    for worker in &workers {
        c.idle(worker);
    }
    w.expect_case(
        "worker",
        vec![asked(
            "join a question to the burst",
            "Which colour?",
            &["red", "blue"],
        )],
    );
    let asker = owner.spawn(&w.path("work"), "join a question to the burst");
    c.until(&asker, "asking", |r| r["status"] == "waiting_input");
    assert!(wait(|| routes(&w, &asker, "pending") == 1));
    assert_eq!(pending_results(&w), 3, "nothing reaches a busy director");
    for worker in &workers {
        assert!(!written_to(&w, &parent, worker));
    }

    let request = c.ok("requests.list", json!({"agentId":asker}))[0].clone();
    let route = RoutedRequest {
        request: serde_json::from_value(request).unwrap(),
        agent_name: c.row(&asker)["name"].as_str().unwrap().to_owned(),
    };
    w.expect_case(
        "director",
        vec![delivery_exchange(
            &pending_batch(&w, &parent, &[route]),
            "received joined work",
        )],
    );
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
    let parent = seeded_director(&w, &mut c);
    let mut owner = w.agent_client(&parent);
    let task = "hold a dialog until the daemon crashes";
    w.expect_case("director", vec![asked(task, "Hold", &["a", "b"])]);
    c.ok("agents.send", json!({"id":parent,"text":task}));
    c.until(&parent, "holding", |r| r["status"] == "waiting_input");
    let open = c.ok("requests.list", json!({"agentId":parent}));
    let dialog = open[0]["id"].as_str().unwrap();
    w.expect_prompt("before restart A", "first held");
    w.expect_prompt("before restart B", "second held");
    let a = owner.spawn(&w.path("work"), "before restart A");
    let b = owner.spawn(&w.path("work"), "before restart B");
    c.idle(&a);
    c.idle(&b);
    assert_eq!(pending_results(&w), 2);
    drop(owner);
    w.kill_daemon();
    w.start();
    c = w.client();
    // The dialog expires; the pending result rows remain durable but the
    // interrupted director must not receive either of them before resume.
    assert_eq!(c.row(&parent)["lifecycle"]["state"], "interrupted");
    assert_eq!(c.ok("requests.list", json!({"agentId":parent})), json!([]));
    assert_eq!(
        sql(
            &w,
            &format!("SELECT state FROM requests WHERE id='{dialog}'")
        )[0][0],
        "expired"
    );
    assert_eq!(pending_results(&w), 2);
    assert!(!written_to(&w, &parent, &a) && !written_to(&w, &parent, &b));
    assert!(!w.agent_dir(&parent).join("launch.2.json").exists());
    let continuation = restored_resume_text(&w, &parent, RESTART_REASON);
    let batch = pending_batch(&w, &parent, &[]);
    assert!(batch.contains(&a) && batch.contains(&b));
    w.expect_case(
        "director",
        vec![
            pi_text_exchange(&continuation, "director recovered"),
            delivery_exchange(&batch, "received after daemon restart"),
        ],
    );
    c.ok("agents.resume", json!({"id":parent}));
    assert!(wait(|| c.messages(&parent).iter().any(|(kind, text)| kind
        == "agent_message_chunk"
        && text == "received after daemon restart")));
    assert!(wait(|| pending_results(&w) == 0));
    c.idle(&parent);
    assert_eq!(pushes(&mut c, &parent), [batch]);
}

#[test]
fn an_owner_steered_workers_result_tells_its_parent_the_owner_prompted_it() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&w, &mut c);
    let mut director = w.agent_client(&parent);
    let (worker, first) = spawn_gated(&w, &mut director, "the director's task", "first result");
    declare_result(
        &w,
        &mut c,
        "director",
        &worker,
        1,
        "status=\"done\"",
        "first result",
    );
    first.release();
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
    w.expect_prompt("also check\n  the \"docs\" & <tests>", "checked docs");
    declare_result(
        &w,
        &mut c,
        "director",
        &worker,
        2,
        "status=\"done\" prompted_by=\"owner\" prompt=\"also check the &quot;docs&quot; &amp; &lt;tests&gt;\"",
        "checked docs",
    );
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
    let director_name = c.row(&parent)["name"].as_str().unwrap().to_owned();
    w.expect_prompt(
        &agent_msg(&director_name, &parent, "director again"),
        "third result",
    );
    declare_result(
        &w,
        &mut c,
        "director",
        &worker,
        3,
        "status=\"done\"",
        "third result",
    );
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
    let mut consume = pi_text_exchange("steer: stop after this", "changed direction");
    consume["emit"][0]["reply"]["data"]["disposition"] = json!("queued");
    let emitted = consume["emit"].as_array_mut().unwrap();
    emitted.remove(1); // same outer run
    emitted.insert(0, json!({"record":{"type":"queue_update","steering":["steer: stop after this"],"followUp":[]}}));
    emitted.insert(
        2,
        json!({"record":{"type":"queue_update","steering":[],"followUp":[]}}),
    );
    let task = "director starts work";
    let mut opening = started(task);
    opening["emit"]
        .as_array_mut()
        .unwrap()
        .push(json!({"record":{"type":"message_end","message":{"role":"user","content":task}}}));
    w.expect_case("worker", vec![opening, consume]);
    let steered = director.spawn(&w.path("work"), "director starts work");
    c.working(&steered);
    declare_result(
        &w,
        &mut c,
        "director",
        &steered,
        1,
        "status=\"done\" prompted_by=\"owner\" prompt=\"steer: stop after this\"",
        "changed direction",
    );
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

    // Restart after the owner prompt is consumed, but before settlement.
    // Keep the historical attribution without inventing a result or replaying
    // the interrupted turn. Only a new owner prompt can own the next result.
    let still_working = gated_text(&w, "worker", "owner slow", "must not settle");
    c.ok("agents.send", json!({"id":worker,"text":"owner slow"}));
    assert!(wait(|| c.messages(&worker).iter().any(|(kind, text)| {
        kind == "user_message_chunk" && text.contains("owner slow")
    })));
    c.working(&worker);
    let parked_at = still_working.wait_for_peer();
    let pid = pi_pid(&w, &worker, 1);
    let settled_pushes = pushes(&mut c, &parent);
    drop(director);
    w.kill_daemon();
    w.start();
    c = w.client();
    wait_for_child_exit(pid);
    drop(parked_at);
    for id in [&worker, &parent] {
        assert_eq!(c.row(id)["lifecycle"]["state"], "interrupted");
        assert!(!w.agent_dir(id).join("launch.2.json").exists());
    }
    assert_eq!(result(&mut c, &worker)["turn"], 3);
    assert_eq!(pushes(&mut c, &parent), settled_pushes);
    let continuation = restored_resume_text(&w, &worker, RESTART_REASON);
    w.expect_prompt(&continuation, "worker continued safely");
    let resumed = result_text(
        &mut c,
        &worker,
        4,
        "status=\"done\"",
        "worker continued safely",
    );
    w.expect_case(
        "director",
        vec![delivery_exchange(&resumed, "received resumed result")],
    );
    c.ok("agents.resume", json!({"id":worker}));
    assert!(wait(|| result(&mut c, &worker)["turn"] == 4));
    c.idle(&worker);
    assert_eq!(result(&mut c, &worker)["ownerPrompt"], Value::Null);
    assert_eq!(pushes(&mut c, &parent), settled_pushes);
    c.ok("agents.resume", json!({"id":parent}));
    assert!(wait(|| pushes(&mut c, &parent).last() == Some(&resumed)));
    c.idle(&parent);

    let task = "owner after resume";
    w.expect_prompt(task, "new owner result");
    let prompted = result_text(
        &mut c,
        &worker,
        5,
        "status=\"done\" prompted_by=\"owner\" prompt=\"owner after resume\"",
        "new owner result",
    );
    w.expect_case(
        "director",
        vec![delivery_exchange(&prompted, "received new owner result")],
    );
    c.ok("agents.send", json!({"id":worker,"text":task}));
    assert!(wait(|| c.messages(&parent).iter().any(|(kind, text)| kind
        == "agent_message_chunk"
        && text == "received new owner result")));
    c.idle(&worker);
    c.idle(&parent);
    assert_eq!(result(&mut c, &worker)["ownerPrompt"], task);
    assert_eq!(
        pushes(&mut c, &parent),
        [settled_pushes, vec![resumed, prompted]].concat()
    );
}

#[test]
fn error_result_push_carries_the_error_text() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&w, &mut c);
    let mut owner = w.agent_client(&parent);
    let gate = w.pi_gate("worker failure after expected delivery is installed");
    w.expect_case("worker", vec![json!({"expect":{"type":"prompt","message":"fail this turn","streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}}, {"wait":gate.path()},
        {"record":{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"provider exploded"}}},
        {"record":{"type":"agent_end","messages":[],"willRetry":false}},
        {"record":{"type":"agent_settled","aborted":false}}
    ]})]);
    let failed = owner.spawn(&w.path("work"), "fail this turn");
    declare_result(
        &w,
        &mut c,
        "director",
        &failed,
        1,
        "status=\"error\"",
        "error: provider exploded",
    );
    gate.release();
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
    w.start();
    let mut c = w.client();
    let parent = seeded_director(&w, &mut c);
    let gate = w.pi_gate("finish manual compaction");
    let summary = json!({"summary":"compacted","firstKeptEntryId":"entry","tokensBefore":64});
    w.expect_case("director", vec![json!({"expect":{"type":"compact"},"emit":[
        {"record":{"type":"compaction_start","reason":"manual"}},
        {"wait":gate.path()},
        {"record":{"type":"compaction_end","reason":"manual","aborted":false,"willRetry":false,"result":summary}},
        {"reply":{"success":true,"data":summary}}
    ]})]);
    let mut owner = w.agent_client(&parent);
    let mut compactor = w.client();
    let id = parent.clone();
    let compact = std::thread::spawn(move || compactor.ok("agents.compact", json!({"id":id})));
    c.until(&parent, "compacting", |r| r["status"] == "compacting");
    w.expect_prompt("result during compaction", "delayed result");
    let worker = owner.spawn(&w.path("work"), "result during compaction");
    c.idle(&worker);
    assert_eq!(pending_results(&w), 1);
    assert!(!written_to(&w, &parent, &worker));
    declare_result(
        &w,
        &mut c,
        "director",
        &worker,
        1,
        "status=\"done\"",
        "delayed result",
    );
    gate.release();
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
