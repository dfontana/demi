use demi_adapters::command::{HarnessCommand, SendMode};
use demi_adapters::driver::{ReportWitness, Settlement};
use demi_adapters::pi::{Decoded, PiCodec};
use demi_protocol::acp::SessionUpdate;
use demi_protocol::agent::ReportOutcome;
use demi_protocol::authority::{ProjectAuthority, ProjectHandler};
use demi_protocol::delivery::TurnStatus;
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::Timestamp;
use demi_protocol::meta::{DemiMeta, Origin, ProjectResultProvenance};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[path = "pi_project_report/compaction.rs"]
mod compaction;
#[path = "pi_project_report/metadata.rs"]
mod metadata;

const EPOCH: &str = "report-fixture";
const PROMPT: &str = "Finish integrating the patch";
const FINISHED: &str = "Outcome: complete\nFixed the bug.";
const CORRECTION: &str = "Restate your final answer now, without doing more work. Begin with exactly one first line: Outcome: complete, Outcome: chat, or Outcome: blocked. Use complete for a finished work report, chat for an ordinary reply, or blocked when work cannot finish. Follow that line with a nonempty answer. Do not claim unfinished work is complete.";

fn out(c: &mut PiCodec, r: Value) -> Vec<Decoded> {
    c.decode(r.to_string().as_bytes(), Timestamp(2))
        .into_iter()
        .filter(|out| !matches!(out, Decoded::Review(_)))
        .collect()
}

fn set_status(key: &str, body: Value) -> Value {
    json!({"type":"extension_ui_request","method":"setStatus","statusKey":key,"statusText":body.to_string()})
}

fn origin(c: &mut PiCodec, kind: &str, attempt: u32) {
    assert!(
        out(
            c,
            set_status(
                "demi.project_origin.v1",
                json!({"kind":kind,"epoch":EPOCH,"attempt":attempt})
            )
        )
        .is_empty()
    );
}

fn authority() -> ProjectAuthority {
    ProjectAuthority {
        lead_id: "lead".into(),
        director_id: "director".into(),
        revision: 7,
        handler: ProjectHandler::Owner,
    }
}

fn report_body(attempt: u32, text: &str) -> Value {
    let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
    json!({"epoch":EPOCH,"attempt":attempt,"authority":authority(),"digest":digest})
}

fn report(c: &mut PiCodec, body: Value) {
    assert!(out(c, set_status("demi.project_report.v1", body)).is_empty());
}

fn input(c: &mut PiCodec, text: &str) -> String {
    submit(
        c,
        &HarnessCommand::Send {
            text: text.into(),
            mode: SendMode::FollowUp,
            origin: Origin::Human,
        },
    )
}

fn submit(c: &mut PiCodec, command: &HarnessCommand) -> String {
    let encoded = c.encode_with_responses(command).unwrap();
    c.decode_input(encoded.lines[0].as_bytes(), Timestamp(1));
    encoded.response_ids[0].clone()
}

fn opening(c: &mut PiCodec, attempt: u32, disposition: &str) -> Value {
    let id = input(c, PROMPT);
    begin(c, attempt, disposition, &id, PROMPT)
}

fn begin(c: &mut PiCodec, attempt: u32, disposition: &str, id: &str, text: &str) -> Value {
    begin_with_events(c, attempt, disposition, id, text).0
}

fn begin_with_events(
    c: &mut PiCodec,
    attempt: u32,
    disposition: &str,
    id: &str,
    text: &str,
) -> (Value, Vec<Decoded>) {
    origin(c, "prepared", attempt);
    out(
        c,
        json!({"type":"response","id":id,"command":"prompt","success":true,"data":{"disposition":disposition}}),
    );
    origin(c, "running", attempt);
    start(c);
    let user = json!({"role":"user","timestamp":attempt,"content":[{"type":"text","text":text}]});
    out(c, json!({"type":"message_start","message":user}));
    let events = out(c, json!({"type":"message_end","message":user}));
    (user, events)
}

fn ready() -> PiCodec {
    let mut c = PiCodec::new("lead".into(), 4, "session", "/repo");
    origin(&mut c, "ready", 0);
    c
}

fn start(c: &mut PiCodec) {
    out(c, json!({"type":"agent_start"}));
    out(c, json!({"type":"turn_start"}));
}

fn stream(c: &mut PiCodec, timestamp: u64, stop: &str, blocks: &[&str]) -> Value {
    let mut content = vec![json!({"type":"thinking","thinking":"not report text"})];
    out(
        c,
        json!({"type":"message_start","message":{"role":"assistant","timestamp":timestamp,"content":[]}}),
    );
    for text in blocks {
        out(
            c,
            json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":text}}),
        );
        content.push(json!({"type":"text","text":text}));
    }
    let assistant =
        json!({"role":"assistant","timestamp":timestamp,"content":content,"stopReason":stop});
    out(c, json!({"type":"message_end","message":assistant}));
    out(
        c,
        json!({"type":"turn_end","message":assistant,"toolResults":[]}),
    );
    assistant
}

fn manifest(c: &mut PiCodec, messages: &[Value], will_retry: bool) {
    assert!(
        out(
            c,
            json!({"type":"agent_end","messages":messages,"willRetry":will_retry})
        )
        .is_empty()
    );
}

