//! Real daemon, socket and delivery routes. Only Pi's output and the bridge
//! witnesses are scripted. The native question below really needs an answer;
//! the settled lead report must never become a second harness interaction.

use super::*;

const BLOCKED: &str = "Outcome: blocked\nThe export is unavailable.";
const REPLY: &str = "project.replyHandoff";
const DISMISS: &str = "project.dismissHandoff";

fn setup() -> (World, Client, String, String) {
    let mut world = World::sandbox();
    enable_worker_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    (world, owner, root, lead)
}

fn transfer(owner: &mut Client, root: &str, lead: &str, method: &str, revision: u64) -> Value {
    let receipt = owner.ok(
        method,
        json!({"directorId":root,"leadId":lead,"expectedRevision":revision,
            "operationId":format!("01M9TH7A28JVDZ30P89K9R00{revision:02}")}),
    );
    assert_eq!(receipt["disposition"]["status"], "applied", "{receipt}");
    receipt["authority"].clone()
}

fn held_report(world: &World, owner: &mut Client, lead: &str, turn: u32, output: &str) {
    let text = format!("Private check {turn}");
    let gate = gate_report(world, owner, lead, turn, &text, None, output);
    owner.ok(
        "agents.send",
        json!({"id":lead,"text":text,"authority":{"leadId":lead,"revision":1}}),
    );
    gate.release();
    settled_reply(owner, lead, output);
}

fn delegated_blocker(world: &World, owner: &mut Client, root: &str, lead: &str, prompt: &str) {
    let input = delegated_input(root, prompt);
    let gate = gate_report(world, owner, lead, 1, &input, None, BLOCKED);
    delegate(world, root, lead, prompt);
    gate.release();
}

/// Use the immutable result identity, not a guessed delivery sequence or a
/// matching body. Both projects deliberately report the very same blocker.
fn handoff(owner: &mut Client, root: &str, lead: &str, turn: u32, private: bool) -> Value {
    let row = owner.until(lead, "owner needed for blocked report", |row| {
        row["blockedHandoff"]["target"]["turn"] == turn
    });
    let page = history(owner, root, lead);
    let latest = &page["replies"][0];
    assert_eq!(latest["result"]["id"], lead);
    assert_eq!(latest["result"]["text"], BLOCKED);
    assert_eq!(latest["result"]["turn"], turn);
    assert_eq!(row["openRequests"], 0);
    assert_eq!(
        row["lastSettledTurn"],
        json!({"turn":turn,"status":"done","reportOutcome":"blocked"})
    );
    let authority = owner.ok("project.authority", json!({"leadId":lead}));
    assert_eq!(authority["pendingRequests"], json!([]));
    let target = json!({"authority":authority["authority"],"deliveryId":latest["id"],"turn":turn});
    assert_eq!(
        row["blockedHandoff"],
        json!({"target":target,"body":"The export is unavailable.","private":private,"truncated":false})
    );
    target
}

fn refuse_both(client: &mut Client, target: &Value) {
    assert!(client.request(DISMISS, target.clone()).is_err());
    assert!(
        client
            .request(REPLY, json!({"target":target,"text":"Do not send"}))
            .is_err()
    );
}

fn ask_after_pickup(world: &World, input: &str, behavior: &str) -> PiGate {
    let mut exchange = director_exchange(input, "Noted Atlas.", None);
    exchange["expect"]["streamingBehavior"] = json!(behavior);
    let ask = world.pi_gate("director received Atlas; before deciding to ask");
    let records = exchange["emit"].as_array_mut().unwrap();
    let first_assistant = records
        .iter()
        .position(|event| event["record"]["message"]["role"] == "assistant")
        .unwrap();
    let after_answer = records.split_off(first_assistant);
    records.extend([
        json!({"wait":ask.path()}),
        json!({"record":{"type":"extension_ui_request","method":"select","id":"export-choice",
            "title":"Use last month's export?","options":["yes","no"]}}),
    ]);
    world.expect_case("director", vec![exchange, json!({
        "expect":{"type":"extension_ui_response","id":"export-choice","value":"no"},"emit":after_answer
    })]);
    ask
}

