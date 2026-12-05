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

const LEAD: &str = "DesignLead";
const OTHER: &str = "ReleaseLead";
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
        .expect("mail row shown before expansion");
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
    let mut exchange = pi_text_exchange(input, output);
    let records = exchange["emit"].as_array_mut().unwrap();
    let opening_user = json!({"role":"user","timestamp":1_734_000_000_000_u64 + attempt.unwrap_or(0),
        "content":[{"type":"text","text":input}]});
    // Even the unverified push has a matching receipt and an exact opening
    // user pair, so these known Pi edges alone cannot classify its provenance.
    records.splice(
        2..3,
        [
            json!({"record":{"type":"turn_start"}}),
            json!({"record":{"type":"message_start","message":opening_user}}),
            json!({"record":{"type":"message_end","message":opening_user}}),
        ],
    );
    if let Some(attempt) = attempt {
        records.insert(0, json!({"record":project_witness("prepared", attempt)}));
        records.insert(2, json!({"record":project_witness("running", attempt)}));
        records.insert(
            records.len() - 1,
            json!({"record":project_witness("settled", attempt)}),
        );
    }
    exchange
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
    let cli = world.ok(&["show", LEAD]);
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
    tui.key(OPEN_PROJECTS);
    show(&mut tui, &format!("{LEAD} New"));
    assert_eq!(replies(&mut owner, &root, &lead), unseen);
    tui.key(b"j\r");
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
fn quiet_general_hides_only_verified_same_lead_pushes_and_preserves_the_director_chat() {
    let mut world = World::sandbox();
    enable_director_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let other = spawn_lead(&world, &root, OTHER);
    let pure_prompt = "Check alignment";
    let pure_head = "Alignment is ready.";
    let pure_detail = "Only the lead owns the alignment checklist.";
    let pure_reply = format!("{pure_head}\n\n{pure_detail}");
    let pure = result_prompt(&lead, LEAD, 1, pure_prompt, &pure_reply);
    let pure_summary = "I will use the alignment in my plan.";
    world.expect_prompt(pure_prompt, &pure_reply);
    declare_push(&world, &pure, pure_summary, Some(1));

    owner.ok("agents.send", json!({"id":lead,"text":pure_prompt}));
    let entry = await_message(&mut owner, &root, "user_message_chunk", &pure);
    assert_eq!(
        entry["_meta"]["demi"]["projectResult"],
        json!({"rootId":root,"leadId":lead})
    );
    await_message(&mut owner, &root, "agent_message_chunk", pure_summary);
    owner.idle(&root);

    let mut tui = open_tui(&world);
    tui.wait_for("quiet General shows director prose", WAIT, |t| {
        t.shown("Quiet General") && t.shown(pure_summary) && !t.shown(pure_head)
    });
    let before = owner.transcript(&root)["entries"].clone();
    let unseen = replies(&mut owner, &root, &lead);
    assert_eq!(unseen.as_array().unwrap().len(), 1);
    tui.key(b"v");
    tui.wait_for("All activity restores the verified source row", WAIT, |t| {
        t.shown("All activity") && t.shown(pure_head) && t.shown(pure_summary)
    });
    expand(&mut tui, pure_head);
    show(&mut tui, pure_detail);
    tui.key(b"v");
    tui.wait_for("quiet hides the expanded source again", WAIT, |t| {
        t.shown("Quiet General")
            && t.shown(pure_summary)
            && !t.shown(pure_head)
            && !t.shown(pure_detail)
    });
    assert_eq!(owner.transcript(&root)["entries"], before);
    assert_eq!(replies(&mut owner, &root, &lead), unseen);

    // Hold the actual director busy with a General prompt so both lead results
    // are available together. Observe A's durable settlement before sending
    // B: the exact mixed batch order is deterministic.
    let question = "What goes in the agenda?";
    let agenda = "The agenda covers testing and rollout.";
    let finish = gate_before_assistant(
        &world,
        "director",
        director_exchange(question, agenda, Some(2)),
    );
    let prompt_a = "Check staging";
    let reply_a = "Staging checklist complete.";
    let prompt_b = "Check rollout";
    let reply_b = "Rollout checklist complete.";
    world.expect_prompt(prompt_a, reply_a);
    world.expect_prompt(prompt_b, reply_b);
    let mixed = [
        result_prompt(&lead, LEAD, 2, prompt_a, reply_a),
        result_prompt(&other, OTHER, 1, prompt_b, reply_b),
    ]
    .join("\n");
    let mixed_summary = "I received both checklists together.";
    declare_push(&world, &mixed, mixed_summary, Some(3));

    send(&mut tui, question);
    let finish = finish.wait_for_peer();
    await_message(&mut owner, &root, "user_message_chunk", question);
    owner.until(&root, "General is processing the agenda", |row| {
        row["status"] == "thinking"
    });
    owner.ok("agents.send", json!({"id":lead,"text":prompt_a}));
    assert!(wait(
        || replies(&mut owner, &root, &lead)[0]["result"]["turn"] == 2
    ));
    owner.ok("agents.send", json!({"id":other,"text":prompt_b}));
    let mut ids = [&lead, &other];
    ids.sort_unstable();
    wait_new(&mut owner, &root, json!(ids));
    finish.release();
    let entry = await_message(&mut owner, &root, "user_message_chunk", &mixed);
    assert!(entry["_meta"]["demi"]["projectResult"].is_null());
    assert!(message(&mut owner, &lead, "user_message_chunk", question).is_none());
    transcript_focus(&mut tui);
    tui.wait_for("mixed mail remains in quiet General", WAIT, |t| {
        t.shown("Quiet General")
            && t.shown(reply_a)
            && t.shown(agenda)
            && t.shown(mixed_summary)
            && !t.shown(pure_head)
    });
    expand(&mut tui, reply_a);
    tui.wait_for(
        "both sources are readable inside the mixed row",
        WAIT,
        |t| t.shown(reply_a) && t.shown(reply_b) && !t.shown(pure_head),
    );
    owner.idle(&root);

    // Last, deliberately omit the per-attempt witness. The exact started
    // receipt and intact user start/end pair must still leave this push raw.
    let raw_prompt = "Check inventory";
    let raw_reply = "Inventory still needs review.";
    let raw = result_prompt(&lead, LEAD, 3, raw_prompt, raw_reply);
    let raw_summary = "The inventory is in my notes.";
    world.expect_prompt(raw_prompt, raw_reply);
    declare_push(&world, &raw, raw_summary, None);
    owner.ok("agents.send", json!({"id":lead,"text":raw_prompt}));
    let entry = await_message(&mut owner, &root, "user_message_chunk", &raw);
    assert!(entry["_meta"]["demi"]["projectResult"].is_null());
    tui.wait_for(
        "Quiet General retains a result without a bridge witness",
        WAIT,
        |t| {
            t.shown("Quiet General")
                && t.shown(raw_reply)
                && t.shown(raw_summary)
                && !t.shown(pure_head)
        },
    );
    tui.quit();
}