fn settle(c: &mut PiCodec, aborted: Option<bool>) -> Settlement {
    let mut r = json!({"type":"agent_settled"});
    if let Some(aborted) = aborted {
        r["aborted"] = json!(aborted);
    }
    let settlements: Vec<_> = out(c, r)
        .into_iter()
        .filter_map(|output| match output {
            Decoded::Settled(s) => Some(s),
            _ => None,
        })
        .collect();
    let [settlement] = <[_; 1]>::try_from(settlements).unwrap();
    settlement
}

#[test]
fn exact_witnessed_text_is_unchanged_and_outcome_is_classified() {
    for (blocks, outcome) in [
        (
            &["Outcome: complete\r", "", "Élan 🍵\n  "][..],
            ReportOutcome::Complete,
        ),
        (&["Outcome: chat\nHere is the answer."], ReportOutcome::Chat),
        (
            &["Outcome: blocked", "Waiting for credentials."],
            ReportOutcome::Blocked,
        ),
        (&["Outcome: complete", " \t"], ReportOutcome::Missing),
        (
            &[" Outcome: complete\nNot an exact header."],
            ReportOutcome::Missing,
        ),
        (&[][..], ReportOutcome::Missing),
    ] {
        let mut c = ready();
        let user = opening(&mut c, 1, "started");
        let assistant = stream(&mut c, 101, "stop", blocks);
        manifest(&mut c, &[user, assistant], false);
        let expected = blocks.join("\n");
        report(&mut c, report_body(1, &expected));
        origin(&mut c, "settled", 1);
        let settlement = settle(&mut c, Some(false));
        assert_eq!(settlement.status, TurnStatus::Done);
        assert_eq!(settlement.text, expected);
        assert_eq!(settlement.source_message_id.as_deref(), Some("L4m2"));
        assert_eq!(
            settlement.report,
            Some(ReportWitness {
                authority: authority(),
                outcome
            })
        );
    }
}

fn correction(c: &mut PiCodec, content: &str) {
    out(
        c,
        json!({"type":"entry_appended","entry":{"type":"custom_message","customType":"demi-project-report-correction","display":false,"content":content,"id":"draft"}}),
    );
}

#[test]
fn one_context_only_correction_stays_inside_the_original_settlement() {
    for (scenario, expected) in [
        ("corrected", Some(ReportOutcome::Complete)),
        ("still missing", Some(ReportOutcome::Missing)),
        ("changed reminder", None),
        ("unmarked continuation", None),
        ("second correction", None),
        ("corrected a valid outcome", None),
        ("extra user", None),
        ("late input", None),
        ("stale first marker", None),
    ] {
        let mut c = ready();
        let user = opening(&mut c, 1, "started");
        let first = if scenario == "corrected a valid outcome" {
            FINISHED
        } else {
            "Unclassified reply"
        };
        let assistant = stream(&mut c, 101, "stop", &[first]);
        manifest(&mut c, &[user.clone(), assistant], false);
        match scenario {
            "changed reminder" => correction(&mut c, "different text"),
            "unmarked continuation" => {}
            _ => correction(&mut c, CORRECTION),
        }
        start(&mut c);
        let mut messages = vec![];
        if scenario == "extra user" {
            out(&mut c, json!({"type":"message_start","message":user}));
            out(&mut c, json!({"type":"message_end","message":user}));
            messages.push(user);
        }
        if scenario == "second correction" {
            let intermediate = stream(&mut c, 102, "stop", &["Still malformed"]);
            manifest(&mut c, &[intermediate], false);
            correction(&mut c, CORRECTION);
            start(&mut c);
        }
        let final_text = if scenario == "still missing" {
            "No header again"
        } else {
            FINISHED
        };
        messages.push(stream(&mut c, 103, "stop", &[final_text]));
        manifest(&mut c, &messages, false);
        let marked_text = if scenario == "stale first marker" {
            first
        } else {
            final_text
        };
        report(&mut c, report_body(1, marked_text));
        if scenario == "late input" {
            input(&mut c, "Stop, new instructions");
        }
        origin(&mut c, "settled", 1);
        let settlement = settle(&mut c, Some(false));
        assert_eq!(settlement.text, final_text, "{scenario}");
        assert_eq!(settlement.status, TurnStatus::Done, "{scenario}");
        assert_eq!(
            settlement.report.map(|report| report.outcome),
            expected,
            "{scenario}"
        );
    }
}

