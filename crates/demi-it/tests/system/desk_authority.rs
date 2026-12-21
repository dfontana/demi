//! Owner authority journeys over the shipping TUI and daemon. The PTY sees
//! normal app frames; the independent client only seeds work and reads back
//! daemon evidence. A strict, offline scripted Pi checks the native inputs.

use std::fs;

use demi_protocol::envelope::{escape, format_agent_message, format_requests};
use demi_protocol::ids::AgentId;
use demi_protocol::interaction::RoutedRequest;
use serde_json::{Value, json};

use crate::common::{Client, PiGate, WAIT, World, ensure_director, pi_text_exchange, wait};
use crate::pty::{ESC, ScriptedPeer, TuiPty};

#[path = "desk_authority/live_handback.rs"]
mod live_handback;
#[path = "desk_authority/waiting_lead.rs"]
mod waiting_lead;

const LEAD: &str = "Atlas";
const OTHER: &str = "Beacon";
const TASK: &str = "Review the Atlas export";
const QUESTION: &str = "Keep both export headers?";
const NATIVE: &str = "atlas-q17";
const ANSWER: &str = "Keep both headers";
const FINISHED: &str = "Compatibility check complete.";
const DRAFT: &str = "Private draft for Atlas only.";
const HOLD: &str = "Hold the director turn for the review";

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

fn selected_desk_row(tui: &TuiPty) -> Option<String> {
    tui.screen_rows()
        .into_iter()
        .find(|row| row.starts_with('›'))
}

