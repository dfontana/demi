use super::*;
use demi_protocol::interaction::{InteractionRequest, RoutedRequest};

fn request_texts(c: &mut Client, id: &str) -> Vec<String> {
    c.user_texts(id)
        .into_iter()
        .filter(|text| text.starts_with("<agent-request"))
        .collect()
}

fn script_request_push(w: &World, c: &mut Client, worker: &str, request: Value) {
    let request: InteractionRequest = serde_json::from_value(request).unwrap();
    let agent_name = c.row(worker)["name"].as_str().unwrap().to_owned();
    let message = demi_protocol::envelope::format_requests(&[RoutedRequest {
        request,
        agent_name,
    }]);
    let mut exchange = pi_text_exchange(&message, "received the delegated request");
    exchange["expect"]["streamingBehavior"] = json!("followUp");
    w.expect_case("director", vec![exchange]);
}

fn script_select(w: &World, task: &str, title: &str, answered: bool) {
    let mut ask = hold(task);
    ask["emit"].as_array_mut().unwrap().push(json!({"record":{
        "type":"extension_ui_request","method":"select","id":"color","title":title,"options":["red","blue"]
    }}));
    let mut case = vec![ask];
    if answered {
        case.push(json!({"expect":{"type":"extension_ui_response","id":"color","value":"red"},"emit":[
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"red"}]}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}));
    }
    w.expect_case("worker", case);
}

#[test]
fn director_replacement_reparents_pending_request_and_new_parent_can_answer() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let old = c.id("director.ensure", json!({}));
    c.idle(&old);
    c.ok("agents.stop", json!({"id":old, "mode":"kill"}));
    let mut parent = w.agent_client(&old);
    script_select(&w, "ask owner for a color", "Choose color", true);
    let worker = parent.spawn(&w.path("work"), "ask owner for a color");
    c.until(&worker, "pending child request", |row| {
        row["status"] == "waiting_input"
    });
    let request = c.ok("requests.list", json!({}))[0].clone();
    let request_id = request["id"].clone();
    assert_eq!(sql(&w, "SELECT state FROM request_routes")[0][0], "pending");
    assert!(request_texts(&mut c, &old).is_empty());
    script_request_push(&w, &mut c, &worker, request);
    w.expect_case(
        "director",
        vec![delivered(&mut c, &worker, 1, "red", "received result")],
    );

    let next = c.id("director.new", json!({}));
    c.idle(&next);
    assert!(wait(|| request_texts(&mut c, &next)
        .iter()
        .any(|text| text.contains(request_id.as_str().unwrap()))));
    assert_eq!(c.row(&worker)["parentId"], next);
    let mut director = w.agent_client(&next);
    assert_eq!(director.ok("requests.list", json!({}))[0]["id"], request_id);
    assert_eq!(parent.ok("requests.list", json!({})), json!([]));
    director.ok(
        "requests.respond",
        json!({"requestId":request_id,"response":{
            "kind":"elicitation","response":{"action":"accept","content":{"answer":"red"}}
        }}),
    );
    c.idle(&worker);
    assert_eq!(c.ok("requests.list", json!({})), json!([]));
    assert!(request_texts(&mut c, &old).is_empty());
    assert!(wait(
        || c.ok("agents.result", json!({"id":next}))["turn"] == 2
    ));
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    assert_eq!(request_texts(&mut c, &next).len(), 1);
    assert_eq!(c.row(&worker)["parentId"], next);
}

#[test]
fn delivered_open_request_is_pushed_again_to_a_replacement_director_in_plain_json_with_a_hint() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let old = c.id("director.ensure", json!({}));
    c.idle(&old);
    let release = w.pi_gate("director is free to receive the request");
    let mut turn = pi_text_exchange("first keep the director busy", "director ready");
    turn["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":release.path()}));
    w.expect_case("director", vec![turn]);
    c.ok(
        "agents.send",
        json!({"id":old,"text":"first keep the director busy"}),
    );
    c.working(&old);
    let mut parent = w.agent_client(&old);
    script_select(
        &w,
        "ask with special characters",
        "Pick \"one\" <now>",
        false,
    );
    let worker = parent.spawn(&w.path("work"), "ask with special characters");
    c.until(&worker, "asking", |row| row["openRequests"] == 1);
    let request = c.ok("requests.list", json!({}))[0].clone();
    let request_id = request["id"].as_str().unwrap().to_owned();
    script_request_push(&w, &mut c, &worker, request);
    release.release();
    assert!(wait(
        || sql(&w, "SELECT state FROM request_routes")[0][0] == "delivered"
    ));
    c.idle(&old);
    let pushed = request_texts(&mut c, &old);
    assert_eq!(pushed.len(), 1);
    assert!(!pushed[0].contains("&quot;"), "{}", pushed[0]);
    assert!(pushed[0].contains(r#"Pick \"one\" <now>"#), "{}", pushed[0]);
    assert!(
        pushed[0].contains(&format!(
            r#"answer with: answer {{"request_id":"{request_id}","answer":<value>}}"#
        )),
        "{}",
        pushed[0]
    );

    let next = c.id("director.new", json!({}));
    c.idle(&next);
    assert!(
        wait(|| request_texts(&mut c, &next)
            .iter()
            .any(|text| text.contains(&request_id))),
        "the open request reaches the new director"
    );
    // A shape error names the expected envelope.
    let mut director = w.agent_client(&next);
    let refused = director
        .request(
            "requests.respond",
            json!({"requestId":request_id,"response":{"answer":"red"}}),
        )
        .unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains(r#"response must be {"kind":"elicitation""#),
        "{refused}"
    );
}
