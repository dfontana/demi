//! Owner project conversations through the real CLI, daemon and PTY TUI. Each
//! Pi request/response is scripted; the fake never opens a provider session.

use serde_json::{Value, json};

use crate::{common, pty};

use common::{BIN, Client, PiGate, WAIT, World, ensure_director, pi_text_exchange, wait};
use pty::{ESC, TuiPty};

mod director_topics;
mod handoffs;
mod lightweight;
mod overview;
mod steered_reports;
mod topic_origins;

const LEAD: &str = "Atlas";
const OTHER: &str = "Beacon";
const DESK: &str = "Project desk";
const OPEN_PROJECTS: &[u8] = b" w";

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
    wait_recipient(&mut tui, "director");
    tui
}

fn show(tui: &mut TuiPty, text: &str) {
    tui.wait_for(text, WAIT, |t| t.shown(text));
}

fn addressed_to(tui: &TuiPty, recipient: &str) -> bool {
    tui.screen_rows().get(1).is_some_and(|row| {
        row.trim_end() == format!("To {recipient}") || row.starts_with(&format!("To {recipient}  "))
    })
}

fn wait_recipient(tui: &mut TuiPty, recipient: &str) {
    tui.wait_for(&format!("chat addressed to {recipient}"), WAIT, |t| {
        addressed_to(t, recipient)
    });
}

fn presentation_shown(tui: &TuiPty, mode: &str) -> bool {
    tui.screen_rows()
        .get(1)
        .is_some_and(|row| row.starts_with("To ") && row.split_whitespace().last() == Some(mode))
}

fn show_presentation(tui: &mut TuiPty, mode: &str) {
    tui.wait_for(mode, WAIT, |t| presentation_shown(t, mode));
}

fn desk_page(tui: &TuiPty, title: &str) -> bool {
    let rows = tui.screen_rows();
    if title == DESK {
        return rows[0].contains("Project desk ▾")
            && rows.iter().rev().take(2).any(|row| {
                row.trim_end().ends_with("Esc back") || row.trim_end().ends_with("Esc")
            });
    }
    rows.iter().any(|row| {
        row.split_once("  ")
            .is_some_and(|(label, action)| label == title && action.trim() == "Esc back")
    })
}

fn desk_row(line: &str, projects: bool) -> Option<(bool, &str, &str)> {
    let (selected, mut label) = if let Some(label) = line.strip_prefix("› ") {
        (true, label)
    } else {
        (false, line.strip_prefix("  ")?)
    };
    // Only the compact project list reserves a blank disclosure slot for a
    // leaf. Indented descendant guides are not top-level project rows.
    if projects && let Some(leaf) = label.strip_prefix("  ") {
        if leaf.starts_with(['│', '├', '└']) {
            return None;
        }
        label = leaf;
    }
    if label.starts_with(' ') {
        return None;
    }
    let (label, status) = label.split_once("  ")?;
    let label = label
        .strip_prefix("▸ ")
        .or_else(|| label.strip_prefix("▾ "))
        .unwrap_or(label);
    let status = status.trim();
    (!label.is_empty() && !status.is_empty()).then_some((selected, label, status))
}

fn visible_desk_rows<'a>(page: &str, lines: &'a [String]) -> Vec<(bool, &'a str, &'a str)> {
    let mut rows: Vec<_> = lines
        .iter()
        .filter_map(|line| desk_row(line, page == DESK))
        .collect();
    if page != DESK {
        return rows;
    }
    // The compact Desk prints handler and draft/held badges inline, not
    // as part of the title. When General shows interruption instead of
    // the director name, the heading still identifies the same root.
    let director = rows
        .iter()
        .find(|(_, label, _)| *label == "General")
        .and_then(|(_, _, status)| match *status {
            "Interrupted" => lines.first()?.split_once(" ▾").map(|(name, _)| name.trim()),
            name => Some(name),
        })
        .map(|name| format!(" · {name}"));
    for (_, label, _) in &mut rows {
        for badge in [" ⏸", " ✎"] {
            *label = label.strip_suffix(badge).unwrap_or(label);
        }
        if *label != "General" {
            *label = label
                .strip_suffix(" · You")
                .or_else(|| label.strip_suffix(" · ?"))
                .or_else(|| {
                    director
                        .as_deref()
                        .and_then(|root| label.strip_suffix(root))
                })
                .unwrap_or(label);
        }
    }
    rows
}

#[test]
fn terminal_status_only_finishes_a_verified_complete_lead_report() {
    let mut world = World::sandbox();
    enable_worker_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    // Hold this lead: its result must not start a separate director turn.
    let take = owner.ok(
        "project.takeQuiet",
        json!({"directorId":root,"leadId":lead,"expectedRevision":0,
            "operationId":"01M9TH7A28JVDZ30P89K9R7501"}),
    );
    assert_eq!(take["disposition"]["status"], "applied");
    let mut tui = open_tui(&world);
    tui.send(b"\x1b]7501;?\x1b\\\x1b[?1;2c");
    const CLEAR: &[u8] = b"\x1b]7501;state=clear:id=demi\x1b\\";
    const BLOCKED: &[u8] = b"\x1b]7501;state=blocked:id=demi:app=demi\x1b\\";
    const DONE: &[u8] = b"\x1b]7501;state=done:id=demi:app=demi\x1b\\";
    const WORKING: &[u8] = b"\x1b]7501;state=working:id=demi:app=demi\x1b\\";
    tui.wait_for("status negotiation", WAIT, |t| t.output_contains(CLEAR));
    for (turn, outcome, reply) in [
        (1, "chat", "Outcome: chat\nHere is an ordinary reply."),
        (2, "blocked", "Outcome: blocked\nI need the export."),
        (3, "missing", "Done, but without a report header."),
        (4, "complete", "Outcome: complete\nI verified the export."),
    ] {
        let prompt = format!("Check {turn}");
        let gate = gate_report(&world, &mut owner, &lead, turn, &prompt, None, reply);
        let since = tui.output().len();
        let emitted =
            |t: &TuiPty, bytes: &[u8]| t.output()[since..].windows(bytes.len()).any(|w| w == bytes);
        owner.ok(
            "agents.send",
            json!({"id":lead,"text":prompt,
            "authority":{"leadId":lead,"revision":1}}),
        );
        tui.wait_for("work outside the selected chat", WAIT, |t| {
            emitted(t, WORKING)
        });
        assert!(!emitted(&tui, DONE));
        gate.release();
        settled_reply(&mut owner, &lead, reply);
        assert_eq!(
            owner.ok("agents.get", json!({"id":lead}))["row"]["lastSettledTurn"],
            json!({"turn":turn,"status":"done","reportOutcome":outcome})
        );
        let expected = match outcome {
            "complete" => DONE,
            "blocked" => BLOCKED,
            _ => CLEAR,
        };
        tui.wait_for(outcome, WAIT, |t| emitted(t, expected));
        assert_eq!(emitted(&tui, DONE), outcome == "complete");
        assert!(addressed_to(&tui, "director"));
    }
    tui.quit();
}

#[test]
fn updates_acknowledges_one_visible_item_and_advances_through_exact_excerpts() {
    let mut world = World::sandbox();
    enable_worker_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let mut leads = Vec::new();
    for (name, prompt, reply) in [
        (
            LEAD,
            "Check Atlas",
            "Atlas is complete.\nAtlas-only detail.",
        ),
        (
            OTHER,
            "Check Beacon",
            "Beacon is complete.\nBeacon-only detail.",
        ),
        (
            "Comet",
            "Check Comet",
            "Comet is complete.\nComet-only detail.",
        ),
    ] {
        let id = spawn_lead(&world, &root, name);
        let reply = format!("Outcome: complete\n{reply}");
        let gate = gate_report(
            &world,
            &mut owner,
            &id,
            1,
            &delegated_input(&root, prompt),
            None,
            &reply,
        );
        let summary = format!("Noted {name}.");
        declare_push(&world, &result_prompt(&id, name, 1, &reply), &summary, None);
        delegate(&world, &root, &id, prompt);
        gate.release();
        settled_reply(&mut owner, &root, &summary);
        leads.push((id, reply));
        assert!(wait(|| owner
            .ok("project.updateCheckpoints", json!({"directorId":root}))
            .as_array()
            .unwrap()
            .len()
            == leads.len()));
    }

    // Leave one pending request under Beacon. It belongs to Inbox alone,
    // and starting this work cannot turn it into a fourth report.
    let question = "Which sample should I use?";
    let task = "Choose a sample";
    let question_gate = world.pi_gate("before opening Sampler's question");
    world.expect_case("worker", vec![json!({"expect":{"type":"prompt","message":task,"streamingBehavior":"steer"},"emit":[
        {"reply":{"success":true,"data":{"disposition":"started"}}},
        {"record":{"type":"agent_start"}},
        {"wait":question_gate.path()},
        {"record":{"type":"extension_ui_request","method":"input","id":"sample-question","title":question}}
    ]})]);
    let nested = world
        .agent_client(&leads[1].0)
        .spawn_named(&world.path("work"), task, "Sampler");
    // The parent normally receives this exact routed question too. Let Pi
    // handle that prompt without starting a turn or answering the question.
    let routed = demi_protocol::interaction::RoutedRequest {
        agent_name: "Sampler".into(),
        request: serde_json::from_value(json!({
            "id":format!("{nested}/L1/sample-question"),"agentId":nested,"createdAt":1,"nativeId":"sample-question",
            "body":{"kind":"elicitation","request":{"mode":"form","sessionId":nested,
                "message":question,"requestedSchema":{
                    "type":"object","properties":{"answer":{"type":"string"}},"required":["answer"]
                }
            }}
        })).unwrap(),
    };
    let message = demi_protocol::envelope::format_requests(&[routed]);
    world.expect_case(
        "worker",
        vec![json!({
            "expect":{"type":"prompt","message":message,"streamingBehavior":"followUp"},
            "emit":[{"reply":{"success":true,"data":{"disposition":"handled"}}}]
        })],
    );
    question_gate.release();
    owner.until(&nested, "nested question waiting", |row| {
        row["status"] == "waiting_input"
    });

    let mut tui = TuiPty::spawn(&world, 24, 120, &[("TERM", "xterm-256color")]);
    wait_recipient(&mut tui, "director");
    show(&mut tui, "Inbox 1");
    show(&mut tui, "Updates 3");
    tui.key(b" i");
    show(&mut tui, question);
    tui.key(ESC);
    tui.key(b" u");
    let selected = |t: &TuiPty, name| {
        t.screen_rows()
            .iter()
            .filter_map(|line| desk_row(line, false))
            .any(|(on, label, status)| on && label == name && status == "Turn 1")
    };
    tui.wait_for("Comet heads one plain list of reports", WAIT, |t| {
        desk_page(t, "Updates") && selected(t, "Comet") && t.shown("Comet is complete.")
    });
    for absent in [
        question,
        "Needs you",
        "Progress",
        "Ready",
        "Outcome:",
        "a acknowledge",
        "b ack",
    ] {
        assert!(
            !tui.shown(absent),
            "unexpected {absent:?}:\n{}",
            tui.screen()
        );
    }
    tui.key(b"ab\x1b[97;1:3u");
    assert_eq!(checkpoints(&mut owner, &root).as_array().unwrap().len(), 3);
    tui.key(b"\r");
    tui.wait_for("Comet's exact excerpt offers a single ack", WAIT, |t| {
        desk_page(t, "Updates / Comet · Turn 1")
            && t.shown("Comet-only detail.")
            && t.shown("a acknowledge")
    });
    assert!(!tui.shown("Outcome:") && !tui.shown("b ack"));
    assert!(tui.output_contains(b"\x1b[=15u"));
    tui.key(b"\x1b[97;1:2u\x1b[97;1:3u");
    assert_eq!(checkpoints(&mut owner, &root).as_array().unwrap().len(), 3);

    let wide_frame = tui.output().len();
    tui.resize(28, 54);
    tui.wait_for("compact excerpt keeps Comet's body and ack", WAIT, |t| {
        t.output().len() > wide_frame
            && desk_page(t, "Updates / Comet · Turn 1")
            && t.shown("Comet-only detail.")
            && t.shown("a acknowledge")
    });
    tui.key(b"a\x1b[97;1:3u");
    tui.wait_for("single ack opens Beacon's exact excerpt", WAIT, |t| {
        desk_page(t, "Updates / Beacon · Turn 1")
            && t.shown("Beacon-only detail.")
            && t.shown("a acknowledge")
    });
    assert_eq!(checkpoints(&mut owner, &root).as_array().unwrap().len(), 2);
    expand(&mut tui, "a acknowledge");
    tui.wait_for("click ack opens Atlas in place", WAIT, |t| {
        desk_page(t, "Updates / Atlas · Turn 1")
            && t.shown("Atlas-only detail.")
            && t.shown("l Lead & ack")
    });
    let compact_frame = tui.output().len();
    tui.resize(22, 40);
    tui.wait_for(
        "Atlas still has a body and Lead action at 40 columns",
        WAIT,
        |t| {
            t.output().len() > compact_frame
                && desk_page(t, "Updates / Atlas · Turn 1")
                && t.shown("Atlas-only detail.")
                && t.shown("l Lead & ack")
        },
    );
    tui.key(b"l");
    wait_recipient(&mut tui, LEAD);
    tui.resize(28, 54);
    tui.wait_for(
        "Quiet lead chat retains the verified body, not its header",
        WAIT,
        |t| presentation_shown(t, "Quiet") && t.shown("Atlas-only detail.") && !t.shown("Outcome:"),
    );
    tui.key(b" u");
    tui.wait_for("all three reports were acknowledged", WAIT, |t| {
        desk_page(t, "Updates") && t.shown("No new reports.")
    });
    tui.key(ESC);
    show(&mut tui, "Inbox 1");
    tui.key(b" i");
    show(&mut tui, question);
    tui.key(ESC);
    assert_eq!(
        owner.ok("project.updateCheckpoints", json!({"directorId":root})),
        json!([])
    );
    for (id, reply) in leads {
        assert_eq!(
            reply_seen(&history(&mut owner, &root, &id), &reply),
            Some(false)
        );
    }
    assert_eq!(new_leads(&mut owner, &root).as_array().unwrap().len(), 3);
    assert!(tui.quit().success());
}

