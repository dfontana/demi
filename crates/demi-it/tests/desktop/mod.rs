//! Desktop notifications (DESIGN §12) through demid's real helper process:
//! demi-it's `__notify` records to the first TUI's XDG_RUNTIME_DIR instead of
//! reaching a desktop service.
use super::*;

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

fn answer(c: &mut Client, id: &str) {
    c.until(id, "waiting", |r| r["status"] == "waiting_input");
    let request = c.ok("requests.list", json!({"agentId": id}))[0]["id"].clone();
    c.ok(
        "requests.respond",
        json!({"requestId": request, "response": {"kind": "elicitation",
            "response": {"action": "accept", "content": {"answer": "red"}}}}),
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
    let a = c.spawn_named(&w.path("work"), &ask("select", json!({})), "asker");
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
    c.ok(
        "agents.send",
        json!({"id": a, "text": ask("select", json!({}))}),
    );
    answer(&mut c, &a);
    c.idle(&a);
    first.ok(
        "tui.presence",
        json!({"visible": false, "focusedAgentId": a}),
    );
    c.ok(
        "agents.send",
        json!({"id": a, "text": fake(json!({"error": "boom"}))}),
    );
    assert_eq!(expect(&desk, 2)[1], "Agent failed\tasker reported an error");

    // A worker whose director listens reports to it, not the desktop, until
    // the director stops.
    let d = ensure_director(&mut c);
    let child = w.agent_client(&d).spawn(&w.path("work"), "child task");
    c.idle(&child);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(notes(&desk).len(), 2, "{:?}", notes(&desk));
    c.ok("agents.stop", json!({"id": d, "mode": "kill"}));
    c.ok("agents.send", json!({"id": child, "text": "again"}));
    let name = c.row(&child)["name"].as_str().unwrap().to_owned();
    assert_eq!(
        expect(&desk, 3)[2],
        format!("Agent finished\t{name} finished its turn")
    );

    // A failing notifier is logged once and then never run again.
    fs::write(desk.join("notify-fail"), "").unwrap();
    let b = c.spawn_named(&w.path("work"), &ask("select", json!({})), "second");
    expect(&desk, 4);
    answer(&mut c, &b);
    c.idle(&b);
    std::thread::sleep(Duration::from_millis(2100));
    c.ok(
        "agents.send",
        json!({"id": b, "text": fake(json!({"error": "boom"}))}),
    );
    c.idle(&b);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(notes(&desk).len(), 4);
    let logs = w.daemon_logs();
    assert_eq!(
        logs.matches("desktop notifications unavailable").count(),
        1,
        "{logs}"
    );
    assert!(logs.contains("fake notifier is down"), "{logs}");
    assert!(!w.path("other-desk/notifications.log").exists());
}
