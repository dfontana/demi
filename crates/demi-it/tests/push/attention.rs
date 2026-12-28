//! The real daemon decides both alerts; only the terminal subscriber, Pi and
//! curl are scripted. Check both sinks through completed notification sweeps.
use super::*;
use crate::project_conversations::{enable_worker_witness, gate_report};
use desktop_cases::{assert_quiet, desktop, expect};

const BLOCKED: &str = "Outcome: blocked\nPRIVATE export decision";

fn setup() -> (World, Client, Client, String, String) {
    let mut w = ntfy_world();
    enable_worker_witness(&mut w);
    w.config(NTFY);
    w.start_with_checks();
    let mut owner = w.client();
    let root = ensure_director(&mut owner);
    let lead = w.agent_client(&root).id(
        "agents.spawn",
        json!({"role":"worker", "name":"PRIVATE-Atlas", "cwd":w.path("work")}),
    );
    owner.idle(&lead);
    let feed = desktop(&w);
    (w, owner, feed, root, lead)
}

fn transfer(owner: &mut Client, root: &str, lead: &str, revision: u64) {
    let method = if revision == 0 {
        "project.takeQuiet"
    } else {
        "project.handbackLive"
    };
    let receipt = owner.ok(
        method,
        json!({
            "directorId":root, "leadId":lead, "expectedRevision":revision,
            "operationId":format!("01M9TH7A28JVDZ30P89K9R82{revision:02}")
        }),
    );
    assert_eq!(receipt["disposition"]["status"], "applied", "{receipt}");
}

fn held_send(owner: &mut Client, lead: &str, text: &str) {
    owner.ok(
        "agents.send",
        json!({"id":lead, "text":text,
        "authority":{"leadId":lead,"revision":1}}),
    );
}

fn blocked_target(owner: &mut Client, lead: &str, turn: u32) -> Value {
    let row = owner.until(lead, "owner handoff", |row| {
        row["blockedHandoff"]["target"]["turn"] == turn
    });
    assert_eq!(row["openRequests"], 0);
    row["blockedHandoff"]["target"].clone()
}

fn no_more(w: &World, feed: &mut Client, count: usize) {
    quiet(w, count);
    assert_quiet(feed);
}

#[test]
fn held_blockers_alert_once_each_not_on_dismiss_handback_or_restart() {
    let (mut w, mut owner, mut feed, root, lead) = setup();
    transfer(&mut owner, &root, &lead, 0);
    // An earlier real director success would make a quiet tree eligible.
    director_text(&w, &mut owner, &root, "seed", "ready");
    assert_eq!(titles(&w, 1), ["Director settled"]);
    for turn in [1, 2] {
        let prompt = format!("Private check {turn}");
        let report = gate_report(&w, &mut owner, &lead, turn, &prompt, None, BLOCKED);
        held_send(&mut owner, &lead, &prompt);
        report.release();
        let target = blocked_target(&mut owner, &lead, turn);
        if turn == 1 {
            owner.ok("project.dismissHandoff", target);
        }
        expect(&mut feed, "Project needs input", "Open Inbox in Demi.");
        let n = turn as usize + 1;
        assert_eq!(titles(&w, n)[n - 1], "Project needs input");
        assert_eq!(calls(&w)[n - 1].body, "Open Inbox in Demi.");
        no_more(&w, &mut feed, n);
    }
    transfer(&mut owner, &root, &lead, 1);
    let target = blocked_target(&mut owner, &lead, 2);
    assert_eq!(target["authority"]["handler"], "director");
    no_more(&w, &mut feed, 3);
    w.stop_daemon();
    w.start_with_checks();
    let mut owner = w.client();
    let mut feed = desktop(&w);
    assert_eq!(blocked_target(&mut owner, &lead, 2), target);
    no_more(&w, &mut feed, 3);
}

#[test]
fn held_lead_question_needs_owner_but_its_child_still_has_a_parent() {
    let (w, mut owner, mut feed, root, lead) = setup();
    transfer(&mut owner, &root, &lead, 0);
    let ask_open = |title: &str| {
        ask(
            &w,
            "worker",
            "select",
            json!({"leave_open":true,"title":title}),
        )
    };
    held_send(&mut owner, &lead, &ask_open("private choice"));
    owner.until(&lead, "held lead asks", |r| r["openRequests"] == 1);
    expect(&mut feed, "Agent needs input", "Open Inbox in Demi.");
    assert_eq!(titles(&w, 1), ["Agent needs input"]);
    assert_eq!(calls(&w)[0].body, "Open Inbox in Demi.");
    let child = w
        .agent_client(&lead)
        .spawn(&w.path("work"), &ask_open("branch choice"));
    owner.until(&child, "child asks its parent", |r| r["openRequests"] == 1);
    no_more(&w, &mut feed, 1);
    // A pending route to a perpetually busy parent has a bounded grace.
    expect(&mut feed, "Agent needs input", "Open Inbox in Demi.");
    assert_eq!(titles(&w, 2), ["Agent needs input", "Agent needs input"]);
    transfer(&mut owner, &root, &lead, 1);
    no_more(&w, &mut feed, 2);
}

