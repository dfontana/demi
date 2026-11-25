//! Desktop notifications (DESIGN §12) through demid's real helper process:
//! demi-it's `__notify` records to the first TUI's XDG_RUNTIME_DIR instead of
//! reaching a desktop service.
use super::*;
use common::{pi_capture, pi_text_exchange};

pub(super) fn question(w: &World, role: &str, task: &str, native_id: &str) {
    let capture =
        include_str!("../../../../fixtures/pi/pi-ext-ui-select-answer-then-abort-pending.jsonl");
    let mut dialog = pi_capture(capture, "out", |rec| rec["method"] == "select");
    dialog["id"] = json!(native_id);
    w.expect_case(role, vec![
        json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":dialog}
        ]}),
        json!({"expect":{"type":"extension_ui_response","id":native_id,"value":"1. red — Choose red."},"emit":[
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"red"}]}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]})
    ]);
}

pub(super) fn failed(w: &World, role: &str, task: &str, error: &str, retry: bool) {
    let message = json!({"record":{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":error}}});
    let mut emit = vec![
        json!({"reply":{"success":true,"data":{"disposition":"started"}}}),
        json!({"record":{"type":"agent_start"}}),
        message.clone(),
    ];
    if retry {
        emit.extend([
            json!({"record":{"type":"agent_end","messages":[],"willRetry":true}}),
            json!({"record":{"type":"auto_retry_start","attempt":1,"maxAttempts":2,"delayMs":0,"errorMessage":error}}),
            json!({"record":{"type":"agent_start"}}),
            message,
            json!({"record":{"type":"auto_retry_end","success":false,"attempt":2,"finalError":error}}),
        ]);
    }
    emit.extend([
        json!({"record":{"type":"agent_end","messages":[],"willRetry":false}}),
        json!({"record":{"type":"agent_settled","aborted":false}}),
    ]);
    w.expect_case(role, vec![json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"}, "emit":emit})]);
}

fn notes(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("notifications.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Wait for exactly `n` notifications, never more.
fn expect(dir: &Path, n: usize) -> Vec<String> {
    let mut got = Vec::new();
    let ok = wait(|| {
        got = notes(dir);
        assert!(got.len() <= n, "unexpected notification: {got:?}");
        got.len() == n
    });
    assert!(ok, "expected {n} notifications, got {got:?}");
    got
}

fn tui(w: &World, dir: &Path) -> Client {
    fs::create_dir_all(dir).unwrap();
    let mut tui = Client::connect(&w.runtime().join("demid.sock"));
    tui.ok(
        "hello",
        json!({"client": "tui", "protocolVersion": PROTOCOL_VERSION,
            "desktopEnvironment": {"xdgRuntimeDir": dir}}),
    );
    tui
}

pub(super) fn answer(c: &mut Client, id: &str) {
    c.until(id, "waiting", |r| r["status"] == "waiting_input");
    let request = c.ok("requests.list", json!({"agentId": id}))[0]["id"].clone();
    c.ok(
        "requests.respond",
        json!({"requestId": request, "response": {"kind": "elicitation",
            "response": {"action": "accept", "content": {"answer": "1. red — Choose red."}}}}),
    );
}

#[test]
fn desktop_notifications_follow_focus_debounce_listening_parents_and_fail_once() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    // Only the first TUI's environment is used.
    let desk = w.path("desk");
    let mut first = tui(&w, &desk);
    let _second = tui(&w, &w.path("other-desk"));

    // A request notifies; the settlement right after it is debounced.
    question(&w, "worker", "first question", "first-color");
    let a = c.spawn_named(&w.path("work"), "first question", "asker");
    assert_eq!(
        expect(&desk, 1),
        ["Agent needs input\tasker has an open request"]
    );
    answer(&mut c, &a);
    c.idle(&a);
    // Focus suppresses only while the TUI is visible.
    std::thread::sleep(Duration::from_millis(2100));
    first.ok(
        "tui.presence",
        json!({"visible": true, "focusedAgentId": a}),
    );
    question(&w, "worker", "focused question", "focused-color");
    c.ok("agents.send", json!({"id":a,"text":"focused question"}));
    answer(&mut c, &a);
    c.idle(&a);
    first.ok(
        "tui.presence",
        json!({"visible": false, "focusedAgentId": a}),
    );
    failed(&w, "worker", "first failure", "boom", false);
    c.ok("agents.send", json!({"id":a,"text":"first failure"}));
    assert_eq!(expect(&desk, 2)[1], "Agent failed\tasker reported an error");

    // A worker whose director listens reports to it, not the desktop, until
    // the director stops.
    let d = ensure_director(&mut c);
    let child = w.agent_client(&d).id(
        "agents.spawn",
        json!({"role":"worker","name":"reporter","cwd":w.path("work")}),
    );
    let incoming = format!(
        "<agent-result id=\"{child}\" name=\"reporter\" turn=\"1\" status=\"done\" prompted_by=\"owner\" prompt=\"child task\">\nfirst report\n</agent-result>"
    );
    let mut delivery = pi_text_exchange(&incoming, "received");
    delivery["expect"]["streamingBehavior"] = json!("followUp");
    w.expect_case("director", vec![delivery]);
    w.expect_prompt("child task", "first report");
    c.ok("agents.send", json!({"id":child,"text":"child task"}));
    c.idle(&child);
    assert!(wait(|| c.ok("agents.result", json!({"id":d}))["turn"] == 1));
    assert_eq!(notes(&desk).len(), 2, "{:?}", notes(&desk));
    let tail = w.agent_client(&d).id(
        "agents.spawn",
        json!({"role":"worker","name":"other-reporter","cwd":w.path("work")}),
    );
    c.ok("agents.stop", json!({"id": d, "mode": "kill"}));
    w.expect_prompt("report with no listening parent", "second report");
    c.ok(
        "agents.send",
        json!({"id":tail,"text":"report with no listening parent"}),
    );
    c.idle(&tail);
    // Distinct text makes a late erroneous alert for `reporter` unable to
    // masquerade as this notification after its director stopped.
    assert_eq!(
        expect(&desk, 3)[2],
        "Agent finished\tother-reporter finished its turn"
    );

    // A failing notifier is logged once and then never run again.
    fs::write(desk.join("notify-fail"), "").unwrap();
    question(&w, "worker", "notifier failure question", "notifier-color");
    let b = c.spawn_named(&w.path("work"), "notifier failure question", "second");
    expect(&desk, 4);
    answer(&mut c, &b);
    c.idle(&b);
    std::thread::sleep(Duration::from_millis(2100));
    failed(&w, "worker", "notifier failure follow-up", "boom", false);
    c.ok(
        "agents.send",
        json!({"id":b,"text":"notifier failure follow-up"}),
    );
    c.idle(&b);
    std::thread::sleep(Duration::from_millis(300));
    let notifications = notes(&desk);
    assert_eq!(notifications.len(), 4);
    assert!(
        !notifications
            .iter()
            .any(|note| note == "Agent finished\treporter finished its turn")
    );
    let logs = w.daemon_logs();
    assert_eq!(
        logs.matches("desktop notifications unavailable").count(),
        1,
        "{logs}"
    );
    assert!(logs.contains("fake notifier is down"), "{logs}");
    assert!(!w.path("other-desk/notifications.log").exists());
}