fn screen_cell(tui: &TuiPty, needle: &str) -> (usize, usize) {
    use unicode_width::UnicodeWidthStr;
    tui.screen_rows()
        .iter()
        .enumerate()
        .find_map(|(y, row)| {
            row.find(needle)
                .map(|byte| (y + 1, row[..byte].width() + 1))
        })
        .expect("text shown in PTY")
}

fn expand(tui: &mut TuiPty, needle: &str) {
    let (row, col) = screen_cell(tui, needle);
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

fn prompt_inputs(world: &World, id: &str, launch: u32) -> Vec<String> {
    let path = world.agent_dir(id).join(format!("events.{launch}.log"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {path:?}: {err}"))
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, '\t');
            if fields.nth(1)? != "i" {
                return None;
            }
            let frame: Value = serde_json::from_str(fields.nth(1)?).unwrap();
            matches!(
                frame["type"].as_str(),
                Some("prompt" | "steer" | "follow_up")
            )
            .then(|| frame["message"].as_str().unwrap().to_owned())
        })
        .collect()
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

fn history(owner: &mut Client, root: &str, lead: &str) -> Value {
    owner.ok(
        "project.leadReplyHistory",
        json!({"rootId":root,"leadId":lead}),
    )
}

fn reply_seen(page: &Value, text: &str) -> Option<bool> {
    page["replies"]
        .as_array()?
        .iter()
        .find(|item| item["result"]["text"] == text)?["seen"]
        .as_bool()
}

fn wait_reply_seen(owner: &mut Client, root: &str, lead: &str, text: &str, seen: bool) {
    let mut page = Value::Null;
    assert!(
        wait(|| {
            page = history(owner, root, lead);
            reply_seen(&page, text) == Some(seen)
        }),
        "expected reply {text:?} seen={seen}, got {page}"
    );
}

fn block_key(kind: &str, id: &str) -> Value {
    json!({"kind":kind,"id":id})
}

fn chat_state(owner: &mut Client, id: &str, key: &Value) -> Value {
    owner.ok("chat.state", json!({"id":id,"keys":[key]}))
}

fn block_seen(state: &Value, key: &Value) -> Option<bool> {
    state["blocks"]
        .as_array()?
        .iter()
        .find(|block| &block["key"] == key)?["seen"]
        .as_bool()
}

fn block_is_read(state: &Value, key: &Value) -> bool {
    block_seen(state, key) == Some(true)
}

fn block_is_unread(state: &Value, key: &Value) -> bool {
    block_seen(state, key) == Some(false)
}

fn wait_block_read(owner: &mut Client, id: &str, key: &Value, read: bool) {
    let mut state = Value::Null;
    assert!(
        wait(|| {
            state = chat_state(owner, id, key);
            block_seen(&state, key) == Some(read)
        }),
        "expected chat block {key} read={read}, got {state}"
    );
}

fn composer_for(tui: &TuiPty, recipient: &str) {
    assert!(
        addressed_to(tui, recipient),
        "wrong chat address:\n{}",
        tui.screen()
    );
    let rule_rows: Vec<_> = tui
        .screen_rows()
        .into_iter()
        .rev()
        .take(5)
        .filter(|row| row.contains("──"))
        .collect();
    assert_eq!(
        rule_rows.len(),
        1,
        "expected one composer rule for {recipient}:\n{}",
        tui.screen()
    );
}

fn wait_new(owner: &mut Client, root: &str, expected: Value) {
    assert!(
        wait(|| new_leads(owner, root) == expected),
        "expected New {expected}, got {}",
        new_leads(owner, root)
    );
}

fn recent_replies(owner: &mut Client, lead: &str) -> Vec<Value> {
    owner.ok("chat.state", json!({"id":lead}))["lead"]["recent"]
        .as_array()
        .expect("live lead chat state")
        .clone()
}

fn result_prompt(lead: &str, name: &str, turn: u32, reply: &str) -> String {
    format!(
        "<agent-result id=\"{lead}\" name=\"{name}\" turn=\"{turn}\" status=\"done\">\n{reply}\n</agent-result>"
    )
}

fn delegated_input(director: &str, body: &str) -> String {
    demi_protocol::envelope::format_agent_message(
        "director",
        &demi_protocol::ids::AgentId(director.into()),
        body,
    )
}

fn delegate(world: &World, director: &str, target: &str, body: &str) {
    world
        .agent_client(director)
        .ok("agents.send", json!({"id":target,"text":body}));
}

pub(super) fn project_witness(kind: &str, attempt: u64) -> Value {
    json!({"type":"extension_ui_request","method":"setStatus",
        "statusKey":"demi.project_origin.v1",
        "statusText":json!({"kind":kind,"epoch":"fake-epoch","attempt":attempt}).to_string()})
}

fn enable_director_witness(world: &mut World) {
    enable_project_witness(world, "director");
}

pub(super) fn enable_worker_witness(world: &mut World) {
    enable_project_witness(world, "worker");
}

fn enable_project_witness(world: &mut World, role: &str) {
    // The command-driven fake cannot emit unsolicited startup output. This
    // wrapper emits the bridge-ready record once, then runs the same strict peer.
    let command = json!([
        "sh",
        "-c",
        "if [ \"$DEMI_ROLE\" = \"$1\" ]; then printf '%s\\n' \"$2\"; fi; shift 2; exec \"$@\"",
        "project-witness",
        role,
        project_witness("ready", 0).to_string(),
        BIN,
        "scripted-pi"
    ]);
    world
        .extra_env
        .push(("DEMI_PI_COMMAND".into(), command.to_string()));
}

pub(super) fn director_exchange(input: &str, output: &str, attempt: Option<u64>) -> Value {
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

/// Gate a real bridge eligibility check between Pi's terminal manifest and
/// the corresponding report marker. Only these exchanges emulate the bridge;
/// the usual fake prompt peer never fabricates a settlement witness.
pub(super) struct ReportGate {
    gate: PiGate,
    bridge: Client,
    authority: Value,
}

impl ReportGate {
    pub(super) fn release(mut self) {
        let finish = self.gate.wait_for_peer();
        let check = self.bridge.ok("bridge.reportCheck", json!({"launch":1}));
        assert_eq!(check, json!({"authority":self.authority,"eligible":true}));
        finish.release();
    }
}

fn report_gate(world: &World, owner: &mut Client, lead: &str) -> ReportGate {
    let authority = owner.ok("project.authority", json!({"leadId":lead}))["authority"].clone();
    assert_eq!(authority["leadId"], lead);
    let mut bridge = Client::connect(&world.runtime().join("demid.sock"));
    bridge.ok(
        "hello",
        json!({"client":"bridge","protocolVersion":demi_protocol::PROTOCOL_VERSION,
        "agentId":lead,"panelLaunch":1,"bridgeCoordination":true}),
    );
    let opening = bridge.ok("bridge.reportCheck", json!({"launch":1}));
    assert_eq!(opening["authority"], authority);
    ReportGate {
        gate: world.pi_gate("after report agent_end, before its witness"),
        bridge,
        authority,
    }
}

pub(super) fn report_marker(world: &World, authority: &Value, attempt: u32, output: &str) -> Value {
    let digest = world
        .cmd("node")
        .args([
            "-e",
            "process.stdout.write(require('node:crypto').createHash('sha256').update(process.argv[1]).digest('hex'))",
            output,
        ])
        .output()
        .expect("digest fixture using Node's standard library");
    assert!(digest.status.success());
    let digest = String::from_utf8(digest.stdout).unwrap();
    let marker =
        json!({"epoch":"fake-epoch","attempt":attempt,"authority":authority,"digest":digest});
    json!({"record":{"type":"extension_ui_request","method":"setStatus",
        "statusKey":"demi.project_report.v1","statusText":marker.to_string()}})
}

pub(super) fn gate_report(
    world: &World,
    owner: &mut Client,
    lead: &str,
    attempt: u32,
    input: &str,
    draft: Option<&str>,
    output: &str,
) -> ReportGate {
    let report = report_gate(world, owner, lead);
    let mut exchange = director_exchange(input, draft.unwrap_or(output), Some(u64::from(attempt)));
    let records = exchange["emit"].as_array_mut().unwrap();
    let mut boundary = records
        .iter()
        .position(|event| event["record"]["type"] == "agent_end")
        .unwrap()
        + 1;
    if draft.is_some() {
        // Mirror the bridge's once-per-outer-run correction, not another
        // prompt. Pi appends one hidden entry, then starts a continuation
        // with no second user or origin edge and a new segment manifest.
        const REMINDER: &str = "Restate your final answer now, without doing more work. Begin with exactly one first line: Outcome: complete, Outcome: chat, or Outcome: blocked. Use complete for a finished work report, chat for an ordinary reply, or blocked when work cannot finish. Follow that line with a nonempty answer. Do not claim unfinished work is complete.";
        let at = records[boundary - 1]["record"]["messages"][1]["timestamp"]
            .as_u64()
            .unwrap();
        let assistant = json!({"role":"assistant","timestamp":at+2,"stopReason":"stop",
            "content":[{"type":"text","text":output}],"usage":{"input":10,"output":2}});
        let continuation = [
            json!({"record":{"type":"entry_appended","entry":{"type":"custom_message",
                "customType":"demi-project-report-correction","display":false,"content":REMINDER}}}),
            json!({"record":{"type":"agent_start"}}),
            json!({"record":{"type":"turn_start"}}),
            json!({"record":{"type":"message_start","message":assistant}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":output,"contentIndex":0}}}),
            json!({"record":{"type":"message_end","message":assistant}}),
            json!({"record":{"type":"turn_end","message":assistant,"toolResults":[]}}),
            json!({"record":{"type":"agent_end","willRetry":false,"messages":[assistant]}}),
        ];
        let count = continuation.len();
        records.splice(boundary..boundary, continuation);
        boundary += count;
    }
    records.splice(
        boundary..boundary,
        [
            json!({"wait":report.gate.path()}),
            report_marker(world, &report.authority, attempt, output),
        ],
    );
    world.expect_case("worker", vec![exchange]);
    report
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

fn checkpoints(owner: &mut Client, root: &str) -> Value {
    owner.ok("project.updateCheckpoints", json!({"directorId":root}))
}

// A paged response can be visible before the fold baseline is confirmed.
// Enter exactly once, only when this pair has an actionable heading.
fn selected_reply(tui: &TuiPty, heading: &str, reply: &str) -> bool {
    tui.screen_rows().windows(2).enumerate().any(|(y, pair)| {
        pair[0].trim().strip_prefix("│ ") == Some(heading)
            && pair[1].trim().strip_prefix("│ ") == Some(reply)
            && tui.selected_text(y, &pair[0], heading)
    })
}

#[test]
fn comma_finds_the_previous_reply_through_multiple_quiet_history_pages() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let earlier = "The first earlier reply.";
    let nearest = "The nearest earlier reply.";
    let latest = "The current reply.";
    let mut final_turn = pi_text_exchange("Load the long turn", latest);
    // Two entirely filtered pages, between the adjacent selectable replies.
    // These are fake records; the read tool is never executed.
    let tools = (0..610).flat_map(|i| {
        let id = format!("routine-{i}");
        [
            json!({"record":{"type":"tool_execution_start","toolCallId":id,
                "toolName":"read","args":{"path":"/fixture"}}}),
            json!({"record":{"type":"tool_execution_end","toolCallId":id,
                "toolName":"read","isError":false,"result":{"content":[{"type":"text","text":"routine"}]}}}),
        ]
    });
    final_turn["emit"]
        .as_array_mut()
        .unwrap()
        .splice(3..3, tools);
    world.expect_case(
        "director",
        vec![
            pi_text_exchange("Start the history", earlier),
            pi_text_exchange("Add another reply", nearest),
            final_turn,
        ],
    );
    for (prompt, reply) in [
        ("Start the history", earlier),
        ("Add another reply", nearest),
        ("Load the long turn", latest),
    ] {
        owner.ok("agents.send", json!({"id":root,"text":prompt}));
        settled_reply(&mut owner, &root, reply);
        owner.idle(&root);
    }
    let reply = message(&mut owner, &root, "agent_message_chunk", latest).unwrap();
    let newest_key = block_key("assistant", reply["messageId"].as_str().unwrap());
    let mut tui = TuiPty::spawn(&world, 14, 50, &[("TERM", "xterm-256color")]);
    show(&mut tui, latest);
    transcript_focus(&mut tui);
    assert!(!tui.shown(nearest));
    tui.send(b",");
    tui.wait_for("current reply selected", WAIT, |t| {
        selected_reply(t, "▾ director", latest)
    });
    assert!(
        !tui.shown(nearest),
        "the first comma selects the newest reply"
    );
    tui.key(b",");
    show(&mut tui, nearest);
    assert!(!block_is_read(
        &chat_state(&mut owner, &root, &newest_key),
        &newest_key
    ));
    // Verify the selected row, not just that an earlier page was painted.
    let full = owner.ok("transcript.get", json!({"id":root,"limit":1000}));
    let key = |text| {
        block_key(
            "assistant",
            full["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| &e["update"])
                .find(|u| u["content"]["text"] == text)
                .unwrap()["messageId"]
                .as_str()
                .unwrap(),
        )
    };
    let nearest_key = key(nearest);
    let earlier_key = key(earlier);
    tui.wait_for("nearest reply selected", WAIT, |t| {
        selected_reply(t, "▾ director", nearest)
    });
    // At 50×14 there are three header rows and an optional history notice.
    // Check the physical heading and body, not just the selection highlight.
    let at_top = |t: &TuiPty, reply: &str| {
        let rows = t.screen_rows();
        let top = 3 + usize::from(rows[3].contains("Start of history"));
        rows[top].contains("▾ director")
            && rows[top + 1].contains(reply)
            && selected_reply(t, "▾ director", reply)
    };
    tui.key(b".");
    tui.wait_for("final heading at the top of the transcript", WAIT, |t| {
        at_top(t, latest)
    });
    tui.key(b",");
    tui.wait_for("earlier heading back at the top", WAIT, |t| {
        at_top(t, nearest)
    });
    tui.key(b"\r");
    wait_block_read(&mut owner, &root, &nearest_key, true);
    assert!(!block_is_read(
        &chat_state(&mut owner, &root, &newest_key),
        &newest_key
    ));
    assert!(!block_is_read(
        &chat_state(&mut owner, &root, &earlier_key),
        &earlier_key
    ));
    tui.key(b",");
    show(&mut tui, earlier);
    tui.quit();
}

#[test]
fn updates_keeps_newer_report_when_two_clients_review_different_exact_excerpts() {
    let mut world = World::sandbox();
    enable_worker_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    spawn_lead(&world, &root, OTHER);

    let submit = |owner: &mut Client, turn, prompt, draft, reply: &str| {
        let input = delegated_input(&root, prompt);
        let gate = gate_report(&world, owner, &lead, turn, &input, draft, reply);
        let push = result_prompt(&lead, LEAD, turn, reply);
        let summary = format!("Noted Atlas turn {turn}.");
        declare_push(&world, &push, &summary, None);
        delegate(&world, &root, &lead, prompt);
        gate.release();
        settled_reply(owner, &root, &summary);
        settled_reply(owner, &lead, reply);
    };

    let first_body = "Staged settings are consistent.";
    let first_reply = format!("Outcome: complete\n{first_body}");
    submit(
        &mut owner,
        1,
        "Check the staged settings",
        None,
        &first_reply,
    );
    let first = checkpoints(&mut owner, &root);
    assert_eq!(first.as_array().unwrap().len(), 1);
    let first_id = first[0]["latest"].clone();
    let first_event = await_message(&mut owner, &lead, "agent_message_chunk", &first_reply);
    let first_key = block_key("assistant", first_event["messageId"].as_str().unwrap());
    let initial_block = chat_state(&mut owner, &lead, &first_key)["blocks"].clone();

    let mut tui = open_tui(&world);
    show(&mut tui, "Updates 1");
    // Opening a lead normally doesn't consume the project cutoff.
    choose_project(&mut tui, LEAD);
    show(&mut tui, first_body);
    assert_eq!(checkpoints(&mut owner, &root), first);
    assert_eq!(
        chat_state(&mut owner, &lead, &first_key)["blocks"],
        initial_block
    );

    submit(
        &mut owner,
        2,
        "Who owns the links?",
        None,
        "Outcome: chat\nLinks have an owner.",
    );
    show(&mut tui, "Links have an owner.");
    assert_eq!(checkpoints(&mut owner, &root), first);
    submit(
        &mut owner,
        3,
        "Check labels",
        None,
        "Outcome: blocked\nStill waiting on an export.",
    );
    show(&mut tui, "Still waiting on an export.");
    tui.key(OPEN_PROJECTS);
    tui.wait_for(
        "Desk shows the handoff alongside the earlier report",
        WAIT,
        |t| desk_page(t, DESK) && t.shown("Inbox · Update"),
    );
    assert_eq!(checkpoints(&mut owner, &root), first);
    submit(
        &mut owner,
        4,
        "Try the audit",
        Some("Export unavailable."),
        "The export is still unavailable.",
    );
    show(&mut tui, "Report missing");
    assert_eq!(checkpoints(&mut owner, &root), first);
    tui.key(ESC);

    tui.key(b" u");
    tui.wait_for(
        "only the first report despite three newer replies",
        WAIT,
        |t| desk_page(t, "Updates") && t.shown("Turn 1") && t.shown(first_body),
    );
    tui.key(b"\r");
    tui.wait_for("first client holds the exact old excerpt", WAIT, |t| {
        desk_page(t, "Updates / Atlas · Turn 1") && t.shown(first_body) && t.shown("l Lead & ack")
    });

    let latest_body = "The unique labels audit is complete.";
    let latest_reply = format!("Outcome: complete\n{latest_body}");
    submit(
        &mut owner,
        5,
        "Finish the labels audit",
        Some("The labels audit is done."),
        &latest_reply,
    );
    let mut watcher = open_tui(&world);
    show(&mut watcher, "Updates 1");
    watcher.key(b" u");
    watcher.wait_for(
        "second client can already see the newer report",
        WAIT,
        |t| desk_page(t, "Updates") && t.shown("Turn 5") && t.shown(latest_body),
    );
    let latest = checkpoints(&mut owner, &root);
    assert_eq!(latest.as_array().unwrap().len(), 1);
    assert_ne!(latest[0]["latest"], first_id);
    tui.collect(std::time::Duration::from_millis(50));
    assert!(tui.shown(first_body) && !tui.shown(latest_body));
    tui.key(b"l");
    wait_recipient(&mut tui, LEAD);
    // No matter when the first TUI refreshes its list, the identity it saw
    // must be the one written, never the second client's newer delivery.
    assert!(
        wait(|| {
            let current = checkpoints(&mut owner, &root);
            current.as_array().unwrap().len() == 1
                && current[0]["latest"] == latest[0]["latest"]
                && current[0]["checkpoint"] == first_id
        }),
        "opening the old excerpt must acknowledge only that report: {}",
        checkpoints(&mut owner, &root)
    );
    show(&mut tui, "Updates 1");
    assert_eq!(
        chat_state(&mut owner, &lead, &first_key)["blocks"],
        initial_block
    );

    watcher.key(b"\r");
    watcher.wait_for(
        "second client reviews the newest exact excerpt",
        WAIT,
        |t| {
            desk_page(t, "Updates / Atlas · Turn 5")
                && t.shown(latest_body)
                && t.shown("l Lead & ack")
        },
    );
    expand(&mut watcher, "l Lead & ack");
    wait_recipient(&mut watcher, LEAD);
    tui.wait_for(
        "other client's acknowledgment clears the badge",
        WAIT,
        |t| addressed_to(t, LEAD) && !t.shown("Updates 1"),
    );
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
    wait_new(&mut owner, &root, json!([lead]));
    assert!(
        recent_replies(&mut owner, &lead)
            .iter()
            .all(|item| item["seen"] == false)
    );
    assert!(tui.quit().success());
    assert!(watcher.quit().success());
}

#[test]
fn quiet_chat_folds_messages_and_preserves_composer_receipts_and_presentation() {
    let mut world = World::sandbox();
    enable_director_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);

    let root_prompt = "Summarize the release plan";
    let root_reply = "The release plan has two checked stages.";
    world.expect_case(
        "director",
        vec![director_exchange(root_prompt, root_reply, Some(1))],
    );

    let mut tui = open_tui(&world);
    composer_for(&tui, "director");
    send(&mut tui, root_prompt);
    let root_user = await_message(&mut owner, &root, "user_message_chunk", root_prompt);
    let root_response = settled_reply(&mut owner, &root, root_reply);
    let root_key = block_key("assistant", root_response["messageId"].as_str().unwrap());
    let user_key = block_key("user", root_user["messageId"].as_str().unwrap());
    show_presentation(&mut tui, "Quiet");
    show(&mut tui, root_reply);

    let general_draft = "A General follow-up that stays unsent.";
    tui.key(format!("i{general_draft}").as_bytes());
    show(&mut tui, general_draft);
    composer_for(&tui, "director");
    transcript_focus(&mut tui);
    tui.key(b","); // From an unselected transcript, comma picks the live-tail block.
    tui.wait_for("assistant expanded heading is selected", WAIT, |t| {
        selected_reply(t, "▾ director", root_reply)
    });
    tui.key(b"\r");
    tui.wait_for(
        "Enter folds and marks the selected assistant Read",
        WAIT,
        |t| t.shown("▸ director") && !t.shown(root_reply) && t.shown(general_draft),
    );
    wait_block_read(&mut owner, &root, &root_key, true);
    assert!(message(&mut owner, &root, "user_message_chunk", general_draft).is_none());

    tui.key(b"\r");
    tui.wait_for("Enter expands the selected assistant", WAIT, |t| {
        selected_reply(t, "▾ director", root_reply) && t.shown(general_draft)
    });
    wait_block_read(&mut owner, &root, &root_key, false);
    tui.key(b"\r");
    tui.wait_for("assistant can be folded Read again", WAIT, |t| {
        t.shown("▸ director") && !t.shown(root_reply)
    });
    wait_block_read(&mut owner, &root, &root_key, true);

    // Owner input has neither a marker nor a durable fold. Clicking it
    // does not write or change the adjacent assistant's folded state.
    tui.key(b" cl"); // Leave heading-aligned navigation to see the preceding prompt.
    show(&mut tui, root_prompt);
    assert!(!tui.shown("▸ You") && !tui.shown("▾ You"));
    expand(&mut tui, root_prompt);
    let state = chat_state(&mut owner, &root, &user_key);
    assert!(!block_is_read(&state, &user_key) && !block_is_unread(&state, &user_key));
    wait_block_read(&mut owner, &root, &root_key, true);
    // Simulate a fold left by the previous QA build. Both presentations must
    // ignore it, not mutate it on navigation or manufacture a lead receipt.
    owner.ok(
        "chat.setBlockSeen",
        json!({"id":root,"key":user_key,"seen":true}),
    );

    // Presentation belongs to the selected chat, not to a second reader.
    // The same recipient and single composer remain present through each view.
    transcript_focus(&mut tui);
    tui.key(b" v");
    show_presentation(&mut tui, "All");
    show(&mut tui, root_prompt);
    assert!(!tui.shown("▸ You") && !tui.shown("▾ You"));
    composer_for(&tui, "director");
    choose_project(&mut tui, LEAD);
    show_presentation(&mut tui, "Quiet");
    composer_for(&tui, LEAD);
    assert!(!tui.shown(general_draft));
    transcript_focus(&mut tui);
    tui.wait_for("Atlas's empty transcript is hydrated", WAIT, |t| {
        addressed_to(t, LEAD) && !t.shown("Refreshing transcript")
    });
    tui.key(b" v");
    show_presentation(&mut tui, "All");
    tui.key(b" v");
    show_presentation(&mut tui, "Quiet");

    // Leave an independently retained draft in Atlas, then leave the chat
    // before its exact result settles. The result in General cannot consume
    // the checkpoint or fold Atlas's source block.
    let lead_prompt = "Check release readiness";
    let lead_reply = "Atlas confirms the release is ready.";
    let lead_copy = "I will use Atlas's readiness finding.";
    let push = result_prompt(&lead, LEAD, 1, lead_reply);
    let input = delegated_input(&root, lead_prompt);
    let gate = gate_before_assistant(&world, "worker", pi_text_exchange(&input, lead_reply));
    declare_push(&world, &push, lead_copy, Some(2));
    choose_project(&mut tui, "director");
    show_presentation(&mut tui, "All");
    show(&mut tui, general_draft);
    composer_for(&tui, "director");
    choose_project(&mut tui, LEAD);
    show_presentation(&mut tui, "Quiet");
    composer_for(&tui, LEAD);
    delegate(&world, &root, &lead, lead_prompt);
    let finish = gate.wait_for_peer();
    await_message(&mut owner, &lead, "user_message_chunk", &input);
    let lead_draft = "An Atlas follow-up that stays unsent.";
    tui.key(format!("i{lead_draft}").as_bytes());
    show(&mut tui, lead_draft);
    transcript_focus(&mut tui);
    choose_project(&mut tui, "director");
    show_presentation(&mut tui, "All");
    show(&mut tui, general_draft);
    composer_for(&tui, "director");

    finish.release();
    let source = await_message(&mut owner, &root, "user_message_chunk", &push);
    let parent_response = settled_reply(&mut owner, &root, lead_copy);
    owner.idle(&root);
    assert_eq!(
        source["_meta"]["demi"]["projectResult"],
        json!({"rootId":root,"leadId":lead})
    );
    assert_eq!(
        parent_response["_meta"]["demi"]["projectReplyTo"],
        json!({"project":{"rootId":root,"leadId":lead},"sourceId":source["messageId"]})
    );
    let lead_response = await_message(&mut owner, &lead, "agent_message_chunk", lead_reply);
    owner.idle(&lead);
    let lead_key = block_key("assistant", lead_response["messageId"].as_str().unwrap());
    let updates = checkpoints(&mut owner, &root);
    assert_eq!(updates, json!([]));
    transcript_focus(&mut tui);
    tui.key(b" v");
    show_presentation(&mut tui, "Quiet");
    tui.wait_for(
        "ordinary project mail links to its lead without creating an Update",
        WAIT,
        |t| t.shown("Enter Lead · Atlas") && !t.shown(lead_reply) && t.shown(lead_copy),
    );
    let lead_state = chat_state(&mut owner, &lead, &lead_key);
    assert!(!block_is_read(&lead_state, &lead_key));
    assert!(!block_is_unread(&lead_state, &lead_key));

    // Fold only the director's parent copy. It is not an exact lead
    // settlement and cannot acknowledge Atlas's checkpoint. Go to the
    // live tail, then select its latest block rather than relying on an
    // earlier selection that Jump to latest cleared above.
    transcript_focus(&mut tui);
    tui.key(b" cl");
    tui.key(b",");
    tui.wait_for("director's parent reply is selected", WAIT, |t| {
        selected_reply(t, "▾ director · re Atlas", lead_copy)
    });
    tui.key(b"\r");
    tui.wait_for("parent copy collapses", WAIT, |t| {
        t.shown("▸ director · re Atlas") && !t.shown(lead_copy)
    });
    let parent_key = block_key("assistant", parent_response["messageId"].as_str().unwrap());
    wait_block_read(&mut owner, &root, &parent_key, true);
    assert_eq!(checkpoints(&mut owner, &root), updates);
    transcript_focus(&mut tui);
    tui.key(b" v");
    show_presentation(&mut tui, "All");

    // Opening Atlas changes neither the fold nor the legacy receipt.
    choose_project(&mut tui, LEAD);
    show_presentation(&mut tui, "Quiet");
    show(&mut tui, lead_reply);
    wait_reply_seen(&mut owner, &root, &lead, lead_reply, false);
    assert!(!block_is_read(
        &chat_state(&mut owner, &lead, &lead_key),
        &lead_key
    ));
    tui.wait_for("browsing leaves the reply expanded", WAIT, |t| {
        t.shown("▾ Atlas") && t.shown(lead_reply) && t.shown(lead_draft)
    });
    assert!(message(&mut owner, &lead, "user_message_chunk", lead_draft).is_none());

    // Enter collapses and expands the exact assistant. Neither changes the checkpoint.
    transcript_focus(&mut tui);
    tui.key(b",");
    tui.wait_for("Atlas's exact assistant block is selected", WAIT, |t| {
        selected_reply(t, "▾ Atlas", lead_reply)
    });
    tui.key(b"\r");
    tui.wait_for("explicit collapse hides Atlas's reply", WAIT, |t| {
        t.shown("▸ Atlas") && !t.shown(lead_reply) && t.shown(lead_draft)
    });
    wait_block_read(&mut owner, &lead, &lead_key, true);
    assert_eq!(checkpoints(&mut owner, &root), updates);
    tui.key(b"\r");
    tui.wait_for("explicit expand shows Atlas's reply", WAIT, |t| {
        t.shown("▾ Atlas") && t.shown(lead_reply) && t.shown(lead_draft)
    });
    wait_block_read(&mut owner, &lead, &lead_key, false);
    assert!(block_is_unread(
        &chat_state(&mut owner, &lead, &lead_key),
        &lead_key
    ));
    wait_reply_seen(&mut owner, &root, &lead, lead_reply, false);
    assert_eq!(checkpoints(&mut owner, &root), updates);

    // The composer draft, recipient, per-chat presentation, and exact fold keys
    // survive chat switches and a private daemon restart.
    transcript_focus(&mut tui);
    choose_project(&mut tui, "director");
    show_presentation(&mut tui, "All");
    show(&mut tui, general_draft);
    composer_for(&tui, "director");
    assert!(block_is_read(
        &chat_state(&mut owner, &root, &root_key),
        &root_key
    ));
    assert!(block_is_read(
        &chat_state(&mut owner, &root, &parent_key),
        &parent_key
    ));
    assert_eq!(checkpoints(&mut owner, &root), updates);

    tui.quit();
    world.restart();
    owner = world.client();
    let root_state = chat_state(&mut owner, &root, &root_key);
    let parent_state = chat_state(&mut owner, &root, &parent_key);
    let lead_state = chat_state(&mut owner, &lead, &lead_key);
    assert_eq!(root_state["allActivity"], true);
    assert_eq!(lead_state["allActivity"], false);
    assert!(block_is_read(&root_state, &root_key));
    assert!(block_is_read(&parent_state, &parent_key));
    assert!(!block_is_read(&lead_state, &lead_key));
    assert!(block_is_unread(&lead_state, &lead_key));
    wait_reply_seen(&mut owner, &root, &lead, lead_reply, false);
    assert_eq!(checkpoints(&mut owner, &root), updates);

    let mut restarted = open_tui(&world);
    show_presentation(&mut restarted, "All");
    show(&mut restarted, root_prompt);
    assert!(!restarted.shown("▸ You") && !restarted.shown("▾ You"));
    assert!(block_is_read(
        &chat_state(&mut owner, &root, &user_key),
        &user_key
    ));
    composer_for(&restarted, "director");
    choose_project(&mut restarted, LEAD);
    show_presentation(&mut restarted, "Quiet");
    show(&mut restarted, &format!("▾ {LEAD}"));
    show(&mut restarted, lead_reply);
    composer_for(&restarted, LEAD);
    choose_project(&mut restarted, "director");
    show_presentation(&mut restarted, "All");
    restarted.quit();
}

#[test]
fn dispatch_prompt_stays_open_while_clicking_exact_reply_markers_across_views() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let task = "▾ is ordinary text in this dispatch task.";
    let reply = "I completed the director's dispatch task.";
    let gate = gate_before_assistant(&world, "worker", pi_text_exchange(task, reply));
    let lead = world.agent_client(&root).id(
        "agents.spawn",
        json!({
            "role":"worker", "cwd":world.path("work"), "name":LEAD, "task":task
        }),
    );
    let finish = gate.wait_for_peer();
    let pushed = format!(
        "<agent-result id=\"{lead}\" name=\"{LEAD}\" turn=\"1\" status=\"done\">\n{reply}\n</agent-result>"
    );
    declare_push(&world, &pushed, "Thanks for the dispatch result.", None);
    let prompt = await_message(&mut owner, &lead, "user_message_chunk", task);
    assert_eq!(prompt["_meta"]["demi"]["origin"], "director");
    let task_key = block_key("user", prompt["messageId"].as_str().unwrap());
    finish.release();
    let response = settled_reply(&mut owner, &lead, reply);
    let reply_key = block_key("assistant", response["messageId"].as_str().unwrap());
    owner.idle(&root);

    let mut tui = open_tui(&world);
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
    choose_project(&mut tui, LEAD);
    show(&mut tui, reply);
    wait_reply_seen(&mut owner, &root, &lead, reply, false);
    show(&mut tui, "│ ▾ Atlas");
    show(&mut tui, task);
    expand(&mut tui, task); // "▾" in body text is not an indicator.
    expand(&mut tui, reply); // A body click selects but does not toggle.
    let task_state = chat_state(&mut owner, &lead, &task_key);
    assert!(!block_is_read(&task_state, &task_key) && !block_is_unread(&task_state, &task_key));
    assert!(tui.shown(reply));
    assert!(tui.screen_rows().iter().any(|row| row.trim() == "Director"));
    assert!(!tui.shown("▾ Director"));
    assert!(!block_is_read(
        &chat_state(&mut owner, &lead, &reply_key),
        &reply_key
    ));
    owner.ok(
        "chat.setBlockSeen",
        json!({"id":lead,"key":task_key,"seen":true}),
    );

    let draft = "An unsent draft for Atlas";
    tui.key(format!("i{draft}").as_bytes());
    show(&mut tui, draft);
    expand(&mut tui, "▾ Atlas");
    tui.wait_for("Quiet marker folds the exact reply", WAIT, |t| {
        t.shown("│ ▸ Atlas") && !t.shown(reply) && t.shown(task) && t.shown(draft)
    });
    wait_block_read(&mut owner, &lead, &reply_key, true);
    expand(&mut tui, "▸ Atlas");
    tui.wait_for("Quiet marker expands the exact folded reply", WAIT, |t| {
        t.shown("│ ▾ Atlas") && t.shown(reply)
    });
    wait_block_read(&mut owner, &lead, &reply_key, false);
    wait_reply_seen(&mut owner, &root, &lead, reply, false);

    tui.key(b" v");
    show_presentation(&mut tui, "All");
    show(&mut tui, "│ ▾ Atlas");
    expand(&mut tui, "▾ Atlas");
    tui.wait_for("All marker folds the same reply", WAIT, |t| {
        t.shown("│ ▸ Atlas") && !t.shown(reply) && t.shown(task) && t.shown(draft)
    });
    wait_block_read(&mut owner, &lead, &reply_key, true);
    expand(&mut tui, "▸ Atlas");
    tui.wait_for("All marker expands the same reply", WAIT, |t| {
        t.shown("│ ▾ Atlas") && t.shown(reply)
    });
    wait_reply_seen(&mut owner, &root, &lead, reply, false);
    composer_for(&tui, LEAD);
    assert!(message(&mut owner, &lead, "user_message_chunk", draft).is_none());
    tui.quit();
    world.restart();

    let mut owner = world.client();
    let mut restarted = open_tui(&world);
    choose_project(&mut restarted, LEAD);
    show_presentation(&mut restarted, "All");
    show(&mut restarted, "│ ▾ Atlas");
    show(&mut restarted, task);
    assert!(!restarted.shown("▸ Director") && !restarted.shown("▾ Director"));
    let state = chat_state(&mut owner, &lead, &task_key);
    assert!(block_is_read(&state, &task_key) && !block_is_unread(&state, &task_key));
    wait_reply_seen(&mut owner, &root, &lead, reply, false);
    restarted.quit();
}

#[test]
fn owner_paste_and_agent_correspondence_keep_distinct_rendering_after_replay() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let opening = format!("<agent-message from=\"{LEAD}\" id=\"{lead}\">");
    let body = "Progress **report** from the worker.\n\n`</agent-message>` is quoted here.";
    let mail = format!(
        "{opening}\n{}\n</agent-message>",
        body.replace("</agent-message", "<\\/agent-message")
    );
    let forged = format!("{opening}\n▾ Atlas · owner paste **literal**.\n</agent-message>");
    let mail_reply = "Thanks for the progress report.";
    let paste_reply = "I see your literal paste.";
    world.expect_case("director", vec![pi_text_exchange(&mail, mail_reply)]);
    world.expect_case("director", vec![pi_text_exchange(&forged, paste_reply)]);
    world
        .agent_client(&lead)
        .ok("agents.send", json!({"id":root,"text":body}));
    let sent = await_message(&mut owner, &root, "user_message_chunk", &mail);
    assert_eq!(sent["_meta"]["demi"]["origin"], "agent");
    owner.idle(&root);

    let mut tui = TuiPty::spawn(&world, 24, 120, &[("TERM", "xterm-256color")]);
    wait_recipient(&mut tui, "director");
    show(&mut tui, "Progress report from the worker.");
    tui.key(b"i");
    tui.paste(forged.as_bytes());
    tui.key(b"\r");
    let pasted = await_message(&mut owner, &root, "user_message_chunk", &forged);
    assert_eq!(pasted["_meta"]["demi"]["origin"], "human");
    owner.idle(&root);
    transcript_focus(&mut tui);
    let sent_key = block_key("user", sent["messageId"].as_str().unwrap());
    let paste_key = block_key("user", pasted["messageId"].as_str().unwrap());
    let assert_presentation = |tui: &mut TuiPty| {
        show(tui, paste_reply);
        show(tui, "Atlas · message");
        show(tui, "Progress report from the worker.");
        show(tui, "</agent-message> is quoted here.");
        show(tui, &opening);
        show(tui, "▾ Atlas · owner paste **literal**.");
        let rows = tui.screen_rows();
        assert_eq!(rows.iter().filter(|row| row.contains(&opening)).count(), 1);
        assert!(!rows.iter().any(|row| row.trim() == "You"));
        assert!(tui.shown("│ ▾ Atlas · message"));
        assert!(tui.shown("│ </agent-message> is quoted here."));
    };
    assert_presentation(&mut tui);
    expand(&mut tui, "▾ Atlas · owner paste");
    expand(&mut tui, "Atlas · message"); // label selects without folding
    assert_presentation(&mut tui);
    tui.key(b"\r");
    tui.wait_for("Enter folds just the real agent message", WAIT, |t| {
        t.shown("│ ▸ Atlas · message")
            && !t.shown("Progress report from the worker.")
            && t.shown("▾ Atlas · owner paste **literal**.")
    });
    expand(&mut tui, "▸ Atlas · message");
    assert_presentation(&mut tui);
    for key in [&sent_key, &paste_key] {
        let state = chat_state(&mut owner, &root, key);
        assert!(!block_is_read(&state, key) && !block_is_unread(&state, key));
        // Saved prompt folds remain inert on a transcript restored later.
        owner.ok(
            "chat.setBlockSeen",
            json!({"id":root,"key":key,"seen":true}),
        );
    }
    tui.key(b" v");
    show_presentation(&mut tui, "All");
    assert_presentation(&mut tui);
    expand(&mut tui, "▾ Atlas · message");
    show(&mut tui, "│ ▸ Atlas · message");
    tui.quit();
    world.restart();

    let mut tui = TuiPty::spawn(&world, 28, 54, &[("TERM", "xterm-256color")]);
    wait_recipient(&mut tui, "director");
    show_presentation(&mut tui, "All");
    show(&mut tui, "│ Progress report from the worker.");
    show(&mut tui, "│ ▾ Atlas · message");
    show(&mut tui, "▾ Atlas · owner paste **literal**.");
    expand(&mut tui, "▾ Atlas · message");
    tui.wait_for(
        "mouse folds replayed mail and keeps owner input visible",
        WAIT,
        |t| {
            t.shown("│ ▸ Atlas · message")
                && !t.shown("Progress report from the worker.")
                && t.shown("▾ Atlas · owner paste **literal**.")
        },
    );
    tui.key(b" v");
    show_presentation(&mut tui, "Quiet");
    show(&mut tui, "│ ▸ Atlas · message");
    tui.key(b"\r");
    show(&mut tui, "│ Progress report from the worker.");
    tui.key(b" v");
    show_presentation(&mut tui, "All");
    show(&mut tui, "│ Progress report from the worker.");
    tui.quit();
}

#[test]
fn local_agent_folds_target_each_live_message_even_when_the_sender_is_the_same() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let body_a = "First progress note.\n\nA detail about the first note.";
    let body_b =
        "Second progress note.\n\nAn appendix that needs room on a phone but must remain readable.";
    let mail_a =
        format!("<agent-message from=\"{LEAD}\" id=\"{lead}\">\n{body_a}\n</agent-message>");
    let mail_b =
        format!("<agent-message from=\"{LEAD}\" id=\"{lead}\">\n{body_b}\n</agent-message>");
    let gate = gate_before_assistant(
        &world,
        "director",
        pi_text_exchange(&mail_a, "Acknowledged the first note."),
    );
    let reply_b = "Acknowledged the appendix and saved a copy of the sample report.";
    world.expect_case("director", vec![pi_text_exchange(&mail_b, reply_b)]);
    let mut tui = TuiPty::spawn(&world, 24, 120, &[("TERM", "xterm-256color")]);
    wait_recipient(&mut tui, "director");
    show_presentation(&mut tui, "Quiet");
    world
        .agent_client(&lead)
        .ok("agents.send", json!({"id":root,"text":body_a}));
    let a = await_message(&mut owner, &root, "user_message_chunk", &mail_a);
    let assistant = gate.wait_for_peer();
    show(&mut tui, "│ First progress note.");
    show(&mut tui, "│ ▾ Atlas · message");
    assert!(!tui.shown("│ ▾ director"));
    expand(&mut tui, "▾ Atlas · message");
    tui.wait_for(
        "fold the live send before the assistant replies",
        WAIT,
        |t| t.shown("│ ▸ Atlas · message") && !t.shown("First progress note."),
    );
    assistant.release();
    owner.idle(&root);
    world
        .agent_client(&lead)
        .ok("agents.send", json!({"id":root,"text":body_b}));
    let b = await_message(&mut owner, &root, "user_message_chunk", &mail_b);
    assert_ne!(a["messageId"], b["messageId"]);
    show(&mut tui, reply_b);
    show(&mut tui, "│ ▸ Atlas · message");
    show(&mut tui, "│ ▾ Atlas · message");
    show(&mut tui, "│ Second progress note.");
    assert!(!tui.shown("First progress note."));
    let focused_heading = |t: &TuiPty, heading| {
        t.screen_rows()
            .iter()
            .enumerate()
            .any(|(y, row)| t.selected_text(y, row, heading))
    };
    tui.key(b"."); // first send -> adjacent assistant
    tui.wait_for("focus adjacent assistant", WAIT, |t| {
        focused_heading(t, "▾ director")
    });
    tui.key(b"."); // adjacent assistant -> second send, same label as the first
    tui.wait_for("focus the second send", WAIT, |t| {
        focused_heading(t, "▾ Atlas · message")
    });
    tui.key(b"\r");
    tui.wait_for("keyboard folds the second send", WAIT, |t| {
        !t.shown("Second progress note.") && t.shown("│ ▸ Atlas · message")
    });
    let (row, col) = screen_cell(&tui, "▸ Atlas · message");
    tui.key(format!("\x1b[<0;{col};{row}M").as_bytes());
    tui.resize(22, 40);
    show(&mut tui, "│ a copy of the sample report.");
    tui.key(format!("\x1b[<0;{col};{row}m").as_bytes());
    assert!(tui.shown("│ ▸ Atlas · message") && !tui.shown("Second progress note."));
    tui.key(b"\r");
    show(&mut tui, "│ Second progress note.");
    show(&mut tui, "│ phone but must remain readable.");
    assert!(!tui.shown("First progress note."));
    for msg in [a, b] {
        let key = block_key("user", msg["messageId"].as_str().unwrap());
        let state = chat_state(&mut owner, &root, &key);
        assert!(!block_is_read(&state, &key) && !block_is_unread(&state, &key));
    }
    tui.quit();
}

#[test]
fn opening_a_long_incoming_message_at_the_tail_keeps_its_heading_in_view() {
    let mut world = World::sandbox();
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let body = format!(
        "Start of the note.\n\n{}End of the note.",
        "A detail to read.\n\n".repeat(24)
    );
    let mail = format!("<agent-message from=\"{LEAD}\" id=\"{lead}\">\n{body}\n</agent-message>");
    let gate = gate_before_assistant(
        &world,
        "director",
        pi_text_exchange(&mail, "Thank you for the long note."),
    );
    let mut tui = TuiPty::spawn(&world, 22, 40, &[("TERM", "xterm-256color")]);
    wait_recipient(&mut tui, "director");
    world
        .agent_client(&lead)
        .ok("agents.send", json!({"id":root,"text":body}));
    let assistant = gate.wait_for_peer();
    show(&mut tui, "│ End of the note.");
    assert!(!tui.shown("│ Start of the note."));
    transcript_focus(&mut tui);
    tui.key(b",");
    show(&mut tui, "│ Start of the note.");
    show(&mut tui, "│ ▾ Atlas · message");
    for reopen_with_mouse in [true, false] {
        expand(&mut tui, "▾ Atlas · message");
        show(&mut tui, "│ ▸ Atlas · message");
        assert!(!tui.shown("│ Start of the note."));
        if reopen_with_mouse {
            expand(&mut tui, "▸ Atlas · message");
        } else {
            expand(&mut tui, "Atlas · message");
            tui.key(b"\r");
        }
        show(&mut tui, "│ ▾ Atlas · message");
        show(&mut tui, "│ Start of the note.");
        assert!(!tui.shown("│ End of the note."));
    }
    assistant.release();
    owner.idle(&root);
    tui.quit();
}

#[test]
fn quiet_lead_shows_a_verified_nested_wait_result_under_its_child() {
    let mut world = World::sandbox();
    enable_worker_witness(&mut world);
    world.start_daemon(&[]);
    let mut owner = world.client();
    let root = ensure_director(&mut owner);
    let lead = spawn_lead(&world, &root, LEAD);
    let child = spawn_lead(&world, &lead, "Reviewer");

    let lead_prompt = "Use the reviewer's release check";
    let lead_summary = "The release is ready after the review.";
    let child_prompt = "Check release readiness";
    let child_reply = "The release check passes.";
    let child_project = json!({"rootId":lead,"leadId":child});
    let parent_push = result_prompt(&lead, LEAD, 1, lead_summary);
    let director_summary = "The reviewer confirmed Atlas's release check.";
    declare_push(&world, &parent_push, director_summary, None);
    let child_input =
        format!("<agent-message from=\"{LEAD}\" id=\"{lead}\">\n{child_prompt}\n</agent-message>");
    let rendered = format!(
        "<agent-result id=\"{child}\" name=\"Reviewer\" turn=\"1\" status=\"done\">\n{child_reply}\n</agent-result>"
    );
    let digest = world
        .cmd("node")
        .args([
            "-e",
            "process.stdout.write(require('node:crypto').createHash('sha256').update(process.argv[1]).digest('hex'))",
            &rendered,
        ])
        .output()
        .expect("digest nested wait fixture using Node's standard library");
    assert!(digest.status.success());
    let digest = String::from_utf8(digest.stdout).unwrap();

    let child_tool_id = "nested-wait-1";
    let child_gate = world.pi_gate("wait on actual Reviewer result");
    let lead_input = delegated_input(&root, lead_prompt);
    let mut exchange = director_exchange(&lead_input, lead_summary, Some(1));
    let records = exchange["emit"].as_array_mut().unwrap();
    let assistant_start = records
        .iter()
        .position(|event| event["record"]["message"]["role"] == "assistant")
        .unwrap();
    let args = json!({"agent_ids":[child],"timeout_ms":0});
    let call = json!({"type":"toolCall","id":child_tool_id,"name":"wait","arguments":args});
    let at = records[assistant_start]["record"]["message"]["timestamp"]
        .as_u64()
        .unwrap();
    let tool_start =
        json!({"role":"assistant","timestamp":at-2,"stopReason":"pending","content":[]});
    let tool_turn =
        json!({"role":"assistant","timestamp":at-2,"stopReason":"toolUse","content":[call]});
    let result = json!({"content":[{"type":"text","text":rendered}]});
    let result_message = json!({"role":"toolResult","timestamp":at-1,"toolCallId":child_tool_id,
        "toolName":"wait","isError":false,"content":result["content"]});
    let marker = json!({"toolCallId":child_tool_id,"projectResult":child_project,"sha256":digest});
    records.splice(assistant_start..assistant_start, [
        json!({"record":{"type":"message_start","message":tool_start}}),
        json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":child_tool_id,"toolName":"wait","contentIndex":0}}}),
        json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_end","toolCall":call,"contentIndex":0}}}),
        json!({"record":{"type":"message_end","message":tool_turn}}),
        json!({"record":{"type":"tool_execution_start","toolName":"wait","toolCallId":child_tool_id,"args":args}}),
        json!({"wait":child_gate.path()}),
        json!({"record":{"type":"extension_ui_request","method":"setStatus","statusKey":"demi.project_wait.v1","statusText":marker.to_string()}}),
        json!({"record":{"type":"tool_execution_end","toolName":"wait","toolCallId":child_tool_id,"isError":false,"result":result}}),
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
    world.expect_case("worker", vec![exchange]);
    world.expect_prompt(&child_input, child_reply);

    let mut tui = open_tui(&world);
    choose_project(&mut tui, LEAD);
    show_presentation(&mut tui, "Quiet");
    composer_for(&tui, LEAD);
    tui.key(b"i"); // keep the composer, not the live transcript, focused
    delegate(&world, &root, &lead, lead_prompt);
    let finish = child_gate.wait_for_peer();
    await_message(&mut owner, &lead, "user_message_chunk", &lead_input);
    owner.until(&lead, "lead is inside the native wait tool", |row| {
        row["status"] == "tool"
    });

    let mut lead_owner = world.agent_client(&lead);
    lead_owner.ok("agents.send", json!({"id":child,"text":child_prompt}));
    await_message(&mut owner, &child, "user_message_chunk", &child_input);
    let child_response = await_message(&mut owner, &child, "agent_message_chunk", child_reply);
    assert!(child_response["messageId"].is_string());
    owner.idle(&child);
    let claimed = lead_owner.ok("agents.wait", json!({"ids":[child],"timeoutMs":0}));
    assert_eq!(claimed["projectResult"], child_project);
    assert_eq!(claimed["renderedResults"], rendered);
    assert!(claimed["ownerMessage"].is_null());
    assert_eq!(claimed["deliveries"].as_array().unwrap().len(), 1);
    finish.release();

    let parent_response = settled_reply(&mut owner, &lead, lead_summary);
    await_message(&mut owner, &root, "user_message_chunk", &parent_push);
    settled_reply(&mut owner, &root, director_summary);
    owner.idle(&root);
    let transcript = owner.transcript(&lead);
    let tool_source = transcript["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| &entry["update"])
        .find(|update| update["toolCallId"] == child_tool_id)
        .expect("normalized nested wait result");
    assert_eq!(tool_source["_meta"]["demi"]["projectResult"], child_project);
    assert!(parent_response["messageId"].is_string());
    wait_new(&mut owner, &root, json!([lead]));
    tui.wait_for(
        "Quiet lead shows the exact Reviewer child result and lead response",
        WAIT,
        |t| {
            presentation_shown(t, "Quiet")
                && source_label(t, "Reviewer")
                && t.shown(child_reply)
                && t.shown(&format!("{LEAD} · re Reviewer"))
                && t.shown(lead_summary)
        },
    );
    let key = block_key("child_tool", child_tool_id);
    show(&mut tui, "▾ Reviewer");
    // Leave Insert while keeping the composer focused. The marker click,
    // not a visit to the focused live tail, must make this explicit write.
    tui.key(ESC);
    expand(&mut tui, "▾ Reviewer");
    show(&mut tui, "▸ Reviewer");
    wait_block_read(&mut owner, &lead, &key, true);
    wait_new(&mut owner, &root, json!([lead]));
    world.ok(&["agent", "stop", &child]);
    world.ok(&["agent", "remove", &child]);
    let historical = format!("▸ Child {child}");
    show(&mut tui, &historical);
    assert!(!tui.shown(child_reply));
    wait_new(&mut owner, &root, json!([lead]));
    tui.quit();

    world.restart();
    let mut owner = world.client();
    wait_new(&mut owner, &root, json!([lead]));
    assert!(block_is_read(&chat_state(&mut owner, &lead, &key), &key));
    assert!(!block_is_read(&chat_state(&mut owner, &root, &key), &key));
    let mut tui = open_tui(&world);
    choose_project(&mut tui, LEAD);
    show(&mut tui, &historical);
    show(&mut tui, &format!("{LEAD} · re Child {child}"));
    assert!(!tui.shown(child_reply));
    tui.quit();
}

#[test]
fn quiet_general_compacts_verified_progress_without_becoming_the_lead_chat() {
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
    let push = result_prompt(&lead, LEAD, 1, &reply);
    let summary = "I will use the alignment in my plan.";
    let input = delegated_input(&root, lead_prompt);
    let finish = gate_before_assistant(&world, "worker", pi_text_exchange(&input, &reply));
    declare_push(&world, &push, summary, Some(1));

    let agenda_draft = "What goes in the agenda?";
    let mut tui = open_tui(&world);
    tui.key(format!("i{agenda_draft}").as_bytes());
    show(&mut tui, agenda_draft);
    transcript_focus(&mut tui);
    choose_project(&mut tui, LEAD);
    assert!(!tui.shown(agenda_draft));
    tui.key(format!("i{lead_prompt}").as_bytes());
    show(&mut tui, lead_prompt);
    transcript_focus(&mut tui);
    choose_project(&mut tui, "director");
    show(&mut tui, agenda_draft);
    assert!(!tui.shown(lead_prompt));
    choose_project(&mut tui, LEAD);
    show(&mut tui, lead_prompt);
    // Looking at a project retains an independent draft but is not permission
    // to send it. The director delegates the actual lead turn in this fixture.
    delegate(&world, &root, &lead, lead_prompt);
    let finish = finish.wait_for_peer();
    await_message(&mut owner, &lead, "user_message_chunk", &input);
    transcript_focus(&mut tui);
    choose_project(&mut tui, "director");
    // Release the result only after leaving Atlas: reading it in General is
    // not a receipt for a result seen in the actual lead conversation.
    finish.release();
    assert_project_exchange(&mut owner, &root, &lead, &push, summary);
    assert!(message(&mut owner, &root, "user_message_chunk", lead_prompt).is_none());
    assert!(message(&mut owner, &lead, "user_message_chunk", lead_prompt).is_none());
    tui.wait_for(
        "Atlas chat link and a separate, intact director summary",
        WAIT,
        |t| {
            presentation_shown(t, "Quiet")
                && t.shown("Enter Lead · Atlas")
                && !t.shown(head)
                && !t.shown(detail)
                && t.shown("director · re Atlas")
                && t.shown(summary)
        },
    );
    assert_eq!(checkpoints(&mut owner, &root), json!([]));

    let other_prompt = "Check rollout";
    let other_reply = "Rollout checklist complete.";
    let other_summary = "I will use the checklist for rollout.";
    let other_push = result_prompt(&other, OTHER, 1, other_reply);
    world.expect_prompt(&delegated_input(&root, other_prompt), other_reply);
    declare_push(&world, &other_push, other_summary, Some(2));
    delegate(&world, &root, &other, other_prompt);
    assert_project_exchange(&mut owner, &root, &other, &other_push, other_summary);
    tui.wait_for(
        "both lead links and their intact director replies",
        WAIT,
        |t| {
            t.shown("Enter Lead · Atlas")
                && t.shown("Enter Lead · Beacon")
                && !t.shown(detail)
                && !t.shown(other_reply)
                && t.shown("director · re Atlas")
                && t.shown("director · re Beacon")
        },
    );
    let before = owner.transcript(&root)["entries"].clone();
    let atlas_replies = recent_replies(&mut owner, &lead);
    let beacon_replies = recent_replies(&mut owner, &other);
    for replies in [&atlas_replies, &beacon_replies] {
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["seen"], false);
    }

    tui.key(b" v");
    tui.wait_for("All keeps original mail and director text", WAIT, |t| {
        presentation_shown(t, "All")
            && t.shown(LEAD)
            && t.shown(OTHER)
            && t.shown(head)
            && t.shown(summary)
            && t.shown(other_reply)
    });
    if !tui.shown(detail) {
        // All presents the original source as one raw block. Select
        // the Atlas source behind the two newest Beacon/Atlas reply rows,
        // then Enter once to collapse and again to expand it.
        transcript_focus(&mut tui);
        for _ in 0..4 {
            tui.key(b",");
        }
        tui.key(b"\r");
        tui.wait_for("raw Atlas source collapses", WAIT, |t| {
            t.shown("▸ Atlas") && !t.shown(detail)
        });
        tui.key(b"\r");
        tui.wait_for("raw Atlas source expands", WAIT, |t| {
            t.shown("▾ Atlas") && t.shown(detail)
        });
    }
    tui.key(b" v");
    tui.wait_for(
        "Quiet in General restores lead links and keeps the draft",
        WAIT,
        |t| {
            presentation_shown(t, "Quiet")
                && t.shown("Enter Lead · Atlas")
                && !t.shown(detail)
                && t.shown("director · re Atlas")
                && t.shown("director · re Beacon")
                && addressed_to(t, "director")
                && t.shown(agenda_draft)
        },
    );
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
    assert_eq!(owner.transcript(&root)["entries"], before);
    assert_eq!(recent_replies(&mut owner, &lead), atlas_replies);
    assert_eq!(recent_replies(&mut owner, &other), beacon_replies);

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
    assert_eq!(recent_replies(&mut owner, &lead), atlas_replies);
    assert_eq!(recent_replies(&mut owner, &other), beacon_replies);

    let source = message(&mut owner, &root, "user_message_chunk", &push).unwrap();
    let key = block_key("user", source["messageId"].as_str().unwrap());
    transcript_focus(&mut tui);
    tui.key(b" v");
    show_presentation(&mut tui, "All");
    tui.wait_for("Atlas's parent-side marker is ready", WAIT, |t| {
        t.shown("▾ Atlas")
    });
    expand(&mut tui, "▾ Atlas");
    wait_block_read(&mut owner, &root, &key, true);
    tui.key(b" v");
    show_presentation(&mut tui, "Quiet");
    show(&mut tui, "Enter Lead · Atlas");
    assert!(block_is_read(&chat_state(&mut owner, &root, &key), &key));
    let new = new_leads(&mut owner, &root);
    assert!(
        new == json!([lead, other]) || new == json!([other, lead]),
        "{new}"
    );
    world.ok(&["agent", "stop", &lead]);
    world.ok(&["agent", "remove", &lead]);
    let historical = format!("Child {lead}");
    let folded = format!("▸ {historical}");
    show(&mut tui, &folded);
    assert!(!tui.shown(detail));
    wait_new(&mut owner, &root, json!([other]));
    tui.quit();

    world.restart();
    let mut owner = world.client();
    let mut tui = open_tui(&world);
    show(&mut tui, &folded);
    show(&mut tui, &format!("director · re {historical}"));
    assert!(!tui.shown(detail));
    expand(&mut tui, &folded);
    show(&mut tui, detail);
    assert!(block_is_unread(&chat_state(&mut owner, &root, &key), &key));
    assert_eq!(recent_replies(&mut owner, &other), beacon_replies);
    tui.quit();
}

fn select_project_desk_row(tui: &mut TuiPty, row: &str) {
    select_desk_row(tui, DESK, row);
}

fn select_desk_row(tui: &mut TuiPty, page: &str, row: &str) {
    let mut positions = None;
    tui.wait_for(&format!("Desk row {row}"), WAIT, |t| {
        if !desk_page(t, page) {
            return false;
        }
        let lines = t.screen_rows();
        let rows = visible_desk_rows(page, &lines);
        positions = rows
            .iter()
            .position(|(selected, _, _)| *selected)
            .zip(rows.iter().position(|(_, label, _)| *label == row));
        positions.is_some()
    });
    let (from, to) = positions.unwrap();
    if from != to {
        let steps = vec![if to > from { b'j' } else { b'k' }; to.abs_diff(from)];
        tui.key(&steps);
    }
    tui.wait_for(&format!("Desk row {row} selected"), WAIT, |t| {
        desk_page(t, page)
            && visible_desk_rows(page, &t.screen_rows())
                .iter()
                .any(|(selected, label, _)| *selected && *label == row)
    });
}

fn choose_project(tui: &mut TuiPty, recipient: &str) {
    transcript_focus(tui);
    tui.key(OPEN_PROJECTS);
    select_project_desk_row(
        tui,
        if recipient == "director" {
            "General"
        } else {
            recipient
        },
    );
    tui.key(b"\r");
    if recipient != "director" {
        let overview = format!("{recipient} / Overview");
        tui.wait_for(&overview, WAIT, |t| desk_page(t, &overview));
        tui.key(b" pl"); // Look, not Work directly.
    }
    wait_recipient(tui, recipient);
}

fn source_label(tui: &TuiPty, name: &str) -> bool {
    // The source name must be visible independently of the director's label.
    // Arrows are explicit fold prefixes; don't match prose or a `re`
    // attribution containing the same name.
    tui.screen_rows().iter().any(|row| {
        let label = row
            .trim()
            .trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '·' && ch != ' ')
            .trim();
        label == name || label == format!("▸ {name}") || label == format!("▾ {name}")
    })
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
    world.expect_prompt(&delegated_input(&root, prompt_a), reply_a);
    world.expect_prompt(&delegated_input(&root, prompt_b), reply_b);
    let mixed = [
        result_prompt(&lead, LEAD, 1, reply_a),
        result_prompt(&other, OTHER, 1, reply_b),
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
    delegate(&world, &root, &lead, prompt_a);
    wait_new(&mut owner, &root, json!([lead]));
    delegate(&world, &root, &other, prompt_b);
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
    assert!(presentation_shown(&tui, "Quiet"));
    assert!(!tui.shown("director · re "));
    assert!(!source_label(&tui, LEAD) && !source_label(&tui, OTHER));

    // A real bracketed paste from the owner's composer can look exactly like
    // an agent result. A complete Pi run witness doesn't make it a relay.
    let pasted_body = "This text was pasted by the owner.";
    let pasted = result_prompt(&lead, LEAD, 2, pasted_body);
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
    let raw = result_prompt(&lead, LEAD, 2, raw_reply);
    let raw_summary = "The inventory is in my notes.";
    world.expect_prompt(&delegated_input(&root, raw_prompt), raw_reply);
    declare_push(&world, &raw, raw_summary, None);
    delegate(&world, &root, &lead, raw_prompt);
    let entry = await_message(&mut owner, &root, "user_message_chunk", &raw);
    assert!(entry["_meta"]["demi"]["projectResult"].is_null());
    assert_unattributed(&mut owner, &root, raw_summary);
    show(&mut tui, raw_summary);
    show(&mut tui, raw_reply);
    assert!(!tui.shown("director · re ") && !source_label(&tui, LEAD));
    wait_new(&mut owner, &root, json!(ids));
    let replies = recent_replies(&mut owner, &lead);
    assert_eq!(replies.len(), 2);
    assert!(replies.iter().all(|item| item["seen"] == false));
    tui.quit();
}

#[test]
fn quiet_general_links_wait_result_to_the_lead_without_hiding_the_owner_exchange() {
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
    let rendered = result_prompt(&lead, LEAD, 1, &reply);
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
    world.expect_prompt(&delegated_input(&root, lead_prompt), &reply);
    delegate(&world, &root, &lead, lead_prompt);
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
        "Atlas chat link and the owner's complete prompt/reply",
        WAIT,
        |t| {
            presentation_shown(t, "Quiet")
                && t.shown("Enter Lead · Atlas")
                && !t.shown(head)
                && !t.shown(detail)
                && t.shown(prompt)
                && t.shown("director · re Atlas")
                && t.shown(summary)
        },
    );
    let key = block_key("child_tool", tool_id);
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
    expand(&mut tui, "Enter Lead · Atlas");
    tui.key(b"\r");
    wait_recipient(&mut tui, LEAD);
    show(&mut tui, detail);
    assert!(!desk_page(&tui, "Updates"));
    choose_project(&mut tui, "director");
    show(&mut tui, "Enter Lead · Atlas");
    let state = chat_state(&mut owner, &root, &key);
    assert!(!block_is_read(&state, &key) && !block_is_unread(&state, &key));
    assert_eq!(checkpoints(&mut owner, &root), json!([]));
    wait_new(&mut owner, &root, json!([lead]));
    tui.key(b" v");
    show_presentation(&mut tui, "All");
    let result_heading = "▾ Atlas · wait result";
    show(&mut tui, result_heading);
    show(&mut tui, "wait ✓");
    let rows = tui.screen_rows();
    let chrome = rows.iter().position(|row| row.contains("wait ✓")).unwrap();
    assert!(!rows[chrome].contains("▾") && !rows[chrome].contains(head));
    assert!(rows[chrome + 1].contains(result_heading));
    assert!(!tui.shown(detail));
    expand(&mut tui, "wait ✓");
    show(&mut tui, detail);
    let state = chat_state(&mut owner, &root, &key);
    assert!(!block_is_read(&state, &key) && !block_is_unread(&state, &key));
    expand(&mut tui, result_heading);
    wait_block_read(&mut owner, &root, &key, true);
    show(&mut tui, "▸ Atlas · wait result");
    assert!(tui.shown("wait ✓") && !tui.shown(head) && !tui.shown(detail));
    wait_new(&mut owner, &root, json!([lead]));
    expand(&mut tui, "▸ Atlas · wait result");
    wait_block_read(&mut owner, &root, &key, false);
    show(&mut tui, detail);
    expand(&mut tui, "wait ✓");
    tui.wait_for(
        "wait chrome collapses without marking the result",
        WAIT,
        |t| t.shown(result_heading) && !t.shown(detail),
    );
    wait_new(&mut owner, &root, json!([lead]));
    world.ok(&["agent", "stop", &lead]);
    world.ok(&["agent", "remove", &lead]);
    let historical = format!("Child {lead}");
    let result_heading = format!("▾ {historical} · wait result");
    let folded = format!("▸ {historical} · wait result");
    show(&mut tui, &result_heading);
    expand(&mut tui, &result_heading);
    wait_block_read(&mut owner, &root, &key, true);
    show(&mut tui, &folded);
    wait_new(&mut owner, &root, json!([]));
    tui.quit();
    world.restart();

    let mut tui = open_tui(&world);
    let mut owner = world.client();
    show_presentation(&mut tui, "All");
    show(&mut tui, &folded);
    show(&mut tui, "wait ✓");
    show(&mut tui, &format!("director · re {historical}"));
    assert!(!tui.shown(detail));
    expand(&mut tui, &folded);
    wait_block_read(&mut owner, &root, &key, false);
    show(&mut tui, &result_heading);
    wait_new(&mut owner, &root, json!([]));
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
    let unwitnessed_id = "ordinary-wait";
    let wait_call = json!({"type":"toolCall","id":unwitnessed_id,"name":"wait","arguments":{}});
    let unwitnessed = "This wait has mixed, unwitnessed output.";
    let second_wait_part = "Second tool output stays inspectable.";
    let wait_result = json!({"content":[
        {"type":"text","text":unwitnessed},
        {"type":"text","text":second_wait_part}
    ]});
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
            json!({"record":{"type":"message_start","message":{"role":"assistant"}}}),
            json!({"record":{"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":unwitnessed_id,"toolName":"wait"}}}),
            json!({"record":{"type":"message_end","message":{"role":"assistant","stopReason":"toolUse","content":[wait_call]}}}),
            json!({"record":{"type":"tool_execution_start","toolCallId":unwitnessed_id,"toolName":"wait","args":{}}}),
            json!({"record":{"type":"tool_execution_end","toolCallId":unwitnessed_id,"toolName":"wait","isError":false,"result":wait_result}}),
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
        "Quiet in General hides native activity with no mail",
        WAIT,
        |t| {
            presentation_shown(t, "Quiet") && t.shown(prompt) && !t.shown(thought) && !t.shown(file)
        },
    );
    let draft = "Draft v kept";
    tui.key(format!("i{draft}").as_bytes());
    tui.wait_for("Insert types Space and v literally", WAIT, |t| {
        presentation_shown(t, "Quiet") && t.shown(draft) && t.footer().contains("INSERT")
    });
    tui.key(ESC);
    tui.wait_for("focused Normal composer", WAIT, |t| {
        t.footer().contains("NORMAL")
    });
    tui.key(b"v");
    tui.wait_for("plain v selects without changing Quiet", WAIT, |t| {
        presentation_shown(t, "Quiet") && t.footer().contains("SELECT")
    });
    tui.key(ESC);
    tui.wait_for("Select returns to Normal", WAIT, |t| {
        t.footer().contains("NORMAL")
    });
    tui.key(b" v");
    tui.wait_for(
        "composer Space v reveals native activity without leaving Normal",
        WAIT,
        |t| {
            presentation_shown(t, "All")
                && t.shown(thought)
                && t.shown(file)
                && t.shown(draft)
                && t.footer().contains("NORMAL")
        },
    );
    expand(&mut tui, file);
    show(&mut tui, output);
    show(&mut tui, "wait ✓");
    assert!(
        !tui.shown("▾ wait") && !tui.shown("▸ wait") && !tui.shown("· wait result"),
        "an unwitnessed wait must only have native tool controls"
    );
    expand(&mut tui, "wait ✓");
    show(&mut tui, second_wait_part);
    let key = block_key("child_tool", unwitnessed_id);
    let state = chat_state(&mut owner, &root, &key);
    assert!(!block_is_read(&state, &key) && !block_is_unread(&state, &key));
    transcript_focus(&mut tui);
    tui.key(b" v");
    tui.wait_for(
        "transcript Space v hides the expanded tool and thought without touching the draft",
        WAIT,
        |t| {
            presentation_shown(t, "Quiet")
                && t.shown(prompt)
                && !t.shown(thought)
                && !t.shown(file)
                && !t.shown(output)
                && t.shown(draft)
        },
    );
    assert_eq!(owner.transcript(&root)["entries"], before);
    wait_new(&mut owner, &root, json!([]));
    tui.quit();
}