fn director_decision(owner: &mut Client, root: &str) -> Value {
    owner.until(root, "native decision", |r| r["status"] == "waiting_input");
    let requests = owner.ok("requests.list", json!({}));
    assert_eq!(requests.as_array().unwrap().len(), 1);
    assert_eq!(requests[0]["agentId"], root);
    assert_eq!(requests[0]["nativeId"], "export-choice");
    requests[0]["id"].clone()
}

fn answer_decision(owner: &mut Client, root: &str, id: Value) {
    owner.ok("requests.respond", json!({"requestId":id,
        "response":{"kind":"elicitation","response":{"action":"accept","content":{"answer":"no"}}}}));
    settled_reply(owner, root, "Noted Atlas.");
    assert_eq!(owner.ok("requests.list", json!({})), json!([]));
}

#[test]
fn exact_director_push_defers_only_its_handoff_through_a_native_decision() {
    let (world, mut owner, root, lead) = setup();
    let other = spawn_lead(&world, &root, OTHER);
    declare_push(
        &world,
        &result_prompt(&other, OTHER, 1, BLOCKED),
        "Noted Beacon.",
        None,
    );
    delegated_blocker(&world, &mut owner, &root, &other, "Check Beacon");
    settled_reply(&mut owner, &root, "Noted Beacon.");
    let earlier = handoff(&mut owner, &root, &other, 1, false);

    let push = result_prompt(&lead, LEAD, 1, BLOCKED);
    let ask = ask_after_pickup(&world, &push, "followUp");
    delegated_blocker(&world, &mut owner, &root, &lead, "Check Atlas");
    let ask = ask.wait_for_peer();
    await_message(&mut owner, &root, "user_message_chunk", &push);
    owner.until(&root, "director considering Atlas", |r| {
        r["status"] == "thinking"
    });
    assert_eq!(
        owner.row(&lead)["lastSettledTurn"]["reportOutcome"],
        "blocked"
    );
    assert!(owner.row(&lead)["blockedHandoff"].is_null());
    assert_eq!(owner.row(&other)["blockedHandoff"]["target"], earlier);
    assert_eq!(owner.ok("requests.list", json!({})), json!([]));

    ask.release();
    let id = director_decision(&mut owner, &root);
    assert!(owner.row(&lead)["blockedHandoff"].is_null());
    assert_eq!(owner.row(&other)["blockedHandoff"]["target"], earlier);
    answer_decision(&mut owner, &root, id);
    // The director took no further action. Answering a native request does
    // not resolve a lead's blocker, and there is now no request to answer.
    let target = handoff(&mut owner, &root, &lead, 1, false);
    assert_eq!(target["authority"]["handler"], "director");
    let mut director = world.agent_client(&root);
    assert!(director.row(&lead)["blockedHandoff"].is_null());
    refuse_both(&mut director, &target);
    let mut mixed = target.clone();
    mixed["deliveryId"] = earlier["deliveryId"].clone();
    refuse_both(&mut owner, &mixed);

    // This is a new ordinary owner message to exactly Atlas, not Take,
    // a response to the director, or a replay of the report text.
    let reply = "Use the printed copy.";
    let next = gate_before_assistant(
        &world,
        "worker",
        director_exchange(reply, "Read the copy.", None),
    );
    let result = format!(
        "<agent-result id=\"{lead}\" name=\"{LEAD}\" turn=\"2\" status=\"done\" prompted_by=\"owner\" prompt=\"{reply}\">\nRead the copy.\n</agent-result>"
    );
    declare_push(&world, &result, "Copy noted.", None);
    assert_eq!(
        owner.ok(REPLY, json!({"target":target,"text":reply})),
        "sent"
    );
    let next = next.wait_for_peer();
    owner.until(&lead, "new reply started", |row| {
        row["status"] == "thinking" && row["blockedHandoff"].is_null()
    });
    refuse_both(&mut owner, &target);
    assert_eq!(owner.row(&other)["blockedHandoff"]["target"], earlier);
    assert_eq!(
        owner.ok("project.authority", json!({"leadId":lead}))["authority"],
        target["authority"]
    );
    next.release();
    settled_reply(&mut owner, &root, "Copy noted.");
    assert_eq!(
        prompt_inputs(&world, &lead, 1),
        [delegated_input(&root, "Check Atlas"), reply.to_owned()]
    );
    assert_eq!(
        prompt_inputs(&world, &other, 1),
        [delegated_input(&root, "Check Beacon")]
    );
    assert!(owner.row(&lead)["blockedHandoff"].is_null());
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
}

