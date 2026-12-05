//! Owner project conversations through the real CLI, daemon and PTY TUI. Each
//! Pi request/response is scripted; the fake never opens a provider session.

use serde_json::{Value, json};

mod common;
#[path = "common/pty.rs"]
#[allow(
    dead_code,
    reason = "this suite uses only the project conversation PTY subset"
)]
mod pty;

use common::{BIN, Client, PiGate, WAIT, World, ensure_director, pi_text_exchange, wait};
use pty::{ESC, TuiPty};

const LEAD: &str = "Atlas";
const OTHER: &str = "Beacon";
const PICKER: &str = "Projects · director";
const OPEN_PROJECTS: &[u8] = b" w";
const READ: &str = "New · r read";
const READER: &str = "New project reply";

fn spawn_lead(world: &World, root: &str, name: &str) -> String {
    let lead = world.agent_client(root).id(
        "agents.spawn",
        json!({"role":"worker", "cwd":world.path("work"), "name":name}),
    );
    world.idle(name);
    lead
}

fn open_tui(world: &World) -> TuiPty {
    let mut tui = TuiPty::spawn(world, 28, 110, &[("TERM", "xterm-256color")]);
    show(&mut tui, "to director ·");
    tui
}

fn show(tui: &mut TuiPty, text: &str) {
    tui.wait_for(text, WAIT, |t| t.shown(text));
}

fn expand(tui: &mut TuiPty, needle: &str) {
    let (row, col) = tui
        .screen_rows()
        .iter()
        .enumerate()
        .find_map(|(y, row)| {
            row.find(needle)
                .map(|byte| (y + 1, row[..byte].chars().count() + 1))
        })
        .expect("row shown before expansion");
    tui.key(format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").as_bytes());
}

fn message(client: &mut Client, id: &str, kind: &str, text: &str) -> Option<Value> {
    client.transcript(id)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| &entry["update"])
        .find(|update| update["sessionUpdate"] == kind && update["content"]["text"] == text)
        .cloned()
}

fn await_message(client: &mut Client, id: &str, kind: &str, text: &str) -> Value {
    let mut found = None;
    assert!(
        wait(|| {
            found = message(client, id, kind, text);
            found.is_some()
        }),
        "{id} never recorded {kind}: {text:?}"
    );
    found.unwrap()
}

fn settled_reply(owner: &mut Client, root: &str, summary: &str) -> Value {
    await_message(owner, root, "agent_message_chunk", summary);
    owner.idle(root);
    // Attribution can patch the already-streamed row at native settlement.
    message(owner, root, "agent_message_chunk", summary).expect("settled director reply")
}

fn new_leads(owner: &mut Client, root: &str) -> Value {
    owner.ok("project.newLeadReplies", json!({"rootId":root}))
}

fn wait_new(owner: &mut Client, root: &str, expected: Value) {
    assert!(
        wait(|| new_leads(owner, root) == expected),
        "expected New {expected}, got {}",
        new_leads(owner, root)
    );
}

fn replies(owner: &mut Client, root: &str, lead: &str) -> Value {
    owner.ok("project.leadReplies", json!({"rootId":root,"leadId":lead}))["replies"].clone()
}

fn result_prompt(lead: &str, name: &str, turn: u32, prompt: &str, reply: &str) -> String {
    format!(
        "<agent-result id=\"{lead}\" name=\"{name}\" turn=\"{turn}\" status=\"done\" prompted_by=\"owner\" prompt=\"{prompt}\">\n{reply}\n</agent-result>"
    )
}

fn project_witness(kind: &str, attempt: u64) -> Value {
    json!({"type":"extension_ui_request","method":"setStatus",
        "statusKey":"demi.project_origin.v1",
        "statusText":json!({"kind":kind,"epoch":"fake-epoch","attempt":attempt}).to_string()})
}

fn enable_director_witness(world: &mut World) {
    // The command-driven fake cannot emit unsolicited startup output. This
    // wrapper emits the bridge-ready record once, then runs the same strict peer.
    let command = json!([
        "sh",
        "-c",
        "if [ \"$DEMI_ROLE\" = director ]; then printf '%s\\n' \"$1\"; fi; shift; exec \"$@\"",
        "project-witness",
        project_witness("ready", 0).to_string(),
        BIN,
        "scripted-pi"
    ]);
    world
        .extra_env
        .push(("DEMI_PI_COMMAND".into(), command.to_string()));
}

