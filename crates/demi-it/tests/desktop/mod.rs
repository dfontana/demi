//! Desktop policy with a fake harness, PTYs and synthetic OSC 99 feed subscribers.
//! No terminal emulator or desktop service is involved.
use super::*;
use crate::pty::TuiPty;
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

pub(super) fn expect(feed: &mut Client, title: &str, body: &str) {
    let value = feed.note().expect("desktop alert");
    assert_eq!(value["method"], "tui.alert");
    assert_eq!(value["params"]["title"], title);
    assert_eq!(value["params"]["body"], body);
}

pub(super) fn assert_quiet(feed: &mut Client) {
    feed.r
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    assert!(feed.note().is_none(), "unexpected desktop alert");
    feed.r
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
}

fn terminal_tui(w: &World) -> Client {
    let mut tui = Client::connect(&w.runtime().join("demid.sock"));
    let hello = tui.ok(
        "hello",
        json!({"client":"terminal_tui", "protocolVersion":PROTOCOL_VERSION}),
    );
    let caps = hello["capabilities"].as_array().unwrap();
    assert!(caps.contains(&json!("tui.alerts.v2")));
    assert!(!caps.contains(&json!("tui.alerts.v1")));
    tui
}

fn subscription() -> Value {
    json!({"onlyWhen":"unfocused"})
}

pub(super) fn desktop(w: &World) -> Client {
    let mut tui = terminal_tui(w);
    tui.ok("tui.alerts.subscribe", subscription());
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
fn alert_subscribe_notification_cannot_take_over_a_terminal_tui_socket() {
    use std::io::Write;

    let mut world = World::socket_only();
    world.start_daemon(&[]);
    for params in [json!({}), json!({"onlyWhen":"always"})] {
        let mut old = terminal_tui(&world);
        assert!(old.request("tui.alerts.subscribe", params).is_err());
        old.ok("tui.presence", json!({"visible":true}));
    }
    let mut tui = terminal_tui(&world);
    writeln!(
        tui.w,
        "{}",
        json!({"jsonrpc":"2.0","method":"tui.alerts.subscribe","params":subscription()})
    )
    .unwrap();
    assert!(tui.request("tui.alerts.subscribe", subscription()).is_err());
    tui.ok("tui.presence", json!({"visible":false}));
    // Only a correlated request immediately after modern owner hello can
    // convert this transport from RPC to the one-way alert feed.
    let _feed = desktop(&world);
}

// Kitty v0.51.0 DesktopIntegration.query_response, macOS (no close events).
const KITTY: &str = concat!(
    "a=focus,report:o=always,unfocused,invisible:u=0,1,2:",
    "p=title,body,?,close,icon,alive,buttons:w=1:",
    "s=system,silent,error,info,question,warn,warning"
);

fn query(tui: &mut TuiPty, generation: usize) -> String {
    tui.wait_for("desktop capability query", WAIT, |t| {
        String::from_utf8_lossy(t.output())
            .matches(":p=?;\x1b\\")
            .count()
            == generation
    });
    let wire = String::from_utf8_lossy(tui.output());
    let (before, _) = wire.rsplit_once(":p=?;\x1b\\").unwrap();
    before.rsplit_once("\x1b]99;i=").unwrap().1.into()
}

fn negotiated_tui(w: &World) -> (TuiPty, String) {
    let mut tui = TuiPty::spawn(w, 24, 100, &[("EDITOR", "true")]);
    let id = query(&mut tui, 1);
    assert!(!tui.output_contains(b":p=title:"));
    tui.send(format!("\x1b]99;i={id}:p=?;{KITTY}\x1b\\").as_bytes());
    tui.wait_for("selected director", WAIT, |t| t.shown("To director"));
    // The dedicated alert socket subscribes after the ordinary connection.
    tui.collect(Duration::from_millis(200));
    (tui, id)
}

fn one_request(tui: &TuiPty, body: &str) {
    let wire = String::from_utf8_lossy(tui.output());
    assert_eq!(wire.matches(":p=title:").count(), 1);
    assert_eq!(wire.matches(":p=body:").count(), 1);
    let (before, _) = wire.split_once(":p=title:").unwrap();
    let (id, _) = before
        .rsplit_once("\x1b]99;i=")
        .unwrap()
        .1
        .split_once(':')
        .unwrap();
    assert!(wire.contains(&format!(
        "\x1b]99;i={id}:o=unfocused:a=-focus:f=ZGVtaQ==:p=title:d=0:e=1;QWdlbnQgbmVlZHMgaW5wdXQ=\x1b\\\
         \x1b]99;i={id}:o=unfocused:a=-focus:p=body:d=1:e=1;{body}\x1b\\"
    )));
}

#[test]
fn terminal_focus_is_decided_at_receipt_on_one_path_even_across_handoff() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let director = ensure_director(&mut c);
    let (mut first, id) = negotiated_tui(&w);
    let (mut second, _) = negotiated_tui(&w);
    first.key(b"\x1b[I");
    second.key(b"\x1b[O");

    // Both clients select the director. The oldest terminal gets the wire
    // request even while focused; no rerouting to the unfocused second path.
    question(&w, "worker", "choose a color", "pty-color");
    let worker = c.spawn_named(&w.path("work"), "choose a color", "asker");
    first.wait_for("unselected worker alert", WAIT, |t| {
        t.output_contains(b":p=body:d=1:e=1;")
    });
    answer(&mut c, &worker);
    c.idle(&worker);
    second.collect(Duration::from_millis(100));
    assert!(!second.output_contains(b":p=title:"));

    // Ctrl-G lends the terminal to $EDITOR. A stale reply, then a correlated
    // answer lacking o=unfocused, must not revive the previous subscription.
    first.send(b"i\x07");
    let fresh = query(&mut first, 2);
    assert_ne!(fresh, id);
    first.send(
        format!(
            "\x1b]99;i={id}:p=?;{KITTY}\x1b\\\x1b]99;i={fresh}:p=?;o=always:p=title,body\x1b\\"
        )
        .as_bytes(),
    );
    first.collect(Duration::from_millis(200));
    assert!(second.shown("To director"));
    question(&w, "director", "selected question", "pty-director");
    c.ok(
        "agents.send",
        json!({"id":director,"text":"selected question"}),
    );
    second.wait_for("selected director alert", WAIT, |t| {
        t.output_contains(b":p=body:d=1:e=1;")
    });
    answer(&mut c, &director);
    c.idle(&director);
    second.quit();
    let mut fallback = desktop(&w);
    question(&w, "worker", "after handoff", "pty-next");
    let next = c.spawn_named(&w.path("work"), "after handoff", "next");
    expect(
        &mut fallback,
        "Agent needs input",
        "next has an open request",
    );
    answer(&mut c, &next);
    c.idle(&next);
    first.quit();
    one_request(&first, "YXNrZXIgaGFzIGFuIG9wZW4gcmVxdWVzdA=="); // asker
    one_request(&second, "ZGlyZWN0b3IgaGFzIGFuIG9wZW4gcmVxdWVzdA=="); // director
}