fn coordinate(owner: &mut Client, root: &str, thinking: PiGate) -> common::PiGateRelease {
    owner.ok("agents.send", json!({"id":root,"text":"Coordinate"}));
    let thinking = thinking.wait_for_peer();
    owner.until(root, "director working", |r| r["status"] == "thinking");
    thinking
}

#[test]
fn prompt_director_wait_extends_the_delivery_opportunity_without_premature_alerts() {
    use std::time::{Duration, Instant};
    let (world, mut owner, root, lead) = setup();
    let mut feed = Client::connect(&world.runtime().join("demid.sock"));
    feed.ok(
        "hello",
        json!({"client":"terminal_tui","protocolVersion":demi_protocol::PROTOCOL_VERSION}),
    );
    feed.ok("tui.alerts.subscribe", json!({"onlyWhen":"unfocused"}));
    let thinking = gate_before_assistant(
        &world,
        "director",
        director_exchange("Coordinate", "Reviewed it.", None),
    );
    let thinking = coordinate(&mut owner, &root, thinking);
    delegated_blocker(&world, &mut owner, &root, &lead, "Check");
    settled_reply(&mut owner, &lead, BLOCKED);
    let mut quiet = |duration| {
        feed.r.get_ref().set_read_timeout(Some(duration)).unwrap();
        let start = Instant::now();
        assert_eq!(feed.note(), None, "premature desktop alert");
        assert!(start.elapsed() >= Duration::from_millis(300));
        assert!(owner.row(&lead)["blockedHandoff"].is_null());
    };
    // A busy director needs a chance to call wait. Exercise several real
    // delivery sweeps before making that call, not an immediate same-tick win.
    quiet(Duration::from_millis(350));
    let claimed = world
        .agent_client(&root)
        .ok("agents.wait", json!({"ids":[lead],"timeoutMs":0}));
    assert_eq!(
        claimed["renderedResults"],
        result_prompt(&lead, LEAD, 1, BLOCKED)
    );
    // Processing a received result can last beyond the initial offer grace.
    quiet(Duration::from_secs(2));
    thinking.release();
    settled_reply(&mut owner, &root, "Reviewed it.");
    let target = handoff(&mut owner, &root, &lead, 1, false);
    assert_eq!(claimed["deliveries"][0]["id"], target["deliveryId"]);
    feed.r.get_ref().set_read_timeout(Some(WAIT)).unwrap();
    let alert = feed.note().expect("idle director left Atlas unresolved");
    assert_eq!(alert["method"], "tui.alert");
    assert_eq!(alert["params"]["title"], "Project needs input");
    assert_eq!(alert["params"]["body"], "Open Inbox in Demi.");
}