fn director_exchange(input: &str, output: &str, attempt: Option<u64>) -> Value {
    let at = 1_734_000_000_000_u64 + 10 * attempt.unwrap_or(0);
    let user = json!({"role":"user","timestamp":at,"content":[{"type":"text","text":input}]});
    let assistant = json!({"role":"assistant","timestamp":at+3,"stopReason":"stop",
        "content":[{"type":"text","text":output}],"usage":{"input":10,"output":2}});
    // The captured Pi 1.7 RPC start already contains the completed assistant;
    // the streaming delta and exact turn/run boundaries still follow it.
    // Even unverified inputs have these native records and a started receipt.
    let mut records = vec![
        json!({"reply":{"success":true,"data":{"disposition":"started"}}}),
        json!({"record":{"type":"agent_start"}}),
        json!({"record":{"type":"turn_start"}}),
        json!({"record":{"type":"message_start","message":user}}),
        json!({"record":{"type":"message_end","message":user}}),
        json!({"record":{"type":"message_start","message":assistant}}),
        json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":output,"contentIndex":0}}}),
        json!({"record":{"type":"message_end","message":assistant}}),
        json!({"record":{"type":"turn_end","message":assistant,"toolResults":[]}}),
        json!({"record":{"type":"agent_end","willRetry":false,"messages":[user,assistant]}}),
        json!({"record":{"type":"agent_settled","aborted":false}}),
    ];
    if let Some(attempt) = attempt {
        records.insert(0, json!({"record":project_witness("prepared", attempt)}));
        records.insert(2, json!({"record":project_witness("running", attempt)}));
        records.insert(
            records.len() - 1,
            json!({"record":project_witness("settled", attempt)}),
        );
    }
    json!({"expect":{"type":"prompt","message":input,"streamingBehavior":"steer"},"emit":records})
}

fn declare_push(world: &World, input: &str, output: &str, attempt: Option<u64>) {
    let mut exchange = director_exchange(input, output, attempt);
    exchange["expect"]["streamingBehavior"] = json!("followUp");
    world.expect_case("director", vec![exchange]);
}

fn gate_before_assistant(world: &World, role: &str, mut exchange: Value) -> PiGate {
    let gate = world.pi_gate(exchange["expect"]["message"].as_str().unwrap());
    let records = exchange["emit"].as_array_mut().unwrap();
    let first_assistant = records
        .iter()
        .position(|event| {
            event["record"]["type"] == "message_start"
                && event["record"]["message"]["role"] == "assistant"
        })
        .unwrap();
    records.insert(first_assistant, json!({"wait":gate.path()}));
    world.expect_case(role, vec![exchange]);
    gate
}

fn send(tui: &mut TuiPty, prompt: &str) {
    tui.send(format!("i{prompt}\r").as_bytes());
}

fn transcript_focus(tui: &mut TuiPty) {
    // First Escape may only leave Insert mode.
    tui.key(&[ESC, ESC].concat());
}

fn wait_clear(tui: &mut TuiPty, owner: &mut Client, root: &str, lead: &str, body: &str) {
    tui.wait_for("lead reply is visible and New cleared", WAIT, |t| {
        t.shown(body) && t.shown(&format!("to {LEAD} ·")) && !t.shown(&format!("New · {LEAD}"))
    });
    wait_new(owner, root, json!([]));
    assert_eq!(replies(owner, root, lead), json!([]));
}

