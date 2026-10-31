use super::*;

#[test]
fn director_replacement_reparents_pending_request_and_new_parent_can_answer() {
    let mut w = World::new();
    w.start();
    let mut c = w.client();
    let old = c.ok("director.ensure", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&old);
    c.ok("agents.stop", json!({"id":old, "mode":"kill"}));
    let mut parent = w.agent_client(&old);
    let worker = parent.spawn(&w.path("work"), &ask("select", json!({})));
    c.until(&worker, "pending child request", |row| {
        row["status"] == "waiting_input"
    });
    let request_id = c.ok("requests.list", json!({}))[0]["id"].clone();
    assert_eq!(sql(&w, "SELECT state FROM request_routes")[0][0], "pending");
    assert!(request_pushes(&mut c, &old).is_empty());

    let next = c.ok("director.new", json!({}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    c.idle(&next);
    assert!(wait(|| request_pushes(&mut c, &next)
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
    assert!(request_pushes(&mut c, &old).is_empty());
    w.kill_daemon();
    w.start();
    let mut c = w.client();
    assert_eq!(request_pushes(&mut c, &next).len(), 1);
    assert_eq!(c.row(&worker)["parentId"], next);
}
