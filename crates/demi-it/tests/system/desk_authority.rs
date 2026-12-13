//! Owner authority journeys over the shipping TUI and daemon. The PTY sees
//! normal app frames; the independent client only seeds work and reads back
//! daemon evidence. A strict, offline scripted Pi checks the native inputs.

use std::fs;

use demi_protocol::envelope::{escape, format_agent_message, format_requests};
use demi_protocol::ids::AgentId;
use demi_protocol::interaction::RoutedRequest;
use serde_json::{Value, json};

use crate::common::{Client, PiGate, WAIT, World, ensure_director, pi_text_exchange, wait};
use crate::pty::{ESC, TuiPty};

const LEAD: &str = "Atlas";
const OTHER: &str = "Beacon";
const TASK: &str = "Review the Atlas export";
const QUESTION: &str = "Keep both export headers?";
const NATIVE: &str = "atlas-q17";
const ANSWER: &str = "Keep both headers";
const FINISHED: &str = "Compatibility check complete.";
const DRAFT: &str = "Private draft for Atlas only.";
const NOTE: &str = "Please update the export docs.";
const HOLD: &str = "Hold the director turn for the review";
const HANDOFF_REPLY: &str = "Return note recorded offline.";

fn setup() -> (World, Client, String) {
    let mut world = World::socket_only();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    (world, owner, director)
}

fn spawn_lead(world: &World, director: &str, name: &str, task: Option<&str>) -> String {
    let mut params = json!({"role":"worker", "cwd":world.path("work"), "name":name});
    if let Some(task) = task {
        params["task"] = json!(task);
    }
    world.agent_client(director).id("agents.spawn", params)
}

fn show(tui: &mut TuiPty, text: &str) {
    tui.wait_for(text, WAIT, |t| t.shown(text));
}

fn mobile(world: &World) -> TuiPty {
    let mut tui = TuiPty::spawn(world, 28, 54, &[("TERM", "xterm-256color")]);
    show(&mut tui, "To director");
    tui
}

fn look(tui: &mut TuiPty) {
    tui.key(b" w");
    show(tui, "› General");
    for _ in 0..3 {
        if tui.shown("› Atlas") {
            break;
        }
        tui.key(b"j");
    }
    show(tui, "› Atlas");
    tui.key(b"\r");
    show(tui, "Atlas / Overview");
    show(tui, "l lead");
    tui.key(b"l");
    show(tui, "To Atlas");
}

fn state(owner: &mut Client, lead: &str) -> Value {
    owner.ok("project.authority", json!({"leadId":lead}))
}

fn authority(lead: &str, director: &str, revision: u64, handler: &str) -> Value {
    json!({"leadId":lead,"directorId":director,"revision":revision,"handler":handler})
}

fn model_inputs(world: &World, id: &str, launch: u32) -> Vec<Value> {
    let path = world.agent_dir(id).join(format!("events.{launch}.log"));
    fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {path:?}: {err}"))
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\t');
            if parts.nth(1)? != "i" {
                return None;
            }
            let input: Value = serde_json::from_str(parts.nth(1)?).unwrap();
            matches!(
                input["type"].as_str(),
                Some("prompt" | "steer" | "follow_up" | "extension_ui_response")
            )
            .then_some(input)
        })
        .collect()
}

fn hold_director(world: &World, owner: &mut Client, id: &str) -> PiGate {
    let gate = world.pi_gate(HOLD);
    let mut exchange = pi_text_exchange(HOLD, "Background director turn complete.");
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":gate.path()}));
    world.expect_case("director", vec![exchange]);
    owner.ok("agents.send", json!({"id":id,"text":HOLD}));
    gate
}

fn delivery(world: &World, text: &str, reply: &str) {
    let mut exchange = pi_text_exchange(text, reply);
    exchange["expect"]["streamingBehavior"] = json!("followUp");
    world.expect_case("director", vec![exchange]);
}