#[test]
fn new_survives_closing_and_requires_the_focused_lead_reply_or_explicit_read() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    spawn_lead(&world, &root, OTHER);

    let prompt = "Check the staged settings";
    let reply = "Staged settings are consistent.";
    let gate = gate_before_assistant(&world, "worker", pi_text_exchange(prompt, reply));
    let push = result_prompt(&lead, LEAD, 1, prompt, reply);
    declare_push(&world, &push, "I got the settings verdict.", None);

    let mut first = open_tui(&world);
    first.key(OPEN_PROJECTS);
    show(&mut first, PICKER);
    first.key(b"j\r");
    show(&mut first, &format!("to {LEAD} ·"));
    send(&mut first, prompt);
    let finish = gate.wait_for_peer(); // only the actual lead accepts this prompt
    await_message(&mut owner, &lead, "user_message_chunk", prompt);
    first.hangup();
    finish.release();

    // Delivery to the director occurs with no TUI open. It is not the owner's
    // attention receipt. Nor is fetching the exact unread result identity.
    await_message(&mut owner, &root, "user_message_chunk", &push);
    owner.idle(&root);
    assert!(message(&mut owner, &root, "user_message_chunk", prompt).is_none());
    let cli = world.ok(&["data", "transcript", LEAD]);
    assert!(cli.contains(prompt) && cli.contains(reply), "{cli}");
    wait_new(&mut owner, &root, json!([lead]));
    let unseen = replies(&mut owner, &root, &lead);
    let rendered = await_message(&mut owner, &lead, "agent_message_chunk", reply);
    assert_eq!(unseen.as_array().unwrap().len(), 1);
    assert!(unseen[0]["id"].is_string());
    assert!(rendered["messageId"].is_string());
    assert_eq!(
        unseen[0]["result"]["sourceMessageId"],
        rendered["messageId"]
    );

    let mut tui = open_tui(&world);
    show(&mut tui, "New · General");
    choose_project(&mut tui, b"jj\r", OTHER);
    assert!(!tui.shown(&format!("New · {OTHER}")));
    tui.key(OPEN_PROJECTS);
    show(&mut tui, &format!("{LEAD} New"));
    assert_eq!(replies(&mut owner, &root, &lead), unseen);
    tui.key(b"k\r");
    wait_clear(&mut tui, &mut owner, &root, &lead, reply);

    // Test both guards independently: an unobscured reply in an unfocused
    // terminal, and a reply under a chooser opened from the transcript.
    assert!(
        tui.output_contains(b"\x1b[?1004h"),
        "TUI requests xterm focus events"
    );
    for (turn, prompt, reply, suspend) in [
        (
            2,
            "Check link ownership",
            "Links have an owner.",
            b"\x1b[O".as_slice(), // xterm focus-out
        ),
        (
            3,
            "Check label uniqueness",
            "Every label is distinct.",
            OPEN_PROJECTS,
        ),
    ] {
        let gate = gate_before_assistant(&world, "worker", pi_text_exchange(prompt, reply));
        let push = result_prompt(&lead, LEAD, turn, prompt, reply);
        declare_push(&world, &push, "Recorded the follow-up check.", None);
        send(&mut tui, prompt);
        let finish = gate.wait_for_peer();
        transcript_focus(&mut tui);
        tui.key(suspend);
        if suspend == OPEN_PROJECTS {
            show(&mut tui, PICKER);
        }
        finish.release();
        await_message(&mut owner, &root, "user_message_chunk", &push);
        owner.idle(&root);
        if suspend == OPEN_PROJECTS {
            show(&mut tui, &format!("{LEAD} New"));
            tui.key(b"k"); // highlight General without selecting or closing the chooser
            show(&mut tui, "› D General");
            assert!(tui.shown(&format!("{LEAD} New")));
        } else {
            tui.wait_for("reply visible while terminal lacks focus", WAIT, |t| {
                t.shown(reply) && t.shown(&format!("New · {LEAD}")) && !t.shown(READ)
            });
        }
        assert_eq!(new_leads(&mut owner, &root), json!([lead]));
        // Esc closes the chooser; xterm focus-in restores terminal focus.
        tui.key(if suspend == OPEN_PROJECTS {
            ESC
        } else {
            b"\x1b[I"
        });
        wait_clear(&mut tui, &mut owner, &root, &lead, reply);
    }

    let long_reply = (0..48)
        .map(|n| format!("Audit detail {n:02}."))
        .collect::<Vec<_>>()
        .join("\n\n");
    for (turn, prompt, reply, head, tail, attested) in [
        (
            4,
            "Check the import flag",
            "Import flag is disabled.",
            "Import flag is disabled.",
            "Import flag is disabled.",
            false,
        ),
        (
            5,
            "List the audit details",
            long_reply.as_str(),
            "Audit detail 00.",
            "Audit detail 47.",
            true,
        ),
    ] {
        let mut exchange = pi_text_exchange(prompt, reply);
        if !attested {
            // Display the exact settlement text without emitting the Pi
            // assistant start record that would give it a trustworthy ID.
            exchange["emit"].as_array_mut().unwrap().remove(3);
        }
        world.expect_case("worker", vec![exchange]);
        let push = result_prompt(&lead, LEAD, turn, prompt, reply);
        declare_push(&world, &push, "Received the detailed finding.", None);
        owner.ok("agents.send", json!({"id":lead,"text":prompt}));
        show(&mut tui, tail);
        show(&mut tui, READ);
        let unseen = replies(&mut owner, &root, &lead);
        assert_eq!(unseen.as_array().unwrap().len(), 1);
        assert_eq!(unseen[0]["result"]["text"], reply);
        assert_eq!(unseen[0]["result"]["truncated"], false);
        assert_eq!(unseen[0]["result"]["sourceMessageId"].is_string(), attested);
        if attested {
            assert!(!tui.shown(head), "long reply cannot fit the viewport");
        }
        tui.key(b"r");
        tui.wait_for("typed reply body with explicit receipt action", WAIT, |t| {
            t.shown(READER)
                && t.shown(&format!("{LEAD} · turn {turn}"))
                && t.shown(head)
                && t.shown("m mark seen")
        });
        if attested {
            assert!(
                !tui.shown(tail),
                "reader starts at the top of the long body"
            );
            for _ in 0..16 {
                tui.key(b"\x1b[6~"); // PageDown through the card, not the underlying chat.
                if tui.shown(tail) {
                    break;
                }
            }
            show(&mut tui, tail);
            assert!(tui.shown(READER));
        }
        assert_eq!(replies(&mut owner, &root, &lead), unseen);
        tui.key(b"m");
        wait_clear(&mut tui, &mut owner, &root, &lead, tail);
        assert!(!tui.shown(READER));
        await_message(&mut owner, &root, "user_message_chunk", &push);
        owner.idle(&root);
    }
    tui.quit();
}