#[test]
fn late_director_wait_leaves_review_open_but_its_real_decision_temporarily_replaces_it() {
    let (world, mut owner, root, lead) = setup();
    let ask = ask_after_pickup(&world, "Coordinate", "steer");
    let ask = coordinate(&mut owner, &root, ask);
    delegated_blocker(&world, &mut owner, &root, &lead, "Check");
    // Merely being busy in General is not evidence of handling this lead.
    // The fallback can appear before a late wait picks up the exact result.
    let target = handoff(&mut owner, &root, &lead, 1, false);
    let mut director = world.agent_client(&root);
    let claimed = director.ok("agents.wait", json!({"ids":[lead],"timeoutMs":0}));
    assert_eq!(
        claimed["renderedResults"],
        result_prompt(&lead, LEAD, 1, BLOCKED)
    );
    assert_eq!(claimed["deliveries"][0]["id"], target["deliveryId"]);
    // Let another routing sweep pass while the director still has the exact
    // result. A late pickup must not pull the row out from under its reader.
    let other = spawn_lead(&world, &root, OTHER);
    transfer(&mut owner, &root, &other, "project.takeQuiet", 0);
    held_report(&world, &mut owner, &other, 1, BLOCKED);
    let unrelated = handoff(&mut owner, &root, &other, 1, true);
    assert_eq!(owner.row(&lead)["blockedHandoff"]["target"], target);

    ask.release();
    let id = director_decision(&mut owner, &root);
    owner.until(&lead, "the exact native decision takes precedence", |row| {
        row["blockedHandoff"].is_null()
    });
    refuse_both(&mut owner, &target);
    assert_eq!(owner.row(&other)["blockedHandoff"]["target"], unrelated);
    answer_decision(&mut owner, &root, id);
    assert_eq!(handoff(&mut owner, &root, &lead, 1, false), target);

    // Only actual new work on the lead supersedes the old blocker.
    let retry = gate_before_assistant(
        &world,
        "worker",
        director_exchange(
            &delegated_input(&root, "Try another source"),
            "Found it.",
            None,
        ),
    );
    declare_push(
        &world,
        &result_prompt(&lead, LEAD, 2, "Found it."),
        "Received it.",
        None,
    );
    director.ok(
        "agents.send",
        json!({"id":lead,"text":"Try another source"}),
    );
    let retry = retry.wait_for_peer();
    owner.until(&lead, "lead resumed", |r| {
        r["status"] == "thinking" && r["blockedHandoff"].is_null()
    });
    refuse_both(&mut owner, &target);
    retry.release();
    settled_reply(&mut owner, &root, "Received it.");
    assert!(owner.row(&lead)["blockedHandoff"].is_null());
}

#[test]
fn unavailable_director_leaves_the_blocker_and_unclaimed_result_for_the_owner() {
    let (world, mut owner, root, lead) = setup();
    let input = delegated_input(&root, "Check");
    let gate = gate_report(&world, &mut owner, &lead, 1, &input, None, BLOCKED);
    delegate(&world, &root, &lead, "Check");
    owner.ok("agents.stop", json!({"id":root,"mode":"kill"}));
    owner.until(&root, "stopped director", |r| {
        r["lifecycle"]["state"] == "stopped"
    });
    gate.release();
    let target = handoff(&mut owner, &root, &lead, 1, false);
    let claim = owner.ok("agents.wait", json!({"ids":[lead],"timeoutMs":0}));
    assert_eq!(claim["deliveries"][0]["id"], target["deliveryId"]);
    assert_eq!(owner.row(&lead)["blockedHandoff"]["target"], target);
    assert_eq!(owner.row(&root)["lifecycle"]["state"], "stopped");
}

#[test]
fn private_blocker_survives_handback_and_restart_but_exact_dismissal_persists() {
    let (mut world, mut owner, root, lead) = setup();
    let taken = transfer(&mut owner, &root, &lead, "project.takeQuiet", 0);
    held_report(&world, &mut owner, &lead, 1, BLOCKED);
    let before = handoff(&mut owner, &root, &lead, 1, true);
    assert_eq!(before["authority"], taken);
    let returned = transfer(&mut owner, &root, &lead, "project.handbackLive", 1);
    let target = handoff(&mut owner, &root, &lead, 1, true);
    assert_eq!(target["authority"], returned);
    assert_eq!(target["deliveryId"], before["deliveryId"]);
    refuse_both(&mut owner, &before);
    assert!(
        owner
            .request(REPLY, json!({"target":target,"text":"Not while delegated"}))
            .is_err()
    );
    let mut director = world.agent_client(&root);
    assert!(director.row(&lead)["blockedHandoff"].is_null());
    assert!(director.ok("agents.result", json!({"id":lead})).is_null());
    assert_eq!(
        director.ok("agents.wait", json!({"ids":[lead],"timeoutMs":0}))["deliveries"],
        json!([])
    );
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    assert_eq!(prompt_inputs(&world, &lead, 1), ["Private check 1"]);

    world.restart();
    owner = world.client();
    assert_eq!(handoff(&mut owner, &root, &lead, 1, true), target);
    owner.ok(DISMISS, target.clone());
    assert!(owner.row(&lead)["blockedHandoff"].is_null());
    assert_eq!(
        reply_seen(&history(&mut owner, &root, &lead), BLOCKED),
        Some(false)
    );
    let claim = owner.ok("agents.wait", json!({"ids":[lead],"timeoutMs":0}));
    assert_eq!(claim["deliveries"][0]["id"], target["deliveryId"]);
    world.restart();
    owner = world.client();
    let row = owner.row(&lead);
    assert_eq!(row["lastSettledTurn"]["reportOutcome"], "blocked");
    assert!(row["blockedHandoff"].is_null());
    assert!(!world.agent_dir(&lead).join("launch.2.json").exists());
    assert!(!world.agent_dir(&root).join("launch.2.json").exists());
}