#[test]
fn question_from_still_private_work_after_handback_does_not_disclose_project_or_prompt() {
    let (w, mut owner, mut feed, root, lead) = setup();
    transfer(&mut owner, &root, &lead, 0);
    let gate = w.pi_gate("before private question");
    let mut turn = working("PRIVATE task");
    turn["emit"].as_array_mut().unwrap().extend([
        json!({"wait":gate.path()}),
        json!({"record":{"type":"extension_ui_request", "method":"select", "id":"protected",
            "title":"PRIVATE question", "options":["yes","no"]}}),
    ]);
    w.expect_case("worker", vec![turn]);
    held_send(&mut owner, &lead, "PRIVATE task");
    let gate = gate.wait_for_peer();
    owner.working(&lead);
    transfer(&mut owner, &root, &lead, 1);
    gate.release();
    owner.until(&lead, "protected request", |r| r["openRequests"] == 1);
    assert_eq!(
        w.agent_client(&root).ok("requests.list", json!({})),
        json!([])
    );
    expect(&mut feed, "Agent needs input", "Open Inbox in Demi.");
    assert_eq!(titles(&w, 1), ["Agent needs input"]);
    assert_eq!(calls(&w)[0].body, "Open Inbox in Demi.");
    no_more(&w, &mut feed, 1);
}

fn gated_delivery(w: &World, prompt: &str, ask_owner: bool) -> common::PiGate {
    let handling = w.pi_gate("received delivery");
    let mut exchange = pi_text_exchange(prompt, "still unanswered");
    exchange["expect"]["streamingBehavior"] = json!("followUp");
    let records = exchange["emit"].as_array_mut().unwrap();
    records.insert(3, json!({"wait":handling.path()}));
    if ask_owner {
        let finish = records.split_off(4);
        records.push(
            json!({"record":{"type":"extension_ui_request","method":"select",
            "id":"director-decision","title":"PRIVATE option","options":["yes","no"]}}),
        );
        w.expect_case(
            "director",
            vec![
                exchange,
                json!({
                    "expect":{"type":"extension_ui_response","id":"director-decision","value":"no"},
                    "emit": finish
                }),
            ],
        );
    } else {
        w.expect_case("director", vec![exchange]);
    }
    handling
}

fn delegated_blocker(ask_owner: bool) {
    let (w, mut owner, mut feed, root, lead) = setup();
    let push = format!(
        "<agent-result id=\"{lead}\" name=\"PRIVATE-Atlas\" turn=\"1\" status=\"done\">\n{BLOCKED}\n</agent-result>"
    );
    let handling = gated_delivery(&w, &push, ask_owner);
    let prompt = "check export";
    let input =
        demi_protocol::envelope::format_agent_message("director", &root.as_str().into(), prompt);
    let report = gate_report(&w, &mut owner, &lead, 1, &input, None, BLOCKED);
    send(&mut w.agent_client(&root), &lead, prompt);
    report.release();
    let handling = handling.wait_for_peer();
    owner.working(&root);
    assert!(owner.row(&lead)["blockedHandoff"].is_null());
    no_more(&w, &mut feed, 0);
    handling.release();
    if ask_owner {
        owner.until(&root, "director asks", |r| r["openRequests"] == 1);
        expect(
            &mut feed,
            "Agent needs input",
            "director has an open request",
        );
        assert_eq!(titles(&w, 1), ["Director needs input"]);
        let request = owner.ok("requests.list", json!({}))[0].clone();
        assert_eq!(request["agentId"], root);
        owner.ok(
            "requests.respond",
            json!({"requestId":request["id"], "response":{
                "kind":"elicitation", "response":{"action":"accept", "content":{"answer":"no"}}
            }}),
        );
    }
    owner.idle(&root);
    let target = blocked_target(&mut owner, &lead, 1);
    if !ask_owner {
        expect(&mut feed, "Project needs input", "Open Inbox in Demi.");
        assert_eq!(titles(&w, 1), ["Project needs input"]);
    }
    no_more(&w, &mut feed, 1);
    owner.ok("project.dismissHandoff", target);
    no_more(&w, &mut feed, 1);
}

#[test]
fn delivered_blocker_alerts_only_when_director_settles_without_resolving_it() {
    delegated_blocker(false);
}

#[test]
fn director_question_already_alerted_for_the_delivered_blocker() {
    delegated_blocker(true);
}

#[test]
fn native_question_falls_back_only_after_its_parent_stops_handling_it() {
    let (w, mut owner, mut feed, root, lead) = setup();
    let hold = routing_gate(&w, "director", "stay busy", "ready");
    send(&mut owner, &root, "stay busy");
    owner.working(&root);
    let task = ask(&w, "worker", "select", json!({"leave_open":true}));
    send(&mut owner, &lead, &task);
    owner.until(&lead, "delegated question", |r| r["openRequests"] == 1);
    let request = owner.ok("requests.list", json!({"agentId":lead}))[0].clone();
    let prompt =
        demi_protocol::envelope::format_requests(&[demi_protocol::interaction::RoutedRequest {
            request: serde_json::from_value(request.clone()).unwrap(),
            agent_name: "PRIVATE-Atlas".into(),
        }]);
    let handling = gated_delivery(&w, &prompt, false);
    no_more(&w, &mut feed, 0);
    hold.release();
    let handling = handling.wait_for_peer();
    owner.working(&root);
    assert!(wait(
        || sql(&w, "SELECT state FROM request_routes")[0][0] == "delivered"
    ));
    no_more(&w, &mut feed, 0);
    handling.release();
    owner.idle(&root);
    expect(&mut feed, "Agent needs input", "Open Inbox in Demi.");
    assert_eq!(titles(&w, 1), ["Agent needs input"]);
    assert_eq!(owner.ok("requests.list", json!({})), json!([request]));
    no_more(&w, &mut feed, 1);
}