#[test]
fn quiet_general_shows_verified_lead_replies_without_becoming_the_lead_chat() {
    let mut world = World::sandbox();
    enable_director_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let other = spawn_lead(&world, &root, OTHER);
    let lead_prompt = "Check alignment";
    let head = "Alignment is ready.";
    let detail = "Only the lead owns the alignment checklist.";
    let reply = format!("{head}\n\n{detail}");
    let push = result_prompt(&lead, LEAD, 1, lead_prompt, &reply);
    let summary = "I will use the alignment in my plan.";
    let finish = gate_before_assistant(&world, "worker", pi_text_exchange(lead_prompt, &reply));
    declare_push(&world, &push, summary, Some(1));

    let agenda_draft = "What goes in the agenda?";
    let mut tui = open_tui(&world);
    tui.key(format!("i{agenda_draft}").as_bytes());
    show(&mut tui, agenda_draft);
    transcript_focus(&mut tui);
    choose_project(&mut tui, b"j\r", LEAD);
    assert!(!tui.shown(agenda_draft));
    tui.key(format!("i{lead_prompt}").as_bytes());
    show(&mut tui, lead_prompt);
    transcript_focus(&mut tui);
    choose_project(&mut tui, b"k\r", "director");
    show(&mut tui, agenda_draft);
    assert!(!tui.shown(lead_prompt));
    choose_project(&mut tui, b"j\r", LEAD);
    show(&mut tui, lead_prompt);
    tui.key(b"i\r");
    let finish = finish.wait_for_peer();
    await_message(&mut owner, &lead, "user_message_chunk", lead_prompt);
    transcript_focus(&mut tui);
    choose_project(&mut tui, b"k\r", "director");
    // Release the result only after leaving Atlas: reading it in General is
    // not a receipt for a result seen in the actual lead conversation.
    finish.release();
    assert_project_exchange(&mut owner, &root, &lead, &push, summary);
    assert!(message(&mut owner, &root, "user_message_chunk", lead_prompt).is_none());
    tui.wait_for(
        "Atlas's full reply and a separate director summary",
        WAIT,
        |t| {
            t.shown("Quiet General")
                && source_label(t, LEAD)
                && t.shown(head)
                && t.shown(detail)
                && t.shown("director · re Atlas")
                && t.shown(summary)
        },
    );
    show(&mut tui, "New · General");

    let other_prompt = "Check rollout";
    let other_reply = "Rollout checklist complete.";
    let other_summary = "I will use the checklist for rollout.";
    let other_push = result_prompt(&other, OTHER, 1, other_prompt, other_reply);
    world.expect_prompt(other_prompt, other_reply);
    declare_push(&world, &other_push, other_summary, Some(2));
    owner.ok("agents.send", json!({"id":other,"text":other_prompt}));
    assert_project_exchange(&mut owner, &root, &other, &other_push, other_summary);
    tui.wait_for("both project sources and their own re labels", WAIT, |t| {
        source_label(t, LEAD)
            && source_label(t, OTHER)
            && t.shown(detail)
            && t.shown(other_reply)
            && t.shown("director · re Atlas")
            && t.shown("director · re Beacon")
    });
    let before = owner.transcript(&root)["entries"].clone();
    let atlas_unseen = replies(&mut owner, &root, &lead);
    let beacon_unseen = replies(&mut owner, &root, &other);
    assert_eq!(atlas_unseen.as_array().unwrap().len(), 1);
    assert_eq!(beacon_unseen.as_array().unwrap().len(), 1);

    tui.key(b"v");
    tui.wait_for(
        "All activity keeps original mail and director text",
        WAIT,
        |t| {
            t.shown("All activity")
                && t.shown(LEAD)
                && t.shown(OTHER)
                && t.shown(head)
                && t.shown(summary)
                && t.shown(other_reply)
        },
    );
    if !tui.shown(detail) {
        expand(&mut tui, head);
        show(&mut tui, detail);
    }
    tui.key(b"v");
    tui.wait_for(
        "Quiet General restores the inline project groups",
        WAIT,
        |t| {
            t.shown("Quiet General")
                && t.shown(detail)
                && t.shown("director · re Atlas")
                && t.shown("director · re Beacon")
                && t.shown("to director ·")
                && t.shown(agenda_draft)
        },
    );
    tui.key(OPEN_PROJECTS);
    tui.wait_for("General browsing leaves both leads New", WAIT, |t| {
        t.shown(PICKER) && t.shown("Atlas New") && t.shown("Beacon New")
    });
    tui.key(ESC);
    assert_eq!(owner.transcript(&root)["entries"], before);
    assert_eq!(replies(&mut owner, &root, &lead), atlas_unseen);
    assert_eq!(replies(&mut owner, &root, &other), beacon_unseen);

    let agenda = "The agenda covers testing and rollout.";
    world.expect_case(
        "director",
        vec![director_exchange(agenda_draft, agenda, Some(3))],
    );
    tui.key(b"i\r");
    await_message(&mut owner, &root, "user_message_chunk", agenda_draft);
    assert_unattributed(&mut owner, &root, agenda);
    show(&mut tui, agenda);
    for lane in [&lead, &other] {
        assert!(message(&mut owner, lane, "user_message_chunk", agenda_draft).is_none());
    }
    assert_eq!(replies(&mut owner, &root, &lead), atlas_unseen);
    assert_eq!(replies(&mut owner, &root, &other), beacon_unseen);
    tui.quit();
}

