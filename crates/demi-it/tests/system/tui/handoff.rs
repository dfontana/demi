//! A handoff is a settled lead report, not a Pi question or a chat draft.
use serde_json::{Value, json};

use super::{chat_addressed_to, desk_selected, pick_director, wait_shown};
use crate::common::{Client, WAIT, World, ensure_director, pi_text_exchange};
use crate::fresh::prompt_frames;
use crate::project_conversations::{enable_worker_witness, gate_report};
use crate::pty::{ESC, TuiPty};

const TASK: &str = "Audit the export";
const FIRST: &str = "I need the sales file.";
const REPLY: &str = "Use the March export.";
const SECOND: &str = "March is missing totals.";
const CHART: &str = "Prepare a chart";
const QUESTION: &str = "Which format?";
const CHART_REPLY: &str = "I will use PDF.";
const BLOCKED: &str = "blocked:id=demi:app=demi";
const NATIVE: &str = "blocked:id=demi:app=demi:kind=question";

// The two kinds of decision alternate during this journey. An earlier
// matching OSC frame isn't evidence of the current terminal state.
fn status_is(tui: &TuiPty, expected: &str) -> bool {
    String::from_utf8_lossy(tui.output())
        .rsplit_once("\x1b]7501;state=")
        .and_then(|(_, tail)| tail.split_once("\x1b\\"))
        .is_some_and(|(state, _)| state == expected)
}

fn held_project(world: &World, owner: &mut Client, director: &str) -> String {
    let lead = world.agent_client(director).id(
        "agents.spawn",
        json!({"role":"worker","cwd":world.path("work"),"name":"Atlas"}),
    );
    owner.idle(&lead);
    let take = owner.ok(
        "project.takeQuiet",
        json!({"directorId":director,"leadId":lead,"expectedRevision":0,
            "operationId":"01M9TH7A28JVDZ30P89K9R7501"}),
    );
    assert_eq!(take["disposition"]["status"], "applied");
    let report = format!(
        "Outcome: blocked\n{FIRST}\nThe samples have no customer names.\nWhich month should I check?"
    );
    let gate = gate_report(world, owner, &lead, 1, TASK, None, &report);
    owner.ok(
        "agents.send",
        json!({"id":lead,"text":TASK,"authority":{"leadId":lead,"revision":1}}),
    );
    gate.release();
    lead
}

fn pending(owner: &mut Client, lead: &str, turn: u32) -> Value {
    let row = owner.until(lead, "held report needs the owner", |r| {
        r["blockedHandoff"]["target"]["turn"] == turn
    });
    assert_eq!(row["openRequests"], 0);
    let handoff = &row["blockedHandoff"];
    assert_eq!(handoff["private"], true);
    assert_eq!(handoff["target"]["authority"], row["projectAuthority"]);
    handoff.clone()
}

fn director_question(world: &World, owner: &mut Client, director: &str) -> Value {
    // Pause an ordinary General exchange at a native choice before its reply.
    let mut chart = pi_text_exchange(CHART, CHART_REPLY);
    let records = chart["emit"].as_array_mut().unwrap();
    let assistant = records
        .iter()
        .position(|r| {
            r["record"]["type"] == "message_start" && r["record"]["message"]["role"] == "assistant"
        })
        .unwrap();
    let after_answer = records.split_off(assistant);
    records.push(
        json!({"record":{"type":"extension_ui_request","method":"select",
        "id":"format","title":QUESTION,"options":["SVG","PDF"]}}),
    );
    world.expect_case(
        "director",
        vec![
            chart,
            json!({"expect":{"type":"extension_ui_response","id":"format","value":"PDF"},
            "emit":after_answer}),
        ],
    );
    owner.ok("agents.send", json!({"id":director,"text":CHART}));
    owner.until(director, "native format question", |r| {
        r["openRequests"] == 1
    });
    let requests = owner.ok("requests.list", json!({}));
    assert_eq!(requests.as_array().unwrap().len(), 1);
    assert_eq!(requests[0]["agentId"], director);
    requests
}

fn pdf_selected(tui: &TuiPty) -> bool {
    tui.screen_rows()
        .iter()
        .any(|r| r.trim_start().starts_with('›') && r.contains("PDF"))
}