#[test]
fn marker_must_bind_the_intact_successful_current_run() {
    for scenario in [
        "queued opening",
        "previous attempt",
        "changed epoch",
        "wrong lead",
        "lead is director",
        "empty director",
        "wrong digest",
        "duplicate",
        "malformed",
        "missing",
        "late marker",
        "late input",
        "missing origin settle",
        "history gap",
        "oversized",
        "changed manifest",
        "retry",
        "length stop",
        "provider error",
        "aborted",
        "missing aborted flag",
    ] {
        let mut c = ready();
        let user = opening(
            &mut c,
            1,
            if scenario == "queued opening" {
                "queued"
            } else {
                "started"
            },
        );
        let stop = match scenario {
            "length stop" => "length",
            "provider error" => "error",
            _ => "stop",
        };
        let mut assistant = stream(&mut c, 101, stop, &[FINISHED]);
        if scenario == "changed manifest" {
            // Same concatenated text, but different blocks and display text.
            assistant["content"] = json!([
                {"type":"text","text":"Outcome: complete\n"},
                {"type":"text","text":"Fixed the bug."}
            ]);
        }
        manifest(&mut c, &[user, assistant], scenario == "retry");
        let mut body = report_body(1, FINISHED);
        match scenario {
            "previous attempt" => body["attempt"] = json!(0),
            "changed epoch" => body["epoch"] = json!("previous-epoch"),
            "wrong lead" => body["authority"]["leadId"] = json!("not-lead"),
            "lead is director" => body["authority"]["directorId"] = json!("lead"),
            "empty director" => body["authority"]["directorId"] = json!(""),
            "wrong digest" => body["digest"] = json!("bad-digest"),
            "malformed" => body["authority"]["revision"] = json!("7"),
            "late marker" => origin(&mut c, "settled", 1),
            _ => {}
        }
        if scenario != "missing" {
            report(&mut c, body.clone());
        }
        match scenario {
            "duplicate" => report(&mut c, body),
            "late input" => {
                input(&mut c, PROMPT);
            }
            "history gap" => c.history_gap(),
            "oversized" => {
                c.decode_oversized(br#"{"type":"agent_end""#, 9_000_000, Timestamp(2));
            }
            _ => {}
        }
        if !matches!(scenario, "late marker" | "missing origin settle") {
            origin(&mut c, "settled", 1);
        }
        let aborted = match scenario {
            "aborted" => Some(true),
            "missing aborted flag" => None,
            _ => Some(false),
        };
        let settlement = settle(&mut c, aborted);
        assert_eq!(settlement.text, FINISHED, "{scenario}");
        assert_eq!(settlement.report, None, "{scenario}");
        let legacy = match scenario {
            "aborted" => TurnStatus::Aborted,
            "provider error" => TurnStatus::Error,
            _ => TurnStatus::Done,
        };
        assert_eq!(settlement.status, legacy, "{scenario}");
    }
}

#[test]
fn pushed_child_result_can_start_an_integration_report_without_losing_reply_provenance() {
    let mut c = ready();
    let child = ProjectResultProvenance {
        root_id: "lead".into(),
        lead_id: "child".into(),
    };
    let text = "<agent-result>Patch ready</agent-result>";
    let id = submit(
        &mut c,
        &HarnessCommand::DeliverProjectResult {
            text: text.into(),
            provenance: child.clone(),
        },
    );
    let user = begin(&mut c, 1, "started", &id, text);
    let assistant = stream(&mut c, 101, "stop", &[FINISHED]);
    manifest(&mut c, &[user, assistant], false);
    report(&mut c, report_body(1, FINISHED));
    origin(&mut c, "settled", 1);
    let output = out(&mut c, json!({"type":"agent_settled","aborted":false}));
    assert!(
        output
            .iter()
            .any(|record| matches!(record, Decoded::Settled(s) if
                s.report.as_ref().map(|report| report.outcome) == Some(ReportOutcome::Complete)
            ))
    );
    assert!(output.iter().any(|record| matches!(record,
        Decoded::Event(AgentEvent::Update(SessionUpdate::AgentMessageChunk(chunk))) if
        DemiMeta::read(chunk.meta.as_ref()).project_reply_to.is_some_and(|context|
            context.project == child && context.source_id == "L4u1"
        )
    )));
}

#[test]
fn report_can_follow_a_completed_result_tool_turn() {
    let mut c = ready();
    let user = opening(&mut c, 1, "started");
    let tool = json!({"role":"assistant","timestamp":101,"stopReason":"toolUse","content":[
        {"type":"toolCall","id":"child-read","name":"result","arguments":{}}
    ]});
    let result = json!({"role":"toolResult","timestamp":102,"toolCallId":"child-read","toolName":"result","content":[
        {"type":"text","text":"Child patch is ready"}
    ]});
    for message in [&tool, &result] {
        out(&mut c, json!({"type":"message_start","message":message}));
        out(&mut c, json!({"type":"message_end","message":message}));
    }
    out(
        &mut c,
        json!({"type":"turn_end","message":tool,"toolResults":[result]}),
    );
    out(&mut c, json!({"type":"turn_start"}));
    let assistant = stream(&mut c, 103, "stop", &[FINISHED]);
    manifest(&mut c, &[user, tool, result, assistant], false);
    report(&mut c, report_body(1, FINISHED));
    origin(&mut c, "settled", 1);
    assert_eq!(
        settle(&mut c, Some(false)).report.unwrap().outcome,
        ReportOutcome::Complete
    );
}

const STEER1: &str = "Check the integration result.";
const STEER2: &str = "Include the verification in your report.";

fn steer_input(c: &mut PiCodec, text: &str, origin: Origin) -> Value {
    let encoded = c
        .encode_with_responses(&HarnessCommand::Send {
            text: text.into(),
            mode: SendMode::Steer,
            origin,
        })
        .unwrap();
    serde_json::from_str(&encoded.lines[0]).unwrap()
}

fn attachment_input(c: &mut PiCodec) -> Value {
    let encoded = c
        .encode_with_responses(&HarnessCommand::SendIdle {
            text: "Check sample\n\nAttached files (local paths):\n- \"/cache/sample.txt\"".into(),
            origin: Origin::Human,
            attachment_prompt_excerpt: "Check sample".into(),
        })
        .unwrap();
    serde_json::from_str(&encoded.lines[0]).unwrap()
}

#[test]
fn only_a_started_idle_attachment_can_open_a_fresh_report() {
    for case in [
        "idle",
        "early",
        "queued",
        "absent",
        "empty",
        "wrong origin",
        "mixed meta",
        "mixed input",
        "streamed",
        "null mode",
        "changed opening",
        "command",
    ] {
        let mut c = PiCodec::new("lead".into(), 4, "session", "/repo");
        if case != "early" {
            origin(&mut c, "ready", 0);
        }
        let mut prompt = attachment_input(&mut c);
        assert!(prompt.get("streamingBehavior").is_none());
        let meta = &mut prompt["_meta"]["demi"];
        match case {
            "absent" => {
                meta.as_object_mut()
                    .unwrap()
                    .remove("attachmentPromptExcerpt");
            }
            "empty" => meta["attachmentPromptExcerpt"] = json!(""),
            "wrong origin" => meta["origin"] = json!("director"),
            "mixed meta" => meta["other"] = json!(true),
            "mixed input" => prompt["images"] = json!([]),
            "streamed" => prompt["streamingBehavior"] = json!("steer"),
            "null mode" => prompt["streamingBehavior"] = Value::Null,
            "command" => prompt["message"] = json!("!echo do not run"),
            _ => {}
        }
        record_input(&mut c, &prompt);
        if case == "early" {
            origin(&mut c, "ready", 0);
        }
        let disposition = if case == "queued" {
            "queued"
        } else {
            "started"
        };
        let text = if case == "changed opening" {
            "Other text"
        } else {
            prompt["message"].as_str().unwrap()
        };
        let user = begin(&mut c, 1, disposition, prompt["id"].as_str().unwrap(), text);
        let assistant = stream(&mut c, 101, "stop", &[FINISHED]);
        manifest(&mut c, &[user, assistant], false);
        report(&mut c, report_body(1, FINISHED));
        origin(&mut c, "settled", 1);
        let s = settle(&mut c, Some(false));
        assert_eq!(s.text, FINISHED);
        assert_eq!(
            s.report.map(|r| r.outcome),
            matches!(case, "idle" | "early").then_some(ReportOutcome::Complete),
            "{case}"
        );
    }
}

fn record_input(c: &mut PiCodec, r: &Value) {
    c.decode_input(r.to_string().as_bytes(), Timestamp(1));
}

fn queue(c: &mut PiCodec, rows: &[&str]) {
    out(
        c,
        json!({"type":"queue_update","steering":rows,"followUp":[]}),
    );
}

fn queued_receipt(steer: &Value) -> Value {
    json!({"type":"response","id":steer["id"],"command":"prompt","success":true,"data":{"disposition":"queued"}})
}

fn user_record(timestamp: u64, text: &str) -> Value {
    json!({"role":"user","timestamp":timestamp,"content":[{"type":"text","text":text}]})
}

fn user_end(c: &mut PiCodec, user: &Value) -> Vec<String> {
    out(c, json!({"type":"message_end","message":user}))
        .into_iter()
        .filter_map(|decoded| match decoded {
            Decoded::Consumed(id) => Some(id),
            _ => None,
        })
        .collect()
}

fn start_tool(c: &mut PiCodec, index: u64, name: &str) -> [Value; 2] {
    let id = format!("call-{index}");
    let tool = json!({"role":"assistant","timestamp":3*index,"stopReason":"toolUse","content":[
        {"type":"toolCall","id":id,"name":name,"arguments":{}}
    ]});
    let result = json!({"role":"toolResult","timestamp":3*index+2,"toolCallId":id,"toolName":name,"isError":false,"content":[
        {"type":"text","text":"Synthetic tool result"}
    ]});
    out(c, json!({"type":"message_start","message":tool}));
    out(
        c,
        json!({"type":"message_update","assistantMessageEvent":{
        "type":"toolcall_start","id":id,"toolName":name,"contentIndex":0}}),
    );
    out(
        c,
        json!({"type":"message_update","assistantMessageEvent":{
        "type":"toolcall_end","toolCall":tool["content"][0],"contentIndex":0}}),
    );
    out(c, json!({"type":"message_end","message":tool}));
    out(
        c,
        json!({"type":"tool_execution_start","toolCallId":id,"toolName":name,"args":{}}),
    );
    [tool, result]
}

fn finish_tool(c: &mut PiCodec, turn: &[Value; 2], scenario: &str) {
    end_tool(c, turn, scenario);
    if scenario != "missing tool turn_start" {
        out(c, json!({"type":"turn_start"}));
    }
}

fn end_tool(c: &mut PiCodec, [tool, result]: &[Value; 2], scenario: &str) {
    if scenario != "missing wait end" {
        out(
            c,
            json!({"type":"tool_execution_end","toolCallId":result["toolCallId"],"toolName":result["toolName"],"result":{"content":result["content"]},"isError":false}),
        );
    }
    out(c, json!({"type":"message_start","message":result}));
    out(c, json!({"type":"message_end","message":result}));
    let mut end = json!({"type":"turn_end","message":tool,"toolResults":[result]});
    match scenario {
        "changed tool turn_end" => end["message"]["timestamp"] = json!(42),
        "missing tool turn_end result" => end["toolResults"] = json!([]),
        _ => {}
    }
    out(c, end);
}

#[test]
fn two_busy_steers_with_native_order_prove_only_the_fresh_project_report() {
    for origins in [[Origin::Director; 2], [Origin::Human, Origin::Agent]] {
        let mut c = ready();
        // An unsteered answer could inherit this exact source; a steered
        // work report must not carry a reply-to link, even with a marker.
        let provenance = ProjectResultProvenance {
            root_id: "lead".into(),
            lead_id: "child".into(),
        };
        let id = submit(
            &mut c,
            &HarnessCommand::DeliverProjectResult {
                text: PROMPT.into(),
                provenance,
            },
        );
        let opening = begin(&mut c, 1, "started", &id, PROMPT);
        let mut messages = vec![opening];
        for (index, name) in ["wait", "read", "result", "read", "read"]
            .into_iter()
            .enumerate()
        {
            let index = index as u64 + 1;
            let turn = start_tool(&mut c, index, name);
            let steer = match index {
                1 => Some((STEER1, origins[0])),
                3 => Some((STEER2, origins[1])),
                _ => None,
            }
            .map(|(text, origin)| {
                let steer = steer_input(&mut c, text, origin);
                record_input(&mut c, &steer);
                queue(&mut c, &[text]);
                out(&mut c, queued_receipt(&steer));
                (text, steer)
            });
            finish_tool(&mut c, &turn, "");
            messages.extend(turn);
            if let Some((text, steer)) = steer {
                // The user's native timestamp is the enqueue time, before
                // the preceding tool result, despite its later stream order.
                let user = user_record(3 * index + 1, text);
                queue(&mut c, &[]);
                out(&mut c, json!({"type":"message_start","message":user}));
                assert_eq!(user_end(&mut c, &user), [steer["id"].as_str().unwrap()]);
                messages.push(user);
            }
        }
        messages.push(stream(&mut c, 101, "stop", &[FINISHED]));
        manifest(&mut c, &messages, false);
        report(&mut c, report_body(1, FINISHED));
        origin(&mut c, "settled", 1);
        let outputs = out(&mut c, json!({"type":"agent_settled","aborted":false}));
        assert!(!outputs.iter().any(|r| match r {
            Decoded::TopicReply(_) => true,
            Decoded::Event(AgentEvent::Update(SessionUpdate::AgentMessageChunk(chunk))) => {
                DemiMeta::read(chunk.meta.as_ref())
                    .project_reply_to
                    .is_some()
            }
            _ => false,
        }));
        let [settlement] = <[_; 1]>::try_from(
            outputs
                .iter()
                .filter_map(|r| match r {
                    Decoded::Settled(s) => Some(s),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(settlement.status, TurnStatus::Done);
        assert_eq!(settlement.text, FINISHED);
        assert_eq!(settlement.source_message_id.as_deref(), Some("L4m9"));
        assert_eq!(
            settlement.report.as_ref().unwrap().outcome,
            ReportOutcome::Complete
        );
    }
}

#[test]
fn queued_during_generation_requires_a_new_turn_and_fresh_terminal() {
    const STALE: &str = "Outcome: complete\nBefore receiving the steer.";
    for scenario in [
        "fresh",
        "stale digest",
        "late steer",
        "no turn_start",
        "omitted prior",
    ] {
        let mut c = ready();
        let opening = opening(&mut c, 1, "started");
        let reply = json!({"role":"assistant","timestamp":2,"stopReason":"stop","content":[{"type":"text","text":STALE}]});
        out(
            &mut c,
            json!({"type":"message_start","message":{"role":"assistant","timestamp":2,"content":[]}}),
        );
        let steer = steer_input(&mut c, STEER1, Origin::Human);
        if scenario != "late steer" {
            record_input(&mut c, &steer);
            queue(&mut c, &[STEER1]);
            out(&mut c, queued_receipt(&steer));
        }
        out(
            &mut c,
            json!({"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":STALE}}),
        );
        out(&mut c, json!({"type":"message_end","message":reply}));
        out(
            &mut c,
            json!({"type":"turn_end","message":reply,"toolResults":[]}),
        );
        if scenario == "late steer" {
            record_input(&mut c, &steer);
            queue(&mut c, &[STEER1]);
            out(&mut c, queued_receipt(&steer));
        }
        if scenario != "no turn_start" {
            out(&mut c, json!({"type":"turn_start"}));
        }
        queue(&mut c, &[]);
        let user = user_record(3, STEER1);
        out(&mut c, json!({"type":"message_start","message":user}));
        assert_eq!(user_end(&mut c, &user), [steer["id"].as_str().unwrap()]);
        let assistant = stream(&mut c, 4, "stop", &[FINISHED]);
        let mut messages = vec![opening];
        if scenario != "omitted prior" {
            messages.push(reply);
        }
        messages.extend([user, assistant]);
        manifest(&mut c, &messages, false);
        report(
            &mut c,
            report_body(
                1,
                if scenario == "stale digest" {
                    STALE
                } else {
                    FINISHED
                },
            ),
        );
        origin(&mut c, "settled", 1);
        let settlement = settle(&mut c, Some(false));
        assert_eq!(settlement.text, FINISHED, "{scenario}");
        assert_eq!(settlement.source_message_id.as_deref(), Some("L4m4"));
        assert_eq!(
            settlement.report.map(|w| w.outcome),
            (scenario == "fresh").then_some(ReportOutcome::Complete),
            "{scenario}"
        );
    }
}

#[test]
fn incomplete_or_competing_steer_evidence_keeps_settlement_raw() {
    for scenario in [
        "still queued",
        "missing append",
        "missing removal",
        "duplicate text",
        "late receipt",
        "cancelled",
        "abort command",
        "receipt id",
        "mixed receipt",
        "rejected receipt",
        "duplicate receipt",
        "duplicate id",
        "handled",
        "started",
        "no user start",
        "changed user",
        "image user",
        "extra user",
        "extra queue lane",
        "extra queue row",
        "attachment",
        "followUp",
        "Demi mail",
        "harness",
        "missing origin",
        "topic",
        "project result",
        "extra metadata",
        "images",
        "command",
        "absolute path",
        "changed manifest",
        "manifest reorder",
        "missing manifest user",
        "missing manifest tool",
        "changed tool turn_end",
        "missing tool turn_end result",
        "missing tool turn_start",
        "retry",
        "correction",
        "late input",
        "late clear",
        "settlement abort",
    ] {
        let mut c = ready();
        let opening = opening(&mut c, 1, "started");
        let turn = start_tool(&mut c, 1, "read");
        out(&mut c, metadata::custom(1, "todo"));
        let mut steer = steer_input(&mut c, STEER1, Origin::Director);
        match scenario {
            "attachment" => steer = attachment_input(&mut c),
            "followUp" => steer["streamingBehavior"] = json!("followUp"),
            "Demi mail" => steer["_meta"]["demi"]["origin"] = json!("demi"),
            "harness" => steer["_meta"]["demi"]["origin"] = json!("harness"),
            "missing origin" => {
                assert!(steer.as_object_mut().unwrap().remove("_meta").is_some());
            }
            "topic" => steer["_meta"]["demi"]["topicOriginV2"] = Value::Null,
            "project result" => {
                steer["_meta"]["demi"]["projectResult"] = json!({"rootId":"lead","leadId":"child"})
            }
            "extra metadata" => steer["_meta"]["demi"]["futureField"] = json!(true),
            "images" => steer["images"] = json!([]),
            "command" => steer["message"] = json!("/command"),
            "absolute path" => steer["message"] = json!("/tmp/fixture inspect it"),
            _ => {}
        }
        let text = steer["message"].as_str().unwrap();
        record_input(&mut c, &steer);
        let other_steer = steer_input(&mut c, text, Origin::Agent);
        if scenario == "duplicate text" {
            record_input(&mut c, &other_steer);
        }
        match scenario {
            "missing append" => {}
            "duplicate text" => queue(&mut c, &[text, text]),
            "extra queue lane" => {
                out(
                    &mut c,
                    json!({"type":"queue_update","steering":[text],"followUp":["untracked"]}),
                );
            }
            "extra queue row" => queue(&mut c, &[text, "untracked"]),
            _ => queue(&mut c, &[text]),
        }
        let mut receipt = queued_receipt(&steer);
        match scenario {
            "receipt id" => receipt["id"] = json!("not-the-steer"),
            "mixed receipt" => receipt["data"]["accepted"] = json!(true),
            "rejected receipt" => receipt["success"] = json!(false),
            "handled" => receipt["data"]["disposition"] = json!("handled"),
            "started" => receipt["data"]["disposition"] = json!("started"),
            _ => {}
        }
        if scenario != "late receipt" {
            out(&mut c, receipt.clone());
        }
        match scenario {
            "duplicate receipt" => {
                out(&mut c, receipt.clone());
            }
            "duplicate id" => record_input(&mut c, &steer),
            "duplicate text" => {
                out(&mut c, queued_receipt(&other_steer));
            }
            "cancelled" | "abort command" => {
                let command = if scenario == "cancelled" {
                    "clear_queue"
                } else {
                    "abort"
                };
                record_input(&mut c, &json!({"id":"stop","type":command}));
                if scenario == "cancelled" {
                    queue(&mut c, &[]);
                }
                out(
                    &mut c,
                    json!({"type":"response","id":"stop","command":command,"success":true}),
                );
            }
            _ => {}
        }
        finish_tool(&mut c, &turn, scenario);
        let mut messages = vec![opening];
        messages.extend(turn);
        if !matches!(scenario, "still queued" | "cancelled") {
            if scenario != "missing removal" {
                let rows = [text];
                queue(&mut c, &rows[..usize::from(scenario == "duplicate text")]);
            }
            let mut user = user_record(4, text);
            if scenario == "image user" {
                user["content"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"type":"image","data":"AA==","mimeType":"image/png"}));
            }
            if scenario != "no user start" {
                out(&mut c, json!({"type":"message_start","message":user}));
            }
            if scenario == "changed user" {
                user["timestamp"] = json!(999);
            }
            let consumed = user_end(&mut c, &user);
            if matches!(
                scenario,
                "duplicate text" | "missing append" | "missing removal" | "late receipt"
            ) {
                assert!(consumed.is_empty(), "{scenario}: {consumed:?}");
            }
            if scenario == "late receipt" {
                out(&mut c, receipt);
            }
            messages.push(user);
        }
        if scenario == "extra user" {
            let extra = user_record(8, "Extra user input");
            out(&mut c, json!({"type":"message_start","message":extra}));
            user_end(&mut c, &extra);
            messages.push(extra);
        }
        match scenario {
            "changed manifest" => messages[3]["timestamp"] = json!(999),
            "manifest reorder" => messages.swap(2, 3),
            "missing manifest user" => {
                messages.pop();
            }
            "missing manifest tool" => {
                messages.drain(1..3);
            }
            _ => {}
        }
        if scenario == "correction" {
            messages.push(stream(&mut c, 101, "stop", &["Unclassified reply"]));
            manifest(&mut c, &messages, false);
            correction(&mut c, CORRECTION);
            start(&mut c);
            messages.clear();
        }
        messages.push(stream(&mut c, 102, "stop", &[FINISHED]));
        manifest(&mut c, &messages, scenario == "retry");
        report(&mut c, report_body(1, FINISHED));
        if scenario == "late input" {
            record_input(&mut c, &other_steer);
        }
        if scenario == "late clear" {
            record_input(&mut c, &json!({"type":"clear_queue","id":"late"}));
        }
        origin(&mut c, "settled", 1);
        let settlement = settle(&mut c, Some(scenario == "settlement abort"));
        assert_eq!(settlement.text, FINISHED, "{scenario}");
        assert!(settlement.source_message_id.is_some(), "{scenario}");
        assert!(settlement.report.is_none(), "{scenario}");
    }
}

fn dialog_turn(c: &mut PiCodec, dialogs: impl FnOnce(&mut PiCodec)) -> [Value; 2] {
    let tool = json!({"role":"assistant","timestamp":101,"stopReason":"toolUse","content":[
        {"type":"toolCall","id":"call","name":"ask_user_question","arguments":{}}
    ]});
    let result = json!({"role":"toolResult","timestamp":102,"toolCallId":"call","toolName":"ask_user_question","content":[]});
    out(c, json!({"type":"message_start","message":tool}));
    out(c, json!({"type":"message_end","message":tool}));
    out(
        c,
        json!({"type":"tool_execution_start","toolCallId":"call","toolName":"ask_user_question","args":{}}),
    );
    dialogs(c);
    out(
        c,
        json!({"type":"tool_execution_end","toolCallId":"call","toolName":"ask_user_question","isError":false,"result":{"content":[]}}),
    );
    out(c, json!({"type":"message_start","message":result}));
    out(c, json!({"type":"message_end","message":result}));
    out(
        c,
        json!({"type":"turn_end","message":tool,"toolResults":[result]}),
    );
    out(c, json!({"type":"turn_start"}));
    [tool, result]
}

fn dialog_response(c: &mut PiCodec, record: Value) -> Vec<AgentEvent> {
    c.decode_input(record.to_string().as_bytes(), Timestamp(3))
}

#[test]
fn resolved_native_dialog_allows_a_report_with_or_without_correction() {
    for corrected in [false, true] {
        let mut c = ready();
        let user = opening(&mut c, 1, "started");
        let [tool, result] = dialog_turn(&mut c, |c| {
            out(
                c,
                json!({"type":"extension_ui_request","id":"permission","method":"confirm","title":"Proceed?","message":"Apply the inspected patch."}),
            );
            let closed = dialog_response(
                c,
                json!({"type":"extension_ui_response","id":"permission","confirmed":true}),
            );
            assert!(
                closed
                    .iter()
                    .any(|e| matches!(e, AgentEvent::InteractionClose { .. }))
            );
            out(
                c,
                json!({"type":"extension_ui_request","id":"choice","method":"select","title":"Which?","options":["A","B"]}),
            );
            dialog_response(
                c,
                json!({"type":"extension_ui_response","id":"choice","value":"A"}),
            );
            out(
                c,
                json!({"type":"extension_ui_request","id":"text","method":"input","title":"A name?","placeholder":"name"}),
            );
            dialog_response(
                c,
                json!({"type":"extension_ui_response","id":"text","value":"Lily"}),
            );
            assert_eq!(c.open_dialogs().count(), 0);
        });
        let first = stream(
            &mut c,
            103,
            "stop",
            &[if corrected {
                "Malformed answer"
            } else {
                FINISHED
            }],
        );
        manifest(&mut c, &[user, tool, result, first], false);
        if corrected {
            correction(&mut c, CORRECTION);
            start(&mut c);
            let answer = stream(&mut c, 104, "stop", &[FINISHED]);
            manifest(&mut c, &[answer], false);
        }
        report(&mut c, report_body(1, FINISHED));
        origin(&mut c, "settled", 1);
        let settlement = settle(&mut c, Some(false));
        assert_eq!(settlement.text, FINISHED);
        assert_eq!(settlement.report.unwrap().outcome, ReportOutcome::Complete);
    }
}

#[test]
fn uncertain_dialog_activity_never_qualifies_a_report() {
    for scenario in [
        "unknown UI",
        "invalid request",
        "wrong id",
        "wrong type",
        "wrong option",
        "ambiguous response",
        "duplicate request",
        "duplicate answer",
        "reused id",
        "unresolved",
        "expired",
    ] {
        let mut c = ready();
        let user = opening(&mut c, 1, "started");
        let [tool, result] = dialog_turn(&mut c, |c| {
            let mut request = json!({"type":"extension_ui_request","id":"q","method":"select","title":"Which?","options":["A","B"]});
            match scenario {
                "unknown UI" => request = set_status("arbitrary.extension", json!("not a dialog")),
                "invalid request" => request["options"] = json!(["A", false]),
                "expired" => request["timeout"] = json!(1),
                _ => {}
            }
            out(c, request.clone());
            if scenario == "duplicate request" {
                out(c, request.clone());
            }
            let mut response = json!({"type":"extension_ui_response","id":"q","value":"A"});
            match scenario {
                "wrong id" => response["id"] = json!("other"),
                "wrong type" => response["value"] = json!(true),
                "wrong option" => response["value"] = json!("C"),
                "ambiguous response" => response["cancelled"] = json!(true),
                _ => {}
            }
            if scenario != "unresolved" {
                dialog_response(c, response.clone());
            }
            if scenario == "reused id" {
                out(c, request);
            }
            if matches!(scenario, "duplicate answer" | "reused id") {
                dialog_response(c, response);
            }
        });
        let final_reply = stream(&mut c, 103, "stop", &[FINISHED]);
        manifest(&mut c, &[user, tool, result, final_reply], false);
        report(&mut c, report_body(1, FINISHED));
        origin(&mut c, "settled", 1);
        let settlement = settle(&mut c, Some(false));
        assert_eq!(settlement.text, FINISHED, "{scenario}");
        assert_eq!(settlement.status, TurnStatus::Done, "{scenario}");
        assert_eq!(settlement.report, None, "{scenario}");
    }
}

#[test]
fn intact_empty_failed_correction_preserves_only_the_original_raw_answer() {
    for scenario in [
        "error",
        "owner interrupt",
        "partial error",
        "competing input",
        "unverified correction",
        "retry",
        "failed stop but done",
        "report only",
    ] {
        let mut c = ready();
        let id = input(&mut c, PROMPT);
        if scenario == "report only" {
            out(&mut c, metadata::custom(0, "todo"));
        }
        let user = begin(&mut c, 1, "started", &id, PROMPT);
        let original = "The work is finished, but this answer is missing the report header.";
        let first = stream(&mut c, 101, "stop", &[original]);
        manifest(&mut c, &[user, first], false);
        let prompt = if scenario == "unverified correction" {
            "Untrusted continuation"
        } else {
            CORRECTION
        };
        correction(&mut c, prompt);
        start(&mut c);
        let aborted = scenario == "owner interrupt";
        if aborted {
            let interrupt = c.encode_with_responses(&HarnessCommand::Interrupt).unwrap();
            for line in interrupt.lines {
                c.decode_input(line.as_bytes(), Timestamp(3));
                let command: Value = serde_json::from_str(&line).unwrap();
                out(
                    &mut c,
                    json!({"type":"response","command":command["type"],"id":command["id"],"success":true}),
                );
            }
        }
        if scenario == "competing input" {
            input(&mut c, "A competing request");
        }
        let stop = if aborted || scenario == "failed stop but done" {
            "aborted"
        } else {
            "error"
        };
        let failed_text = if scenario == "partial error" {
            "Keep this partial correction."
        } else {
            ""
        };
        let failed = stream(&mut c, 102, stop, &[failed_text]);
        manifest(&mut c, &[failed], scenario == "retry");
        origin(&mut c, "settled", 1);
        let settlement = settle(&mut c, Some(aborted));
        let fallback = matches!(scenario, "error" | "owner interrupt");
        assert_eq!(
            settlement.text,
            if fallback { original } else { failed_text },
            "{scenario}"
        );
        assert_eq!(
            settlement.source_message_id.as_deref(),
            Some(if fallback { "L4m2" } else { "L4m3" }),
            "{scenario}"
        );
        assert_eq!(settlement.report, None, "{scenario}");
        assert_eq!(
            settlement.status,
            match scenario {
                "owner interrupt" => TurnStatus::Aborted,
                "failed stop but done" => TurnStatus::Done,
                _ => TurnStatus::Error,
            },
            "{scenario}"
        );
    }
}

#[test]
fn same_reply_text_cannot_reuse_a_report_marker_from_the_preceding_run() {
    let mut c = ready();
    for attempt in 1..=3 {
        let user = opening(&mut c, attempt, "started");
        let assistant = stream(&mut c, 101, "stop", &[FINISHED]);
        manifest(&mut c, &[user, assistant], false);
        report(
            &mut c,
            report_body(if attempt == 2 { 1 } else { attempt }, FINISHED),
        );
        origin(&mut c, "settled", attempt);
        let settlement = settle(&mut c, Some(false));
        assert_eq!(settlement.report.is_some(), attempt != 2);
    }
}