fn choose_project(tui: &mut TuiPty, selection: &[u8], recipient: &str) {
    tui.key(OPEN_PROJECTS);
    show(tui, PICKER);
    tui.key(selection);
    show(tui, &format!("to {recipient} ·"));
}

fn source_label(tui: &TuiPty, name: &str) -> bool {
    // The source name must be visible independently of the director's label.
    // Don't couple the journey to a particular rail glyph or indentation.
    tui.screen_rows()
        .iter()
        .any(|row| row.trim_matches(|ch: char| !ch.is_alphanumeric()) == name)
}

fn assert_project_exchange(owner: &mut Client, root: &str, lead: &str, push: &str, summary: &str) {
    let source = await_message(owner, root, "user_message_chunk", push);
    let provenance = json!({"rootId":root,"leadId":lead});
    assert_eq!(source["_meta"]["demi"]["projectResult"], provenance);
    assert!(source["messageId"].is_string());
    let reply = settled_reply(owner, root, summary);
    assert_eq!(
        reply["_meta"]["demi"]["projectReplyTo"],
        json!({"project":provenance,"sourceId":source["messageId"]})
    );
}

fn assert_unattributed(owner: &mut Client, root: &str, summary: &str) {
    let reply = settled_reply(owner, root, summary);
    assert!(reply["_meta"]["demi"]["projectReplyTo"].is_null());
}