fn review_atlas(tui: &mut TuiPty, turn: u32, text: &str) {
    tui.wait_for("both decisions in Inbox", WAIT, |t| {
        t.shown("2 open")
            && t.shown("Atlas · Handoff")
            && t.shown("director")
            && t.shown("review")
            && status_is(t, BLOCKED)
    });
    if !desk_selected(tui, "Atlas") {
        assert!(desk_selected(tui, "director"), "{}", tui.screen());
        tui.send(b"j");
    }
    tui.wait_for("Atlas highlighted", WAIT, |t| desk_selected(t, "Atlas"));
    tui.send(b"\r");
    tui.wait_for("exact handoff and actions", WAIT, |t| {
        t.shown("Atlas")
            && t.shown(&format!("turn {turn} · private"))
            && t.shown("you · direct work")
            && t.shown("o Open lead")
            && t.shown(text)
            && t.shown("r Reply")
            && t.shown("d Dismiss")
    });
    assert!(!tui.shown("General notes") && !tui.shown("Atlas notes"));
}

#[test]
fn handoff_and_native_question_share_inbox_without_rerouting_drafts() {
    for (cols, rows) in [(120, 24), (54, 28), (40, 22)] {
        handoff_journey(cols, rows);
    }
}

fn handoff_journey(cols: u16, rows: u16) {
    let mut world = World::for_tui();
    enable_worker_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let director = ensure_director(&mut owner);
    let lead = held_project(&world, &mut owner, &director);
    let first = pending(&mut owner, &lead, 1);
    assert_eq!(owner.ok("requests.list", json!({})), json!([]));

    // A fresh TUI must show current attention without replaying the turn.
    let open = || {
        let mut tui = TuiPty::spawn(&world, rows, cols, &[]);
        tui.wait_for("status probe", WAIT, |t| {
            t.output_contains(b"\x1b]7501;?\x1b\\")
        });
        tui.send(b"\x1b]7501;?\x1b\\\x1b[?1;2c");
        tui.wait_for("owner input needed from General", WAIT, |t| {
            chat_addressed_to(t, "director")
                && status_is(t, BLOCKED)
                && !t.shown("Refreshing transcript")
        });
        tui
    };
    let mut tui = open();
    wait_shown(&mut tui, "Inbox 1");
    let native = director_question(&world, &mut owner, &director);
    wait_shown(&mut tui, "Inbox 2");
    tui.quit();
    let mut tui = open();
    wait_shown(&mut tui, "Inbox 2");
    wait_shown(&mut tui, CHART);
    assert_eq!(pending(&mut owner, &lead, 1), first);

    // Leave an unsent General draft and a selection in the native form.
    tui.send(b"iGeneral notes\x1b[27u\x1b[27u");
    wait_shown(&mut tui, "General notes");
    tui.send(b" i");
    tui.wait_for("director's question alongside the handoff", WAIT, |t| {
        t.shown("2 open") && desk_selected(t, "director") && t.shown(QUESTION)
    });
    tui.send(b"\r");
    wait_shown(&mut tui, "PDF");
    tui.send(b"j");
    tui.wait_for("second choice highlighted", WAIT, pdf_selected);
    tui.send(ESC);

    // Open lead navigates, without resolving either decision.
    review_atlas(&mut tui, 1, FIRST);
    tui.send(b"o");
    tui.wait_for("open the lead without consuming the report", WAIT, |t| {
        chat_addressed_to(t, "Atlas")
            && t.shown(FIRST)
            && !t.shown("Outcome:")
            && t.shown("Inbox 2")
            && !t.shown("General notes")
    });
    assert_eq!(pending(&mut owner, &lead, 1), first);
    tui.send(b"iAtlas notes\x1b[27u\x1b[27u");
    wait_shown(&mut tui, "Atlas notes");
    pick_director(&mut tui, b"", "director");
    tui.wait_for("return to the original General draft", WAIT, |t| {
        chat_addressed_to(t, "director")
            && t.shown(CHART)
            && t.shown("General notes")
            && !t.shown("Atlas notes")
    });

    // Pause and reopen the separate Reply. Gate the next settlement so we
    // can observe Inbox after Send and before the replacement report.
    tui.send(b" i");
    review_atlas(&mut tui, 1, FIRST);
    let report = format!("Outcome: blocked\n{SECOND}");
    let gate = gate_report(&world, &mut owner, &lead, 2, REPLY, None, &report);
    tui.send(b"r");
    wait_shown(&mut tui, "new message to this lead");
    tui.send(REPLY.as_bytes());
    wait_shown(&mut tui, REPLY);
    assert!(tui.shown("Atlas") && !tui.shown("General notes") && !tui.shown("Atlas notes"));
    tui.send(&[ESC, ESC].concat());
    wait_shown(&mut tui, "Unsent reply");
    assert_eq!(prompt_frames(&world, &lead, 1).len(), 1);
    tui.send(b"r");
    tui.wait_for("resume the exact handoff draft", WAIT, |t| {
        t.shown("new message to this lead") && t.shown(REPLY)
    });
    tui.send(b"\r");
    tui.wait_for(
        "only the director's question while Atlas works",
        WAIT,
        |t| {
            t.shown("1 open")
                && t.shown(QUESTION)
                && status_is(t, NATIVE)
                && t.shown("Reply sent · Atlas · turn 1")
        },
    );
    assert_eq!(owner.ok("requests.list", json!({})), native);
    gate.release();
    let second = pending(&mut owner, &lead, 2);
    assert_ne!(
        second["target"]["deliveryId"],
        first["target"]["deliveryId"]
    );
    review_atlas(&mut tui, 2, SECOND);
    assert!(!tui.shown(FIRST));
    tui.send(b"o");
    tui.wait_for("lead draft survives the separate Reply", WAIT, |t| {
        chat_addressed_to(t, "Atlas")
            && t.shown("Atlas notes")
            && t.shown(REPLY)
            && t.shown(SECOND)
            && !t.shown("Outcome:")
    });

    // Cancel once, then dismiss this turn without another prompt or Take.
    tui.send(b" i");
    review_atlas(&mut tui, 2, SECOND);
    tui.send(b"d");
    wait_shown(&mut tui, "Dismiss this turn from Inbox?");
    assert!(tui.shown("Atlas") && tui.shown("No message. No change of handler."));
    tui.send(ESC);
    wait_shown(&mut tui, "r Reply");
    assert_eq!(pending(&mut owner, &lead, 2), second);
    tui.send(b"d");
    wait_shown(&mut tui, "Dismiss this turn from Inbox?");
    tui.send(b"\r");
    tui.wait_for("only the native question after dismissal", WAIT, |t| {
        t.shown("1 open")
            && t.shown(QUESTION)
            && !t.shown(SECOND)
            && status_is(t, NATIVE)
            && t.shown("Handoff dismissed · Atlas · turn 2")
    });
    assert_eq!(owner.ok("requests.list", json!({})), native);
    let row = owner.row(&lead);
    assert!(row["blockedHandoff"].is_null());
    assert_eq!(row["projectAuthority"], first["target"]["authority"]);
    assert_eq!(row["lastSettledTurn"]["turn"], 2);
    assert_eq!(row["lastSettledTurn"]["reportOutcome"], "blocked");
    assert!(!tui.output_contains(b"\x1b]7501;state=done"));

    // Accept the selection made before both handoffs. Esc from the receipt
    // returns to Atlas, not the director who asked.
    tui.send(b"\r");
    tui.wait_for("native choices remain actionable", WAIT, |t| {
        t.shown(QUESTION) && t.shown("Director · General") && t.shown("SVG") && pdf_selected(t)
    });
    tui.send(b"\x1b[13;1:3u\x1b[13;1:1u");
    wait_shown(&mut tui, "Answer accepted");
    owner.idle(&director);
    assert_eq!(owner.ok("requests.list", json!({})), json!([]));
    tui.send(ESC);
    tui.wait_for("return to the lead with no Inbox badge", WAIT, |t| {
        chat_addressed_to(t, "Atlas") && t.shown("Atlas notes") && !t.shown("Inbox")
    });
    pick_director(&mut tui, b"", "director");
    tui.wait_for("original General draft after both decisions", WAIT, |t| {
        chat_addressed_to(t, "director")
            && t.shown("General notes")
            && t.shown(CHART_REPLY)
            && !t.shown("Inbox")
            && status_is(t, "clear:id=demi")
    });
    tui.quit();
    let prompts = prompt_frames(&world, &lead, 1);
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[0]["message"], TASK);
    assert_eq!(prompts[1]["message"], REPLY);
    assert_eq!(prompt_frames(&world, &director, 1).len(), 1);
}