#[test]
fn desk_triangle_toggles_only_the_painted_branch_and_preserves_the_chat() {
    use unicode_width::UnicodeWidthStr;

    const WORKER: &str = "Export worker";
    const NESTED: &str = "Schema worker";
    const PLANNING: &str = "Cedar planning";
    const GENERAL_DRAFT: &str = "Keep this draft in General";

    let (world, mut owner, director) = setup();
    let lead = spawn_lead(&world, &director, LEAD, None);
    owner.idle(&lead);
    let worker = spawn_lead(&world, &lead, WORKER, None);
    owner.idle(&worker);
    let nested = spawn_lead(&world, &worker, NESTED, None);
    owner.idle(&nested);
    world.expect_prompt(PLANNING, "Planning ready.");
    let planning = owner.ok(
        "project.create",
        json!({"directorId":director,"operationId":"01M9TH7A28JVDZ30P89K9R0001","text":PLANNING}),
    );
    let planning_id = planning["leadId"].as_str().unwrap();
    owner.idle(planning_id);
    let repo = world.init_repo("cedar", "seed.txt", "fixture base\n", true);
    let task = "Prepare Cedar implementation";
    let reply = "Implementation ready.";
    let settlement = world.pi_gate(reply);
    let mut exchange = pi_text_exchange(task, reply);
    exchange["emit"]
        .as_array_mut()
        .unwrap()
        .insert(3, json!({"wait":settlement.path()}));
    world.expect_case("worker", vec![exchange]);
    let implementer = world.agent_client(planning_id).id(
        "agents.spawn",
        json!({"role":"worker","cwd":repo,"task":task,"workspace":{"kind":"isolated","base":"main"}}),
    );
    let implementation_row = owner.row(&implementer);
    let implementation = implementation_row["name"].as_str().unwrap();
    let mut result = pi_text_exchange(
        &format!(
            "<agent-result id=\"{implementer}\" name=\"{implementation}\" turn=\"1\" status=\"done\">\n{reply}\n</agent-result>"
        ),
        "Implementation noted.",
    );
    result["expect"]["streamingBehavior"] = json!("followUp");
    world.expect_case("worker", vec![result]);
    settlement.release();
    owner.idle(&implementer);
    assert!(wait(|| {
        owner.ok("agents.result", json!({"id":planning_id}))["text"] == "Implementation noted."
    }));

    let arrow = |tui: &TuiPty, marker: char, lead: &str| {
        let pattern = format!("{marker} {lead} ");
        tui.screen_rows()
            .iter()
            .enumerate()
            .find_map(|(row, line)| {
                line.find(&pattern)
                    .map(|i| (line[..i].width() + 1, row + 1))
            })
    };
    let mouse = |code, x, y, suffix| format!("\x1b[<{code};{x};{y}{suffix}");
    let click = |tui: &mut TuiPty, x, y| {
        tui.send(format!("{}{}", mouse(0, x, y, 'M'), mouse(0, x, y, 'm')).as_bytes());
    };
    let selected =
        |tui: &TuiPty, label: &str| selected_desk_row(tui).is_some_and(|row| row.contains(label));

    for (columns, rows) in [(120, 24), (54, 28), (40, 22)] {
        let mut tui = TuiPty::spawn(&world, rows, columns, &[("TERM", "xterm-256color")]);
        show(&mut tui, "To director");
        tui.key(b"i");
        tui.paste(GENERAL_DRAFT.as_bytes());
        show(&mut tui, GENERAL_DRAFT);
        tui.key(ESC);
        tui.key(b" w");
        tui.wait_for("both collapsed projects on the Desk", WAIT, |t| {
            selected(t, "General")
                && arrow(t, '▸', LEAD).is_some()
                && arrow(t, '▸', PLANNING).is_some()
        });
        let (x, y) = arrow(&tui, '▸', LEAD).unwrap();
        click(&mut tui, x + 2, y);
        tui.wait_for("an unselected row body highlights the lead", WAIT, |t| {
            selected(t, LEAD) && !t.shown("/ Overview")
        });
        let expanded =
            |t: &TuiPty| arrow(t, '▾', LEAD).is_some() && t.shown(WORKER) && t.shown(NESTED);
        let collapsed =
            |t: &TuiPty| arrow(t, '▸', LEAD).is_some() && !t.shown(WORKER) && !t.shown(NESTED);
        for (right, left) in [
            (b"\x1b[C".as_slice(), b"\x1b[D".as_slice()),
            (b"\x1b[1;1:2C".as_slice(), b"\x1b[1;1:2D".as_slice()),
        ] {
            tui.send(right);
            tui.wait_for("Right opens the full nested branch", WAIT, expanded);
            tui.send(left);
            tui.wait_for("Left closes the full nested branch", WAIT, collapsed);
        }

        let (x, y) = arrow(&tui, '▸', LEAD).unwrap();
        tui.key(
            format!(
                "{}{}{}",
                mouse(0, x, y, 'M'),
                mouse(32, x + 1, y, 'M'),
                mouse(0, x, y, 'm')
            )
            .as_bytes(),
        );
        assert!(collapsed(&tui) && selected(&tui, LEAD));
        click(&mut tui, x, y);
        tui.wait_for(
            "the highlighted Atlas triangle opens its branch",
            WAIT,
            |t| selected(t, LEAD) && expanded(t),
        );
        let (x, y) = arrow(&tui, '▾', LEAD).unwrap();
        click(&mut tui, x, y);
        tui.wait_for(
            "the highlighted Atlas triangle closes its branch",
            WAIT,
            |t| selected(t, LEAD) && collapsed(t),
        );

        let (x, y) = arrow(&tui, '▸', LEAD).unwrap();
        tui.send(mouse(0, x, y, 'M').as_bytes());
        tui.send(mouse(65, x, y, 'M').as_bytes());
        tui.wait_for("wheel changes the highlight during the press", WAIT, |t| {
            selected(t, PLANNING)
        });
        tui.key(mouse(0, x, y, 'm').as_bytes());
        assert!(collapsed(&tui) && selected(&tui, PLANNING));

        // Leave the lightweight row highlighted while clicking Atlas's arrow.
        let (x, y) = arrow(&tui, '▸', LEAD).unwrap();
        click(&mut tui, x, y);
        tui.wait_for(
            "the regular disclosure opens only Atlas's branch",
            WAIT,
            |t| {
                t.shown("Project desk")
                    && selected(t, PLANNING)
                    && expanded(t)
                    && !t.shown(implementation)
            },
        );
        let (x, y) = arrow(&tui, '▾', LEAD).unwrap();
        click(&mut tui, x, y);
        tui.wait_for("the regular disclosure closes Atlas's branch", WAIT, |t| {
            selected(t, PLANNING) && collapsed(t)
        });
        let (x, y) = arrow(&tui, '▸', PLANNING).unwrap();
        click(&mut tui, x, y);
        tui.wait_for(
            "the highlighted lightweight lead expands without opening Overview",
            WAIT,
            |t| {
                selected(t, PLANNING)
                    && arrow(t, '▾', PLANNING).is_some()
                    && t.shown(implementation)
                    && collapsed(t)
            },
        );
        let (x, y) = arrow(&tui, '▾', PLANNING).unwrap();
        click(&mut tui, x, y);
        tui.wait_for("the lightweight lead collapses", WAIT, |t| {
            selected(t, PLANNING) && arrow(t, '▸', PLANNING).is_some() && !t.shown(implementation)
        });
        click(&mut tui, x + 2, y);
        show(&mut tui, "Cedar planning / Overview");
        tui.key(ESC);
        show(&mut tui, "Project desk");
        tui.key(ESC);
        tui.wait_for("back in the same General chat and draft", WAIT, |t| {
            !t.shown("Project desk") && t.shown("To director") && t.shown(GENERAL_DRAFT)
        });
    }
    assert!(model_inputs(&world, &director, 1).is_empty());
}