#[test]
fn quiet_general_keeps_mixed_unwitnessed_and_owner_pasted_mail_readable_without_attribution() {
    let mut world = World::sandbox();
    enable_director_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let other = spawn_lead(&world, &root, OTHER);
    let mut tui = open_tui(&world);

    // Hold the actual director busy with a General prompt so both lead results
    // are available together. Observe A's durable settlement before sending
    // B: the exact mixed batch order is deterministic.
    let question = "What goes in the agenda?";
    let agenda = "The agenda covers testing and rollout.";
    let finish = gate_before_assistant(
        &world,
        "director",
        director_exchange(question, agenda, Some(1)),
    );
    let prompt_a = "Check staging";
    let reply_a = "Staging checklist complete.";
    let prompt_b = "Check rollout";
    let reply_b = "Rollout checklist complete.";
    world.expect_prompt(prompt_a, reply_a);
    world.expect_prompt(prompt_b, reply_b);
    let mixed = [
        result_prompt(&lead, LEAD, 1, prompt_a, reply_a),
        result_prompt(&other, OTHER, 1, prompt_b, reply_b),
    ]
    .join("\n");
    let mixed_summary = "I received both checklists together.";
    declare_push(&world, &mixed, mixed_summary, Some(2));

    send(&mut tui, question);
    let finish = finish.wait_for_peer();
    await_message(&mut owner, &root, "user_message_chunk", question);
    owner.until(&root, "General is processing the agenda", |row| {
        row["status"] == "thinking"
    });
    owner.ok("agents.send", json!({"id":lead,"text":prompt_a}));
    wait_new(&mut owner, &root, json!([lead]));
    owner.ok("agents.send", json!({"id":other,"text":prompt_b}));
    let mut ids = [&lead, &other];
    ids.sort_unstable();
    wait_new(&mut owner, &root, json!(ids));
    finish.release();
    let entry = await_message(&mut owner, &root, "user_message_chunk", &mixed);
    assert!(entry["_meta"]["demi"]["projectResult"].is_null());
    assert_unattributed(&mut owner, &root, mixed_summary);
    transcript_focus(&mut tui);
    show(&mut tui, mixed_summary);
    show(&mut tui, reply_a);
    if !tui.shown(reply_b) {
        expand(&mut tui, reply_a);
        show(&mut tui, reply_b);
    }
    assert!(tui.shown("Quiet General"));
    assert!(!tui.shown("director · re "));
    assert!(!source_label(&tui, LEAD) && !source_label(&tui, OTHER));

    // A real bracketed paste from the owner's composer can look exactly like
    // an agent result. A complete Pi run witness doesn't make it a relay.
    let pasted_body = "This text was pasted by the owner.";
    let pasted = result_prompt(&lead, LEAD, 2, "Check the notes", pasted_body);
    let paste_summary = "I see your pasted note.";
    world.expect_case(
        "director",
        vec![director_exchange(&pasted, paste_summary, Some(3))],
    );
    tui.key(b"i");
    tui.paste(pasted.as_bytes());
    tui.key(b"\r");
    let entry = await_message(&mut owner, &root, "user_message_chunk", &pasted);
    assert!(entry["_meta"]["demi"]["projectResult"].is_null());
    assert_unattributed(&mut owner, &root, paste_summary);
    show(&mut tui, paste_summary);
    show(&mut tui, pasted_body);
    assert!(!tui.shown("director · re ") && !source_label(&tui, LEAD));

    // Last, deliberately omit the per-attempt witness. The exact started
    // receipt and intact user start/end pair must still leave this push raw.
    let raw_prompt = "Check inventory";
    let raw_reply = "Inventory still needs review.";
    let raw = result_prompt(&lead, LEAD, 2, raw_prompt, raw_reply);
    let raw_summary = "The inventory is in my notes.";
    world.expect_prompt(raw_prompt, raw_reply);
    declare_push(&world, &raw, raw_summary, None);
    owner.ok("agents.send", json!({"id":lead,"text":raw_prompt}));
    let entry = await_message(&mut owner, &root, "user_message_chunk", &raw);
    assert!(entry["_meta"]["demi"]["projectResult"].is_null());
    assert_unattributed(&mut owner, &root, raw_summary);
    show(&mut tui, raw_summary);
    show(&mut tui, raw_reply);
    assert!(!tui.shown("director · re ") && !source_label(&tui, LEAD));
    wait_new(&mut owner, &root, json!(ids));
    assert_eq!(
        replies(&mut owner, &root, &lead).as_array().unwrap().len(),
        2
    );
    tui.quit();
}