#[test]
fn refused_reply_without_a_new_pi_turn_preserves_the_exact_handoff() {
    let (world, mut owner, root, lead) = setup();
    transfer(&mut owner, &root, &lead, "project.takeQuiet", 0);
    held_report(&world, &mut owner, &lead, 1, BLOCKED);
    let target = handoff(&mut owner, &root, &lead, 1, true);
    for text in ["   ", " /new"] {
        let error = owner
            .request(REPLY, json!({"target":target,"text":text}))
            .unwrap_err();
        assert_eq!(error["noEffect"], "refused");
    }
    let text = "Try my copy.";
    world.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":text,"streamingBehavior":"steer"},
            "emit":[{"reply":{"success":false,"error":"Synthetic Pi refusal"}}]
        })],
    );
    let error = owner
        .request(REPLY, json!({"target":target,"text":text}))
        .unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("Synthetic Pi refusal"),
        "{error}"
    );
    assert_eq!(prompt_inputs(&world, &lead, 1), ["Private check 1", text]);
    assert_eq!(owner.idle(&lead)["blockedHandoff"]["target"], target);
    assert_eq!(owner.row(&lead)["lastSettledTurn"]["turn"], 1);
    owner.ok(DISMISS, target);
    assert!(owner.row(&lead)["blockedHandoff"].is_null());
}

#[test]
fn deleting_a_held_workspace_lead_retires_private_reports_and_keeps_reviewed_files() {
    let mut world = World::sandbox();
    enable_worker_witness(&mut world);
    world.start_daemon(&[]);
    let repo = world.init_repo("private", "plan", "original", true);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = world.agent_client(&root).id(
        "agents.spawn",
        json!({"role":"worker","name":LEAD,"cwd":repo,"workspace":{"kind":"isolated","base":"main"}}),
    );
    let row = owner.idle(&lead);
    let dir = std::path::Path::new(row["cwd"].as_str().unwrap());
    let jj = row["jjWorkspace"].as_str().unwrap();
    transfer(&mut owner, &root, &lead, "project.takeQuiet", 0);
    held_report(
        &world,
        &mut owner,
        &lead,
        1,
        "Outcome: complete\nAudit finished.",
    );
    assert_eq!(checkpoints(&mut owner, &root)[0]["turn"], 1);
    held_report(&world, &mut owner, &lead, 2, BLOCKED);
    let blocked = handoff(&mut owner, &root, &lead, 2, true);
    world.ok(&["agent", "stop", &lead]);
    owner.until(&lead, "parked", |row| row["lifecycle"]["state"] == "parked");
    let mut tui = open_tui(&world);
    choose_project(&mut tui, LEAD);
    show(&mut tui, "You handling");
    tui.key(b" ad");
    show(&mut tui, "Forget workspace; keep files");
    show(&mut tui, &lead);
    show(&mut tui, jj);
    tui.key(b"f");
    show(&mut tui, "Deleted Atlas.");
    show(&mut tui, "Workspace forgotten; files kept at");
    tui.key(ESC);
    wait_recipient(&mut tui, "director");
    assert_eq!(
        std::fs::read_to_string(dir.join("plan")).unwrap(),
        "original"
    );
    assert!(!world.jj(&repo, &["workspace", "list"]).contains(jj));
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
    assert!(owner.request(DISMISS, blocked).is_err());
    assert!(prompt_inputs(&world, &root, 1).is_empty());
    assert!(tui.quit().success());
}