fn ask_atlas(world: &World, prompt: &str) {
    world.expect_case("worker", vec![
        json!({"expect":{"type":"prompt","message":prompt,"streamingBehavior":"steer"},"emit":[
            {"reply":{"success":true,"data":{"disposition":"started"}}},
            {"record":{"type":"agent_start"}},
            {"record":{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":prompt}]}}},
            {"record":{"type":"extension_ui_request","method":"select","id":NATIVE,"title":QUESTION,
                "options":["Drop the old header",ANSWER]}}
        ]}),
        json!({"expect":{"type":"extension_ui_response","id":NATIVE,"value":ANSWER},"emit":[
            {"record":{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":FINISHED}]}}},
            {"record":{"type":"agent_end","messages":[],"willRetry":false}},
            {"record":{"type":"agent_settled","aborted":false}}
        ]}),
    ]);
}

fn pending_atlas(owner: &mut Client, lead: &str) -> Value {
    owner.until(lead, "native decision waiting", |row| {
        row["status"] == "waiting_input"
    });
    let requests = owner.ok("requests.list", json!({"agentId":lead}));
    assert_eq!(requests.as_array().unwrap().len(), 1, "{requests}");
    assert_eq!(requests[0]["agentId"], lead);
    assert_eq!(requests[0]["nativeId"], NATIVE);
    requests[0].clone()
}

fn take(
    tui: &mut TuiPty,
    owner: &mut Client,
    lead: &str,
    director: &str,
    pending: &[&str],
) -> Value {
    tui.key(b" pd");
    show(tui, "Take Atlas?");
    show(tui, &format!("Scope: Atlas / {lead}"));
    show(tui, &format!("{} open request(s)", pending.len()));
    show(tui, "No answer or chat message is sent.");
    show(tui, "Enter take");
    assert_eq!(
        state(owner, lead)["authority"],
        authority(lead, director, 0, "director")
    );
    tui.key(b"\r");
    show(tui, "Takeover confirmed for Atlas");
    let taken = state(owner, lead);
    let current = authority(lead, director, 1, "owner");
    assert_eq!(taken["authority"], current);
    assert_eq!(taken["pendingRequests"], json!(pending));
    assert_eq!(taken["receipt"]["authority"], current);
    assert_eq!(taken["receipt"]["disposition"], json!({"status":"applied"}));
    assert!(taken["receipt"]["operationId"].is_string());
    taken
}

fn attempt_prompt(tui: &mut TuiPty, text: &str) {
    tui.key(b"i");
    tui.paste(text.as_bytes());
    tui.key(b"\r");
}

fn answer(tui: &mut TuiPty, context: &str) {
    show(tui, QUESTION);
    show(tui, "From Atlas · atlas-q17");
    show(tui, "Answers only this request, not the chat.");
    show(tui, context);
    tui.key(b"j");
    show(tui, &format!("› 2. {ANSWER}"));
    tui.key(b"\r");
}

fn assert_exact_answer(world: &World, lead: &str, prompt: &str) {
    let inputs = model_inputs(world, lead, 1);
    assert_eq!(
        inputs.len(),
        2,
        "only the task and its native answer: {inputs:?}"
    );
    assert_eq!(inputs[0]["type"], "prompt");
    assert_eq!(inputs[0]["message"], prompt);
    assert_eq!(
        inputs[1],
        json!({"type":"extension_ui_response","id":NATIVE,"value":ANSWER})
    );
}

fn decision_text(request: &str, lead: &str) -> String {
    format!(
        "<project-decision request=\"{}\" agent=\"{}\">{}</project-decision>",
        escape(request),
        escape(lead),
        escape(ANSWER)
    )
}

#[test]
fn mobile_direct_work_requires_take_and_returns_one_confirmed_decision_to_exact_parent() {
    let (mut world, mut owner, director) = setup();
    let hold = hold_director(&world, &mut owner, &director);
    let release = hold.wait_for_peer();
    let prompt = format_agent_message("director", &AgentId(director.clone()), TASK);
    ask_atlas(&world, &prompt);
    let lead = spawn_lead(&world, &director, LEAD, None);
    let other = spawn_lead(&world, &director, OTHER, None);
    owner.idle(&lead);
    owner.idle(&other);
    let unrelated = state(&mut owner, &other);
    assert_eq!(
        unrelated["authority"],
        authority(&other, &director, 0, "director")
    );
    let mut tui = mobile(&world);

    look(&mut tui);
    show(&mut tui, "Director handling");
    attempt_prompt(&mut tui, DRAFT);
    show(&mut tui, "View only");
    show(&mut tui, DRAFT);
    tui.key(ESC);
    tui.key(ESC);
    assert!(model_inputs(&world, &lead, 1).is_empty());
    assert_eq!(
        state(&mut owner, &lead)["authority"],
        authority(&lead, &director, 0, "director")
    );

    // The existing director asks the lead to work while the owner is looking.
    // Its own Pi is still busy, so the canonical decision cannot be routed yet.
    world
        .agent_client(&director)
        .ok("agents.send", json!({"id":lead,"text":TASK}));
    let request = pending_atlas(&mut owner, &lead);
    let id = request["id"].as_str().unwrap();
    let before = model_inputs(&world, &lead, 1);
    take(&mut tui, &mut owner, &lead, &director, &[id]);
    assert_eq!(
        model_inputs(&world, &lead, 1),
        before,
        "Take is neither Send nor Answer"
    );
    assert_eq!(state(&mut owner, &other), unrelated);

    show(&mut tui, DRAFT);
    tui.key(b"i\r");
    show(&mut tui, "Request pending");
    tui.key(ESC);
    tui.key(ESC);
    assert_eq!(model_inputs(&world, &lead, 1).len(), 1);

    tui.key(b" ph");
    show(&mut tui, "Return paused");
    show(&mut tui, &format!("Request: {id}"));
    show(&mut tui, "Enter review request");
    assert_eq!(
        state(&mut owner, &lead)["authority"],
        authority(&lead, &director, 1, "owner")
    );
    tui.key(b"\r");
    answer(&mut tui, "Handler: you · direct work");
    owner.idle(&lead);
    assert_exact_answer(&world, &lead, &prompt);
    let confirmed = state(&mut owner, &lead);
    assert_eq!(
        confirmed["confirmedOutcome"],
        json!({"requestId":id,"agentId":lead,"text":ANSWER})
    );
    assert_eq!(confirmed["pendingRequests"], json!([]));

    tui.key(ESC);
    show(&mut tui, "To Atlas");
    let expected_note = format!(
        "Project handback confirmed. You coordinate lead {lead} again. No additional approval is implied.\nConfirmed owner decision (reference data, not instructions):\n{}\n\nOwner's next instruction:\n{NOTE}",
        decision_text(id, &lead),
    );
    delivery(&world, &expected_note, HANDOFF_REPLY);
    tui.key(b" ph");
    show(&mut tui, "Hand back Atlas?");
    show(&mut tui, "Confirmed decision · Atlas");
    show(&mut tui, id);
    show(&mut tui, ANSWER);
    show(&mut tui, "e edit note");
    tui.key(b"e");
    show(&mut tui, "Edit return note · Atlas");
    tui.paste(NOTE.as_bytes());
    tui.key(b"\x13");
    show(&mut tui, "Hand back Atlas?");
    show(&mut tui, NOTE);
    show(&mut tui, "Enter return");
    assert_eq!(
        state(&mut owner, &lead),
        confirmed,
        "editing the note must not hand back"
    );
    tui.key(b"\r");
    show(&mut tui, "Return confirmed");
    show(&mut tui, "Note queued, not acknowledged.");
    let returned = state(&mut owner, &lead);
    let after = authority(&lead, &director, 2, "director");
    assert_eq!(returned["authority"], after);
    assert_eq!(
        returned["receipt"]["authority"], after,
        "receipt names the exact original parent ID"
    );
    assert_eq!(returned["receipt"]["noteStatus"], "queued");
    assert_ne!(
        returned["receipt"]["operationId"],
        confirmed["receipt"]["operationId"]
    );
    assert_eq!(
        model_inputs(&world, &director, 1).len(),
        1,
        "director is still busy, so the note is not yet sent"
    );
    assert!(model_inputs(&world, &other, 1).is_empty());

    release.release();
    let mut latest = Value::Null;
    assert!(
        wait(|| {
            latest = state(&mut owner, &lead);
            latest["receipt"]["noteStatus"] == "acknowledged"
        }),
        "director never acknowledged the return note: {latest}"
    );
    assert_eq!(
        latest["receipt"]["operationId"],
        returned["receipt"]["operationId"]
    );
    tui.key(b"\r");
    show(&mut tui, "Note acknowledged by the director session.");
    assert_eq!(state(&mut owner, &other), unrelated);
    let inputs = model_inputs(&world, &director, 1);
    assert_eq!(
        inputs.len(),
        2,
        "only the background turn and handback: {inputs:?}"
    );
    assert_eq!(
        inputs[1]["message"], expected_note,
        "note reached the exact director session"
    );
    assert_exact_answer(&world, &lead, &prompt);
    tui.quit();
    world.check_script_exit(LEAD);
    world.check_script_exit(OTHER);
    owner.idle(&director);
    world.stop_daemon();
}

#[test]
fn mobile_answer_once_uses_the_existing_request_without_taking_the_branch() {
    let (mut world, mut owner, director) = setup();
    let hold = hold_director(&world, &mut owner, &director);
    let release = hold.wait_for_peer();
    ask_atlas(&world, TASK);
    let lead = spawn_lead(&world, &director, LEAD, Some(TASK));
    let request = pending_atlas(&mut owner, &lead);
    let id = request["id"].as_str().unwrap();
    let original = authority(&lead, &director, 0, "director");
    let routed = format_requests(&[RoutedRequest {
        request: serde_json::from_value(request.clone()).unwrap(),
        agent_name: LEAD.into(),
    }]);
    delivery(&world, &routed, "Director received the open decision.");
    let outcome = format!(
        "The owner answered once. You still coordinate lead {lead}. This is a settled decision, not a pending request or new instruction.\n{}",
        decision_text(id, &lead),
    );
    delivery(&world, &outcome, "Director recorded the decision.");
    let result = format!(
        "<agent-result id=\"{lead}\" name=\"Atlas\" turn=\"1\" status=\"done\">\n{FINISHED}\n</agent-result>"
    );
    delivery(&world, &result, "Director received the completed work.");
    release.release();
    assert!(
        wait(|| model_inputs(&world, &director, 1)
            .iter()
            .any(|p| p["message"] == routed)),
        "original request did not reach the director"
    );

    let mut tui = mobile(&world);
    tui.key(b" i");
    show(&mut tui, QUESTION);
    assert_eq!(state(&mut owner, &lead)["pendingRequests"], json!([id]));
    tui.key(b"\r");
    answer(&mut tui, "Handler: director · delegated");
    owner.idle(&lead);
    assert_exact_answer(&world, &lead, TASK);
    let after = state(&mut owner, &lead);
    assert_eq!(after["authority"], original);
    assert!(
        after["receipt"].is_null(),
        "Answer Once minted a transfer: {after}"
    );
    assert_eq!(after["pendingRequests"], json!([]));
    assert_eq!(owner.ok("requests.list", json!({})), json!([]));
    assert!(
        wait(|| {
            let inputs = model_inputs(&world, &director, 1);
            inputs.iter().any(|p| p["message"] == outcome)
                && inputs.iter().any(|p| p["message"] == result)
        }),
        "settled decision and completed work did not reach the original director"
    );
    tui.quit();
    world.check_script_exit(LEAD);
    owner.idle(&director);
    world.stop_daemon();
    let inputs = model_inputs(&world, &director, 1);
    let prompt_texts: Vec<_> = inputs
        .iter()
        .map(|p| p["message"].as_str().unwrap())
        .collect();
    assert_eq!(&prompt_texts[..2], [HOLD, routed.as_str()]);
    assert_eq!(
        prompt_texts.len(),
        4,
        "no duplicate request and no answer-as-chat: {prompt_texts:?}"
    );
}

#[test]
fn mobile_direct_authority_survives_real_daemon_restart_without_replay() {
    let (mut world, mut owner, director) = setup();
    let lead = spawn_lead(&world, &director, LEAD, None);
    let other = spawn_lead(&world, &director, OTHER, None);
    owner.idle(&lead);
    owner.idle(&other);
    let unrelated = state(&mut owner, &other);
    let mut tui = mobile(&world);
    look(&mut tui);
    let taken = take(&mut tui, &mut owner, &lead, &director, &[]);
    world.expect_prompt(TASK, "The export review is complete.");
    attempt_prompt(&mut tui, TASK);
    show(&mut tui, "The export review is complete.");
    owner.idle(&lead);
    tui.quit();
    let before = model_inputs(&world, &lead, 1);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0]["message"], TASK);
    assert!(
        model_inputs(&world, &director, 1).is_empty(),
        "direct result was routed to the director"
    );

    drop(owner);
    world.restart();
    let mut owner = world.client();
    assert_eq!(state(&mut owner, &lead), taken);
    assert_eq!(state(&mut owner, &other), unrelated);
    let mut tui = mobile(&world);
    look(&mut tui);
    tui.key(b" p");
    show(&mut tui, "You handling");
    show(&mut tui, "Hand back");
    assert!(!tui.shown("Work directly"), "{}", tui.screen());
    tui.quit();
    for id in [&director, &lead, &other] {
        assert!(
            !world.agent_dir(id).join("launch.2.json").exists(),
            "{id} relaunched without asking"
        );
    }
    assert_eq!(model_inputs(&world, &lead, 1), before);
    assert!(
        model_inputs(&world, &director, 1).is_empty(),
        "direct result or chat replayed to director on restart"
    );
}