#[test]
fn quiet_general_shows_the_lead_result_returned_by_the_directors_wait() {
    let mut world = World::sandbox();
    enable_director_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let prompt = "Use the result of the atlas check";
    let lead_prompt = "Check the atlas";
    let head = "The atlas is ready.";
    let detail = "All seven pages are current.";
    let reply = format!("{head}\n\n{detail}");
    let summary = "I will use the new atlas.";
    let rendered = result_prompt(&lead, LEAD, 1, lead_prompt, &reply);
    let project = json!({"rootId":root,"leadId":lead});
    let tool_id = "collect-atlas";
    let gate = world.pi_gate("wait on actual Atlas result");
    let digest = world
        .cmd("node")
        .args([
            "-e",
            "process.stdout.write(require('node:crypto').createHash('sha256').update(process.argv[1]).digest('hex'))",
            &rendered,
        ])
        .output()
        .expect("digest fixture using Node's standard library");
    assert!(digest.status.success());
    let digest = String::from_utf8(digest.stdout).unwrap();

    let mut exchange = director_exchange(prompt, summary, Some(1));
    let records = exchange["emit"].as_array_mut().unwrap();
    let assistant_start = records
        .iter()
        .position(|event| event["record"]["message"]["role"] == "assistant")
        .unwrap();
    let args = json!({"agent_ids":[lead],"timeout_ms":0});
    let call = json!({"type":"toolCall","id":tool_id,"name":"wait","arguments":args});
    let at = records[assistant_start]["record"]["message"]["timestamp"]
        .as_u64()
        .unwrap();
    let tool_start =
        json!({"role":"assistant","timestamp":at-2,"stopReason":"pending","content":[]});
    let tool_turn =
        json!({"role":"assistant","timestamp":at-2,"stopReason":"toolUse","content":[call]});
    let result = json!({"content":[{"type":"text","text":rendered}]});
    let result_message = json!({"role":"toolResult","timestamp":at-1,"toolCallId":tool_id,
        "toolName":"wait","isError":false,"content":result["content"]});
    let marker = json!({"toolCallId":tool_id,"projectResult":project,"sha256":digest});
    records.splice(assistant_start..assistant_start, [
        json!({"record":{"type":"message_start","message":tool_start}}),
        json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":tool_id,"toolName":"wait","contentIndex":0}}}),
        json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_end","toolCall":call,"contentIndex":0}}}),
        json!({"record":{"type":"message_end","message":tool_turn}}),
        json!({"record":{"type":"tool_execution_start","toolName":"wait","toolCallId":tool_id,"args":args}}),
        json!({"wait":gate.path()}),
        json!({"record":{"type":"extension_ui_request","method":"setStatus","statusKey":"demi.project_wait.v1","statusText":marker.to_string()}}),
        json!({"record":{"type":"tool_execution_end","toolName":"wait","toolCallId":tool_id,"isError":false,"result":result}}),
        json!({"record":{"type":"message_start","message":result_message}}),
        json!({"record":{"type":"message_end","message":result_message}}),
        json!({"record":{"type":"turn_end","message":tool_turn,"toolResults":[result_message]}}),
        json!({"record":{"type":"turn_start"}}),
    ]);
    let run_messages = records
        .iter_mut()
        .find(|event| event["record"]["type"] == "agent_end")
        .unwrap()["record"]["messages"]
        .as_array_mut()
        .unwrap();
    run_messages.splice(1..1, [tool_turn, result_message]);
    world.expect_case("director", vec![exchange]);

    let mut tui = open_tui(&world);
    send(&mut tui, prompt);
    let finish = gate.wait_for_peer();
    owner.until(&root, "director is inside the native wait tool", |row| {
        row["status"] == "tool"
    });
    world.expect_prompt(lead_prompt, &reply);
    owner.ok("agents.send", json!({"id":lead,"text":lead_prompt}));
    wait_new(&mut owner, &root, json!([lead]));

    // The fake is at the native tool's return boundary. Only release its
    // predeclared wire records after a genuine wait claim proves the same
    // source and the exact bytes that the bridge's formatWait returns.
    let mut director = world.agent_client(&root);
    let claimed = director.ok("agents.wait", json!({"ids":[lead],"timeoutMs":0}));
    assert_eq!(claimed["projectResult"], project);
    assert_eq!(claimed["renderedResults"], rendered);
    assert!(claimed["ownerMessage"].is_null());
    assert_eq!(claimed["deliveries"].as_array().unwrap().len(), 1);
    finish.release();
    let director_reply = settled_reply(&mut owner, &root, summary);
    let transcript = owner.transcript(&root);
    let tool_source = transcript["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| &entry["update"])
        .find(|update| update["toolCallId"] == tool_id)
        .expect("normalized wait tool output");
    assert_eq!(tool_source["_meta"]["demi"]["projectResult"], project);
    assert_eq!(
        director_reply["_meta"]["demi"]["projectReplyTo"],
        json!({"project":project,"sourceId":tool_id})
    );
    assert!(message(&mut owner, &root, "user_message_chunk", &rendered).is_none());
    transcript_focus(&mut tui);
    tui.wait_for(
        "Atlas's wait result and the director's distinctly labeled reply",
        WAIT,
        |t| {
            t.shown("Quiet General")
                && source_label(t, LEAD)
                && t.shown(head)
                && t.shown(detail)
                && t.shown("director · re Atlas")
                && t.shown(summary)
        },
    );
    wait_new(&mut owner, &root, json!([lead]));
    tui.quit();
}

#[test]
fn all_activity_restores_native_thought_and_tool_rows_without_project_mail() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let prompt = "Check the inventory file";
    let thought = "I should inspect the inventory first.";
    let file = "warehouse-inventory.txt";
    let output = "Seven parcels in the warehouse.";
    let call = json!({"type":"toolCall","id":"inventory","name":"read","arguments":{"path":file}});
    let result = json!({"content":[{"type":"text","text":output}]});
    let mut exchange = pi_text_exchange(prompt, "");
    exchange["emit"].as_array_mut().unwrap().splice(
        3..6,
        [
            json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":thought}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":"inventory","toolName":"read"}}}),
            json!({"record":{"type":"message_end","message":{"role":"assistant","stopReason":"toolUse","content":[{"type":"thinking","thinking":thought}, call]}}}),
            json!({"record":{"type":"tool_execution_start","toolCallId":"inventory","toolName":"read","args":{"path":file}}}),
            json!({"record":{"type":"tool_execution_end","toolCallId":"inventory","toolName":"read","isError":false,"result":result}}),
        ],
    );
    world.expect_case("director", vec![exchange]);

    let mut tui = open_tui(&world);
    send(&mut tui, prompt);
    await_message(&mut owner, &root, "agent_thought_chunk", thought);
    owner.idle(&root);
    let before = owner.transcript(&root)["entries"].clone();
    let entries = before.as_array().unwrap();
    assert!(entries.iter().any(|entry| {
        let update = &entry["update"];
        update["sessionUpdate"] == "tool_call" && update["toolCallId"] == "inventory"
    }));
    assert!(entries.iter().all(|entry| {
        let update = &entry["update"];
        update["sessionUpdate"] != "agent_message_chunk"
            && update["_meta"]["demi"]["projectResult"].is_null()
    }));
    transcript_focus(&mut tui);
    tui.wait_for(
        "Quiet General hides native activity with no mail",
        WAIT,
        |t| t.shown("Quiet General") && t.shown(prompt) && !t.shown(thought) && !t.shown(file),
    );
    tui.key(b"v");
    tui.wait_for(
        "All activity reveals the thought and actual tool call",
        WAIT,
        |t| t.shown("All activity") && t.shown(thought) && t.shown(file),
    );
    expand(&mut tui, file);
    show(&mut tui, output);
    tui.key(b"v");
    tui.wait_for(
        "Quiet General hides the expanded tool and thought",
        WAIT,
        |t| {
            t.shown("Quiet General")
                && t.shown(prompt)
                && !t.shown(thought)
                && !t.shown(file)
                && !t.shown(output)
        },
    );
    assert_eq!(owner.transcript(&root)["entries"], before);
    wait_new(&mut owner, &root, json!([]));
    tui.quit();
}