#[test]
fn newer_work_fences_old_gestures_and_updates_never_consume_handoffs() {
    let (world, mut owner, root, lead) = setup();
    transfer(&mut owner, &root, &lead, "project.takeQuiet", 0);
    held_report(
        &world,
        &mut owner,
        &lead,
        1,
        "Outcome: complete\nAudit finished.",
    );
    let updates = checkpoints(&mut owner, &root);
    assert_eq!(updates[0]["turn"], 1);
    held_report(&world, &mut owner, &lead, 2, BLOCKED);
    let old = handoff(&mut owner, &root, &lead, 2, true);
    let ack = |delivery: &Value| json!({"directorId":root,"observed":[{"leadId":lead,"deliveryId":delivery}]});
    assert!(
        owner
            .request("project.ackUpdates", ack(&old["deliveryId"]))
            .is_err()
    );
    assert_eq!(checkpoints(&mut owner, &root), updates);

    let mut second = world.client();
    let retry = gate_report(&world, &mut second, &lead, 3, "Try again", None, BLOCKED);
    second.ok(
        "agents.send",
        json!({"id":lead,"text":"Try again","authority":{"leadId":lead,"revision":1}}),
    );
    owner.until(&lead, "old report superseded before new settlement", |r| {
        r["status"] == "thinking" && r["blockedHandoff"].is_null()
    });
    refuse_both(&mut owner, &old);
    retry.release();
    let current = handoff(&mut second, &root, &lead, 3, true);
    assert_ne!(old["deliveryId"], current["deliveryId"]);
    refuse_both(&mut owner, &old);
    let mut wrong_turn = current.clone();
    wrong_turn["turn"] = old["turn"].clone();
    refuse_both(&mut owner, &wrong_turn);
    assert_eq!(owner.row(&lead)["blockedHandoff"]["target"], current);
    second.ok(DISMISS, current);
    assert!(owner.row(&lead)["blockedHandoff"].is_null());
    assert_eq!(checkpoints(&mut owner, &root), updates);

    held_report(&world, &mut owner, &lead, 4, BLOCKED);
    let next = handoff(&mut owner, &root, &lead, 4, true);
    second.ok("project.ackUpdates", ack(&updates[0]["latest"]));
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
    assert_eq!(owner.row(&lead)["blockedHandoff"]["target"], next);
    world.expect_prompt("Use my copy.", "Read the private copy.");
    assert_eq!(
        owner.ok(REPLY, json!({"target":next,"text":"Use my copy."})),
        "sent"
    );
    settled_reply(&mut owner, &lead, "Read the private copy.");
    assert!(owner.row(&lead)["blockedHandoff"].is_null());
    assert_eq!(
        prompt_inputs(&world, &lead, 1),
        [
            "Private check 1",
            "Private check 2",
            "Try again",
            "Private check 4",
            "Use my copy."
        ]
    );
    assert!(prompt_inputs(&world, &root, 1).is_empty());
}

#[test]
fn identical_blocked_text_from_a_worker_unverified_lead_and_director_is_not_a_handoff() {
    let (world, mut owner, root, lead) = setup();
    let child = spawn_lead(&world, &lead, "Sampler");
    // Let the same first-line marker travel the entire delivery chain. The
    // direct lead has native run markers but no report eligibility witness.
    let input = demi_protocol::envelope::format_agent_message(
        LEAD,
        &demi_protocol::ids::AgentId(lead.clone()),
        "Sample",
    );
    world.expect_prompt(&input, BLOCKED);
    let mut exchange = director_exchange(
        &result_prompt(&child, "Sampler", 1, BLOCKED),
        BLOCKED,
        Some(1),
    );
    exchange["expect"]["streamingBehavior"] = json!("followUp");
    world.expect_case("worker", vec![exchange]);
    declare_push(
        &world,
        &result_prompt(&lead, LEAD, 1, BLOCKED),
        BLOCKED,
        None,
    );
    delegate(&world, &lead, &child, "Sample");
    settled_reply(&mut owner, &root, BLOCKED);
    for id in [&child, &lead, &root] {
        let row = owner.row(id);
        assert_eq!(row["lastSettledTurn"], json!({"turn":1,"status":"done"}));
        assert!(row["blockedHandoff"].is_null());
        assert_eq!(owner.ok("agents.result", json!({"id":id}))["text"], BLOCKED);
    }
    assert_eq!(owner.ok("requests.list", json!({})), json!([]));
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
}