fn normalized_screen(tui: &TuiPty) -> String {
    tui.screen_rows()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn paint_toggle_target(tui: &mut TuiPty, action: &str, project: &str) {
    tui.key(b" ");
    tui.wait_for("painted explicit leader prefix", WAIT, |t| {
        t.shown("Space · Leader")
    });
    tui.key(b"p");
    tui.wait_for("painted project toggle target", WAIT, |t| {
        t.shown(&format!("h  {action}"))
            && t.screen_rows()
                .iter()
                .any(|row| row.contains("Space p · Project") && row.contains(project))
    });
    assert!(
        !tui.shown(&format!("Project · {project}")) && !tui.shown("ID · "),
        "redundant detail rows are visible:\n{}",
        tui.screen()
    );
    assert!(
        !tui.shown("Return with note")
            && !tui.shown("Return and share decision?")
            && !tui.shown("Enter return")
            && !tui.shown("p r"),
        "obsolete note-return controls are visible:\n{}",
        tui.screen()
    );
}

fn toggle_project(tui: &mut TuiPty, action: &str, project: &str) {
    paint_toggle_target(tui, action, project);
    // Wait for the action and the existing Project heading before sending h.
    tui.key(b"h");
}

fn live_handback_project(tui: &mut TuiPty, project: &str) {
    paint_toggle_target(tui, "Hand back", project);
    tui.wait_for("painted live handback consequence", WAIT, |t| {
        let rows = normalized_screen(t);
        rows.contains("Hand back")
            && rows.contains("director reuses this context")
            && rows.contains("Private replies and open decisions stay with you.")
    });
    // The complete consequence is painted before the one-chord toggle.
    tui.key(b"h");
}

fn live_toggle_project(tui: &mut TuiPty, action: &str, project: &str) {
    if action == "Hand back" {
        live_handback_project(tui, project);
    } else {
        toggle_project(tui, action, project);
    }
}

fn mobile(world: &World) -> TuiPty {
    let mut tui = TuiPty::spawn(world, 28, 54, &[("TERM", "xterm-256color")]);
    show(&mut tui, "To director");
    tui
}

fn open_overview(tui: &mut TuiPty) {
    tui.key(b" w");
    tui.wait_for("Project desk opens", WAIT, |t| t.shown("Project desk"));
    for _ in 0..4 {
        if selected_desk_row(tui).is_some_and(|row| row.contains(LEAD)) {
            break;
        }
        let previous = selected_desk_row(tui);
        tui.key(b"j");
        tui.wait_for("Desk selection advances", WAIT, |t| {
            selected_desk_row(t) != previous
        });
    }
    tui.wait_for("Atlas selected in the Desk", WAIT, |t| {
        selected_desk_row(t).is_some_and(|row| row.contains(LEAD))
    });
    tui.key(b"\r");
    show(tui, "Atlas / Overview");
}

fn look(tui: &mut TuiPty) {
    open_overview(tui);
    tui.key(b" pl");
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
    tui.wait_for(
        "current authority and pending request are painted",
        WAIT,
        |t| t.shown("To Atlas") && (pending.is_empty() || t.shown("Enter request")),
    );
    toggle_project(tui, "Take over", LEAD);
    if pending.is_empty() {
        tui.wait_for("clean takeover applies from one toggle", WAIT, |t| {
            t.shown("Took over Atlas.")
        });
        assert!(
            !tui.shown("Take over this project?") && !tui.shown("Enter take over"),
            "a clean takeover unexpectedly required another confirmation:\n{}",
            tui.screen()
        );
    } else {
        assert_eq!(pending.len(), 1, "journey expects one exact open request");
        show(tui, "Take over this project?");
        show(tui, "Reviewed request:");
        show(tui, pending[0]);
        show(tui, "No answer or prompt will be sent.");
        show(tui, "Enter take over");
        let before = state(owner, lead);
        assert_eq!(
            before["authority"],
            authority(lead, director, 0, "director")
        );
        assert_eq!(before["pendingRequests"], json!(pending));
        tui.key(b"\r");
        show(tui, "Took over Atlas.");
    }
    let taken = state(owner, lead);
    let current = authority(lead, director, 1, "owner");
    assert_eq!(taken["authority"], current);
    assert_eq!(taken["pendingRequests"], json!(pending));
    assert_eq!(taken["receipt"]["authority"], current);
    assert_eq!(taken["receipt"]["disposition"], json!({"status":"applied"}));
    assert_eq!(taken["receipt"]["noteStatus"], Value::Null);
    assert!(taken["receipt"]["operationId"].is_string());
    tui.wait_for("fresh owner-handled chat after take", WAIT, |t| {
        t.shown("To Atlas")
            && t.shown("You handling")
            && t.shown("Space p h Hand back")
            && (pending.is_empty() || t.shown("Enter request"))
    });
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
fn mobile_project_toggle_reviews_pending_work_and_hands_back_without_extra_disclosure() {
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
    show(&mut tui, "Shared reply");
    tui.key(b"i");
    tui.paste(DRAFT.as_bytes());
    show(&mut tui, DRAFT);
    tui.key(ESC);
    tui.key(ESC);
    show(&mut tui, "To Atlas");
    show(&mut tui, DRAFT);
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
    let taken = take(&mut tui, &mut owner, &lead, &director, &[id]);
    assert_eq!(
        model_inputs(&world, &lead, 1),
        before,
        "Take is neither Send nor Answer"
    );
    assert_eq!(state(&mut owner, &other), unrelated);

    // The draft from the canceled Send review survives Take. A live handback
    // is one chord only after both consequences are painted; Esc cancels it.
    show(&mut tui, DRAFT);
    paint_toggle_target(&mut tui, "Hand back", LEAD);
    tui.wait_for("painted handback consequence before cancel", WAIT, |t| {
        let rows = normalized_screen(t);
        rows.contains("director reuses this context")
            && rows.contains("Private replies and open decisions stay with you.")
    });
    tui.key(ESC);
    show(&mut tui, "To Atlas");
    show(&mut tui, DRAFT);
    let canceled = state(&mut owner, &lead);
    assert_eq!(
        canceled["authority"],
        authority(&lead, &director, 1, "owner")
    );
    assert_eq!(canceled["pendingRequests"], json!([id]));

    live_handback_project(&mut tui, LEAD);
    show(&mut tui, "Handed back Atlas.");
    show(&mut tui, "To Atlas");
    show(&mut tui, DRAFT);
    let handed_back = state(&mut owner, &lead);
    let director_authority = authority(&lead, &director, 2, "director");
    assert_eq!(handed_back["authority"], director_authority);
    assert_eq!(handed_back["receipt"]["authority"], director_authority);
    assert_eq!(
        handed_back["receipt"]["disposition"],
        json!({"status":"applied"})
    );
    assert_eq!(handed_back["receipt"]["noteStatus"], Value::Null);
    assert_ne!(
        handed_back["receipt"]["operationId"],
        taken["receipt"]["operationId"]
    );
    assert_eq!(handed_back["pendingRequests"], json!([id]));
    assert_eq!(
        owner.ok("requests.list", json!({"agentId":lead}))[0]["id"],
        id
    );
    assert_eq!(
        model_inputs(&world, &lead, 1),
        before,
        "Hand back is coordination, not a prompt or an answer"
    );

    // The open native decision remains available to the owner in Inbox after
    // handback; answering it once is not a shared chat message.
    tui.key(ESC);
    show(&mut tui, "To Atlas");
    show(&mut tui, DRAFT);
    tui.key(b" i");
    show(&mut tui, QUESTION);
    tui.key(b"\r");
    answer(&mut tui, "Handler: director · delegated");
    owner.idle(&lead);
    assert_exact_answer(&world, &lead, &prompt);
    let confirmed = state(&mut owner, &lead);
    assert!(
        confirmed["confirmedOutcome"].is_null(),
        "Answer Once is not a handback note while Director handles the project: {confirmed}"
    );
    assert_eq!(confirmed["pendingRequests"], json!([]));
    assert_eq!(
        owner.ok("requests.list", json!({"agentId":lead})),
        json!([])
    );
    let answer_inputs = model_inputs(&world, &lead, 1);
    assert_eq!(answer_inputs.len(), before.len() + 1);
    assert_eq!(
        answer_inputs.last().unwrap()["type"],
        "extension_ui_response"
    );
    assert_eq!(answer_inputs.last().unwrap()["id"], NATIVE);
    assert_eq!(answer_inputs.last().unwrap()["value"], ANSWER);
    let owner_result = owner.ok("agents.result", json!({"id":lead}));
    assert_eq!(owner_result["text"], FINISHED);
    let director_result = world
        .agent_client(&director)
        .ok("agents.result", json!({"id":lead}));
    assert!(
        director_result.is_null(),
        "the private settled result is not visible to Director: {director_result}"
    );

    assert!(
        confirmed.get("queuedNoticeIds").is_none(),
        "empty queued notices are omitted after private Answer Once: {confirmed}"
    );

    tui.key(ESC);
    show(&mut tui, "To Atlas");
    show(&mut tui, DRAFT);
    let settled_handback = state(&mut owner, &lead);
    assert_eq!(settled_handback["authority"], director_authority);
    assert_eq!(settled_handback["receipt"]["authority"], director_authority);
    assert_eq!(
        settled_handback["receipt"]["disposition"],
        json!({"status":"applied"})
    );
    assert_eq!(settled_handback["receipt"]["noteStatus"], Value::Null);
    assert_eq!(
        settled_handback["receipt"]["operationId"],
        handed_back["receipt"]["operationId"]
    );
    assert_eq!(settled_handback["pendingRequests"], json!([]));
    assert_eq!(model_inputs(&world, &lead, 1), answer_inputs);
    let director_before_relay = model_inputs(&world, &director, 1);
    assert_eq!(director_before_relay.len(), 1);
    assert_eq!(director_before_relay[0]["message"], HOLD);
    assert!(model_inputs(&world, &other, 1).is_empty());

    // Answer Once belongs to the owner-held native request. The live handback
    // sent no note to the busy director; finishing its held turn adds no prompt.
    release.release();
    owner.idle(&director);
    let director_inputs = model_inputs(&world, &director, 1);
    assert_eq!(director_inputs, director_before_relay);
    assert_eq!(director_inputs.len(), 1);
    assert_eq!(
        state(&mut owner, &lead),
        settled_handback,
        "finishing the held director turn does not repeat handback"
    );
    assert_eq!(
        model_inputs(&world, &director, 1),
        director_inputs,
        "the live toggle adds no note, answer or result delivery"
    );
    assert!(model_inputs(&world, &other, 1).is_empty());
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
fn mobile_project_handler_toggle_round_trips_same_descendant_chat_without_chat_effects() {
    let (mut world, mut owner, director) = setup();
    let lead = spawn_lead(&world, &director, LEAD, None);
    let child = world.agent_client(&lead).id(
        "agents.spawn",
        json!({"role":"worker", "cwd":world.path("work"), "name":OTHER}),
    );
    assert_eq!(world.row(OTHER)["parentId"], lead);
    owner.idle(&lead);
    owner.idle(&child);

    let initial = state(&mut owner, &lead);
    let initial_authority = initial["authority"].clone();
    let initial_handler = initial_authority["handler"]
        .as_str()
        .expect("fixture has a project handler");
    let (first_action, first_notice, middle_handler, second_action, second_notice) =
        match initial_handler {
            "director" => (
                "Take over",
                "Took over Atlas.",
                "owner",
                "Hand back",
                "Handed back Atlas.",
            ),
            "owner" => (
                "Hand back",
                "Handed back Atlas.",
                "director",
                "Take over",
                "Took over Atlas.",
            ),
            other => panic!("unexpected initial handler: {other}"),
        };
    let initial_revision = initial_authority["revision"].as_u64().unwrap();
    let mut tui = mobile(&world);
    look(&mut tui);

    // Focus the descendant chat before toggling; both directions must retain
    // this exact lead scope rather than substituting the selected child.
    tui.key(&[ESC, ESC, b" w"].concat());
    tui.wait_for("collapsed lead in Desk", WAIT, |t| {
        t.shown("Project desk") && t.shown("› ▸ Atlas") && !t.shown("Beacon")
    });
    tui.key(b"\x1b[C");
    tui.wait_for("expanded lead shows descendant", WAIT, |t| {
        t.shown("› ▾ Atlas") && t.shown("└ Beacon")
    });
    tui.key(b"j");
    tui.key(b"\r");
    show(&mut tui, "To Beacon");
    // Return the composer to its Normal boundary so Space p is a chord, not
    // literal composer input; the transcript stays on the same child chat.
    tui.key(ESC);
    show(&mut tui, "To Beacon");

    live_toggle_project(&mut tui, first_action, LEAD);
    tui.wait_for(
        "first dynamic toggle applies in the same descendant chat",
        WAIT,
        |t| t.shown(first_notice) && t.shown("To Beacon"),
    );
    assert!(
        !tui.shown("Take over this project?") && !tui.shown("Enter take over"),
        "a clean toggle unexpectedly required a second confirmation:\n{}",
        tui.screen()
    );
    let first = state(&mut owner, &lead);
    let middle_authority = authority(&lead, &director, initial_revision + 1, middle_handler);
    assert_eq!(first["authority"], middle_authority);
    assert_eq!(first["receipt"]["authority"], middle_authority);
    assert_eq!(first["receipt"]["disposition"], json!({"status":"applied"}));
    assert_eq!(first["receipt"]["noteStatus"], Value::Null);
    assert_eq!(first["pendingRequests"], json!([]));
    let (middle_handler_label, middle_toggle_hint) = if middle_handler == "owner" {
        ("You handling", "Space p h Hand back")
    } else {
        ("Director handling", "Space p h Take over")
    };
    tui.wait_for("fresh descendant authority and toggle hint", WAIT, |t| {
        t.shown("To Beacon") && t.shown(middle_handler_label) && t.shown(middle_toggle_hint)
    });

    live_toggle_project(&mut tui, second_action, LEAD);
    tui.wait_for(
        "opposite toggle applies in the same descendant chat",
        WAIT,
        |t| t.shown(second_notice) && t.shown("To Beacon"),
    );
    let returned = state(&mut owner, &lead);
    let expected_final = json!({
        "leadId":lead,
        "directorId":director,
        "revision":initial_revision + 2,
        "handler":initial_handler
    });
    assert_eq!(returned["authority"], expected_final);
    assert_eq!(returned["receipt"]["authority"], expected_final);
    assert_eq!(
        returned["receipt"]["disposition"],
        json!({"status":"applied"})
    );
    assert_eq!(returned["receipt"]["noteStatus"], Value::Null);
    assert_ne!(
        returned["receipt"]["operationId"],
        first["receipt"]["operationId"]
    );
    assert_eq!(returned["pendingRequests"], json!([]));
    assert_eq!(
        state(&mut owner, &lead),
        returned,
        "readback is not a retry"
    );

    for (id, name) in [(&lead, LEAD), (&child, OTHER), (&director, "director")] {
        assert!(
            model_inputs(&world, id, 1).is_empty(),
            "handler toggle wrote a prompt to {name}"
        );
    }
    tui.quit();
    world.check_script_exit(LEAD);
    world.check_script_exit(OTHER);
    owner.idle(&director);
    world.stop_daemon();
}

#[test]
fn overview_checks_and_changes_the_exact_handler_only_through_project_commands() {
    for (rows, cols) in [(22, 40), (24, 120)] {
        let (mut world, mut owner, director) = setup();
        let lead = spawn_lead(&world, &director, LEAD, None);
        owner.idle(&lead);
        let mut tui = TuiPty::spawn(&world, rows, cols, &[]);
        show(&mut tui, "To director");
        open_overview(&mut tui);
        tui.key(b"ch"); // Neither status nor takeover is a bare key here.
        assert!(tui.shown("Atlas / Overview") && !tui.shown("Current on read"));
        assert_eq!(
            state(&mut owner, &lead)["authority"],
            authority(&lead, &director, 0, "director")
        );

        tui.key(b" p");
        show(&mut tui, "c  Handler status");
        tui.key(b"c");
        show(&mut tui, "Transfer details");
        show(&mut tui, "Current on read: Director · revision 0.");
        tui.key(ESC);
        show(&mut tui, "Atlas / Overview");
        toggle_project(&mut tui, "Take over", LEAD);
        tui.wait_for("owner-handler fact without a shortcut footer", WAIT, |t| {
            t.shown("Atlas / Overview")
                && t.shown("Project · You handling")
                && !t.shown("Space p h")
        });
        assert!(tui.quit().success());
        // A fresh terminal also observes the persisted owner handler. Do
        // not open the inverse chord across the first TUI's receipt refresh.
        let mut tui = TuiPty::spawn(&world, rows, cols, &[]);
        show(&mut tui, "To director");
        open_overview(&mut tui);
        show(&mut tui, "Project · You handling");
        live_handback_project(&mut tui, LEAD);
        tui.wait_for("Overview returns to director handling", WAIT, |t| {
            t.shown("Atlas / Overview") && t.shown("Project · director handling")
        });
        assert_eq!(
            state(&mut owner, &lead)["authority"],
            authority(&lead, &director, 2, "director")
        );
        assert!(model_inputs(&world, &lead, 1).is_empty());
        assert!(model_inputs(&world, &director, 1).is_empty());
        assert!(tui.quit().success());
        world.stop_daemon();
    }
}

#[test]
fn mobile_project_toggle_rejects_a_stale_painted_direction() {
    const RACING_OPERATION: &str = "01M9TH7A28JVDZ30P89K9R0999";

    let (mut world, mut owner, director) = setup();
    let lead = spawn_lead(&world, &director, LEAD, None);
    owner.idle(&lead);
    let mut tui = mobile(&world);
    look(&mut tui);

    paint_toggle_target(&mut tui, "Take over", LEAD);
    // A separate authorized owner takes this exact lead after Space p paints.
    // Its h suffix must not be reinterpreted as a handback.
    let raced = owner.ok(
        "project.takeQuiet",
        json!({
            "leadId":lead,
            "directorId":director,
            "expectedRevision":0,
            "operationId":RACING_OPERATION,
            "expectedOpenRequestId":null
        }),
    );
    let current = authority(&lead, &director, 1, "owner");
    assert_eq!(raced["disposition"]["status"], "applied");
    assert_eq!(raced["authority"], current);
    assert_eq!(raced["noteStatus"], Value::Null);

    tui.key(b"h");
    tui.wait_for(
        "live owner handler after stale painted direction",
        WAIT,
        |t| t.shown("You handling") && t.shown("Space p h Hand back"),
    );
    assert!(!tui.shown("Took over Atlas."), "{}", tui.screen());
    assert!(!tui.shown("Handed back Atlas."), "{}", tui.screen());
    let after = state(&mut owner, &lead);
    assert_eq!(after["authority"], current);
    assert_eq!(after["receipt"]["authority"], current);
    assert_eq!(after["receipt"]["operationId"], RACING_OPERATION);
    assert!(model_inputs(&world, &lead, 1).is_empty());
    assert!(model_inputs(&world, &director, 1).is_empty());

    tui.quit();
    world.check_script_exit(LEAD);
    owner.idle(&director);
    world.stop_daemon();
}

#[test]
fn mobile_project_toggle_checks_exact_operation_after_lost_reply_without_retry() {
    let world = World::socket_only();
    let peer = ScriptedPeer::start(&world, "quiet-handback-lost-reply");
    let mut tui = TuiPty::spawn(&world, 28, 54, &[]);
    show(&mut tui, "To w1");
    look(&mut tui);

    toggle_project(&mut tui, "Hand back", LEAD);
    assert!(wait(|| peer.call_count("project.handbackQuiet") == 1));
    show(&mut tui, "Check: project transfer Atlas");
    show(&mut tui, "Check project authority");
    tui.key(ESC);
    tui.wait_for(
        "exact transfer check available from the live chat",
        WAIT,
        |t| t.shown("To Atlas") && t.shown("Check transfer"),
    );

    tui.key(b" ");
    tui.wait_for("painted Project leader prefix for exact check", WAIT, |t| {
        t.shown("Space · Leader")
    });
    tui.key(b"p");
    tui.wait_for("painted exact transfer check", WAIT, |t| {
        t.shown("c  Check transfer") && t.shown("Atlas · Check transfer")
    });
    tui.key(b"c");
    show(&mut tui, "Current on read: Director · revision 2.");
    show(&mut tui, "Recorded operation:");
    show(&mut tui, "Applied · Director · rev 2");
    show(&mut tui, "A read never repeats a transfer.");

    let quiet = peer.params_for("project.handbackQuiet");
    assert_eq!(
        quiet.len(),
        1,
        "lost reply must not replay the transfer: {quiet:?}"
    );
    let operation_id = quiet[0]["operationId"]
        .as_str()
        .expect("quiet operation ID")
        .to_owned();
    assert_eq!(
        quiet,
        [json!({
            "leadId":"w2",
            "directorId":"w1",
            "expectedRevision":1,
            "operationId":operation_id
        })]
    );
    let checks: Vec<_> = peer
        .params_for("project.authority")
        .into_iter()
        .filter(|params| params["operationId"] == operation_id)
        .collect();
    assert_eq!(
        checks,
        [json!({"leadId":"w2","operationId":operation_id})],
        "Check transfer must read the exact operation once"
    );
    assert_eq!(peer.call_count("project.handbackQuiet"), 1);
    assert!(
        peer.sent().is_empty(),
        "quiet toggle must not send a prompt"
    );
    tui.quit();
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
    paint_toggle_target(&mut tui, "Hand back", LEAD);
    show(&mut tui, "You handling");
    assert!(!tui.shown("h  Take over"), "{}", tui.screen());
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