#[test]
fn desktop_ignores_legacy_selection_but_keeps_debounce_and_listening_parents() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();

    let mut legacy = Client::connect(&w.runtime().join("demid.sock"));
    let info = legacy.ok(
        "hello",
        json!({"client":"tui","protocolVersion":PROTOCOL_VERSION,
               "desktopEnvironment":{"xdgRuntimeDir":"/ignored"}}),
    );
    assert!(
        !info["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(demi_protocol::daemon::TUI_ALERTS_CAPABILITY))
    );
    assert!(
        legacy
            .request("tui.alerts.subscribe", subscription())
            .is_err()
    );

    let mut ordinary = terminal_tui(&w);
    ordinary.ok("events.subscribe", json!({}));
    assert!(
        ordinary
            .request("tui.alerts.subscribe", subscription())
            .is_err()
    );

    let mut desk = desktop(&w);
    let mut other = desktop(&w);

    // A request notifies; the settlement right after it is debounced.
    question(&w, "worker", "first question", "first-color");
    let a = c.spawn_named(&w.path("work"), "first question", "asker");
    expect(&mut desk, "Agent needs input", "asker has an open request");
    assert_quiet(&mut other);
    answer(&mut c, &a);
    c.idle(&a);
    assert_quiet(&mut desk);
    // Legacy selection is neither a reason to suppress nor to reroute.
    std::thread::sleep(Duration::from_millis(2100));
    legacy.ok(
        "tui.presence",
        json!({"visible": true, "focusedAgentId": a}),
    );
    question(&w, "worker", "focused question", "focused-color");
    c.ok("agents.send", json!({"id":a,"text":"focused question"}));
    expect(&mut desk, "Agent needs input", "asker has an open request");
    assert_quiet(&mut other);
    answer(&mut c, &a);
    c.idle(&a);
    legacy.ok(
        "tui.presence",
        json!({"visible": false, "focusedAgentId": a}),
    );
    failed(&w, "worker", "first failure", "boom", false);
    c.spawn_named(&w.path("work"), "first failure", "failing");
    expect(&mut desk, "Agent failed", "failing reported an error");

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
    assert_quiet(&mut desk);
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
    expect(
        &mut desk,
        "Agent finished",
        "other-reporter finished its turn",
    );

    desk.w.shutdown(std::net::Shutdown::Write).unwrap();
    assert!(desk.note().is_none());
    drop(desk);
    question(&w, "worker", "question after disconnect", "second-color");
    let b = c.spawn_named(&w.path("work"), "question after disconnect", "second");
    expect(
        &mut other,
        "Agent needs input",
        "second has an open request",
    );
    answer(&mut c, &b);
    c.idle(&b);
    assert_quiet(&mut other);
    let mut replacement = desktop(&w);
    assert_quiet(&mut replacement);
    ordinary
        .r
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    while let Some(value) = ordinary.note() {
        assert_ne!(
            value["method"], "tui.alert",
            "ordinary stream leaked desktop alerts"
        );
    }
}
