//! Synthetic Pi 1.10 RPC. No session, provider, or recorded user content.
use super::*;

pub(super) fn custom(index: u64, kind: &str) -> Value {
    json!({"type":"entry_appended","entry":{"type":"custom","customType":kind,
        "id":format!("meta-{index}"),"parentId":format!("parent-{index}"),
        "timestamp":"2026-06-01T12:00:00.000Z","data":{"step":index}}})
}

fn footer(index: u64) -> Value {
    let mut r = json!({"type":"extension_ui_request","id":format!("ui-{index}"),
        "method":"setStatus","statusKey":"progress"});
    if index < 6 {
        r["statusText"] = json!(format!("Step {index}"));
    }
    r
}

pub(super) fn nested(c: &mut PiCodec, parent: &str, index: u64) -> Value {
    let id = format!("{parent}/{index}");
    let args = json!({"path":"fixture"});
    out(
        c,
        json!({"type":"tool_execution_start","parentToolCallId":parent,
        "toolCallId":id,"toolName":"read","args":args}),
    );
    out(
        c,
        json!({"type":"tool_execution_update","parentToolCallId":parent,
        "toolCallId":id,"toolName":"read","args":args,"partialResult":{"content":[]}}),
    );
    out(
        c,
        json!({"type":"tool_execution_end","parentToolCallId":parent,
        "toolCallId":id,"toolName":"read","isError":false,"result":{"content":[]}}),
    );
    json!({"id":id,"name":"read","status":"ok","arguments":args,"durationMs":3})
}

#[test]
fn native_tool_runs_with_and_without_startup_and_extension_metadata() {
    for (steered, metadata) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut c = PiCodec::new("lead".into(), 4, "session", "/repo");
        record_input(&mut c, &json!({"type":"get_state","id":"probe"}));
        if !metadata {
            origin(&mut c, "ready", 0);
        }
        let prompt = steer_input(&mut c, PROMPT, Origin::Director);
        record_input(&mut c, &prompt);
        if metadata {
            origin(&mut c, "ready", 0);
            for n in 1..=6 {
                let events = out(&mut c, footer(n));
                assert!(
                    matches!(&events[..], [Decoded::Event(AgentEvent::StatusLine { text, .. })] if text.is_some() == (n < 6))
                );
            }
        }
        out(
            &mut c,
            json!({"type":"response","command":"get_state","id":"probe",
            "success":true,"data":{"isStreaming":false,"pendingMessageCount":0}}),
        );
        origin(&mut c, "prepared", 1);
        if metadata && !steered {
            out(&mut c, custom(0, "todo"));
        }
        out(
            &mut c,
            json!({"type":"response","command":"prompt","id":prompt["id"],
            "success":true,"data":{"disposition":"started"}}),
        );
        origin(&mut c, "running", 1);
        start(&mut c);
        let mut messages = vec![
            json!({"role":"system","timestamp":1,"content":"Test system"}),
            user_record(2, PROMPT),
        ];
        for message in &messages {
            out(&mut c, json!({"type":"message_start","message":message}));
            out(&mut c, json!({"type":"message_end","message":message}));
        }
        let mut consumed = 0;
        let mut nested_count = 0;
        let turns = if steered { 115 } else { 7 };
        for i in 1..=turns {
            let (name, children) = match (steered, i) {
                (true, 1..=5) | (false, 1..=4) => ("todo", 0),
                (true, 6..=21) => ("codemode", if i <= 17 { 15 } else { 14 }),
                (false, 5) => ("codemode", 2),
                _ => ("read", 0),
            };
            let mut turn = start_tool(&mut c, i, name);
            if children != 0 {
                // Pi records nested calls on the parent's result, not as
                // additional assistant turns or standalone result messages.
                let parent = turn[1]["toolCallId"].as_str().unwrap();
                let calls: Vec<_> = (1..=children).map(|j| nested(&mut c, parent, j)).collect();
                nested_count += calls.len() as u64;
                turn[1]["nestedCalls"] = json!({"calls":calls,"complete":true});
            }
            if metadata && name == "todo" {
                out(&mut c, custom(i, "todo"));
            } else if metadata && steered && name == "codemode" {
                out(&mut c, custom(i, "codemode-store"));
            }
            // Eleven polls, one of which consumes two adjacent users.
            // Pi removes one row immediately before each message_start.
            let mut batch = Vec::new();
            if steered && i % 10 == 0 {
                for _ in 0..if i == 20 { 2 } else { 1 } {
                    let n = consumed + batch.len();
                    let sender = if n < 2 {
                        Origin::Director
                    } else {
                        Origin::Agent
                    };
                    let steer = steer_input(&mut c, &format!("Review item {n}"), sender);
                    record_input(&mut c, &steer);
                    batch.push(steer);
                    queue(&mut c, &texts(&batch));
                    out(&mut c, queued_receipt(batch.last().unwrap()));
                }
            }
            finish_tool(&mut c, &turn, "");
            messages.extend(turn);
            for (j, steer) in batch.iter().enumerate() {
                let user = user_record(3 * i + 1, steer["message"].as_str().unwrap());
                queue(&mut c, &texts(&batch[j + 1..]));
                out(&mut c, json!({"type":"message_start","message":user}));
                assert_eq!(user_end(&mut c, &user), [steer["id"].as_str().unwrap()]);
                messages.push(user);
                consumed += 1;
            }
        }
        messages.push(stream(&mut c, 400, "stop", &[FINISHED]));
        assert_eq!(
            (consumed, turns + nested_count, messages.len()),
            if steered { (12, 351, 245) } else { (0, 9, 17) }
        );
        manifest(&mut c, &messages, false);
        report(&mut c, report_body(1, FINISHED));
        origin(&mut c, "settled", 1);
        let s = settle(&mut c, Some(false));
        assert_eq!(s.status, TurnStatus::Done);
        assert_eq!(s.text, FINISHED);
        assert_eq!(
            s.source_message_id.as_deref(),
            Some(if steered { "L4m129" } else { "L4m9" })
        );
        assert_eq!(
            s.report,
            Some(ReportWitness {
                authority: authority(),
                outcome: ReportOutcome::Complete
            }),
            "steered={steered} metadata={metadata}"
        );
    }
}

fn texts(batch: &[Value]) -> Vec<&str> {
    batch
        .iter()
        .map(|r| r["message"].as_str().unwrap())
        .collect()
}

#[test]
fn only_well_formed_non_context_records_are_transparent() {
    let mut trials = vec![
        (custom(1, "todo"), true),
        (footer(1), true),
        (footer(6), true),
    ];
    let mut no_data = custom(2, "state");
    no_data["entry"].as_object_mut().unwrap().remove("data");
    no_data["entry"]["parentId"] = Value::Null;
    trials.push((no_data, true));
    for (key, value) in [
        ("type", json!("custom_message")),
        ("type", json!("context_edit")),
        ("type", json!("compaction")),
        ("type", json!("message")),
        ("type", json!("branch_summary")),
        ("type", json!("unknown")),
        ("customType", json!("demi-project-report-correction")),
        ("customType", json!(false)),
        ("id", json!("")),
        ("parentId", json!([])),
        ("timestamp", json!(1)),
        ("content", json!("injected")),
        ("display", json!(false)),
    ] {
        let mut r = custom(1, "todo");
        r["entry"][key] = value;
        trials.push((r, false));
    }
    for (key, value) in [
        ("statusKey", json!("demi.project_report.v2")),
        ("statusKey", json!("")),
        ("id", Value::Null),
        ("statusText", Value::Null),
        ("method", json!("setWidget")),
        ("method", json!("unknown")),
        ("options", json!(["ambiguous"])),
    ] {
        let mut r = footer(1);
        r[key] = value;
        trials.push((r, false));
    }
    let ui = |fields: Value| {
        let mut r = json!({"type":"extension_ui_request","id":"ui"});
        r.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        r
    };
    trials.extend([
        (json!({"type":"session_info_changed","name":"Review"}), true),
        (json!({"type":"entry_appended","entry":{"type":"usage","id":"u","parentId":"x",
            "timestamp":"2026-06-01T12:00:00.000Z","kind":"cache_warm","provider":"test",
            "model":"fixture","usage":{"input":1},"note":"warm"}}), true),
        (ui(json!({"method":"notify","message":"Working","notifyType":"info"})), true),
        (ui(json!({"method":"setTitle","title":"Review"})), true),
        (ui(json!({"method":"set_editor_text","text":"later"})), true),
        (ui(json!({"method":"setWidget","widgetKey":"todo","widgetLines":["one"],"widgetPlacement":"belowEditor"})), true),
        (ui(json!({"method":"setWidget","widgetKey":"todo"})), true),
        (ui(json!({"method":"setWidget","widgetKey":"todo","widgetLines":[false]})), false),
        (ui(json!({"method":"setWidget","widgetKey":"todo","widgetPlacement":"unknown"})), false),
        (ui(json!({"method":"notify","message":"Working","notifyType":"unknown"})), false),
        (ui(json!({"method":"notify","message":"Working","options":[]})), false),
        (ui(json!({"method":"setTitle","title":12})), false),
        (ui(json!({"method":"set_editor_text","text":"later","input":"ambiguous"})), false),
        (json!({"type":"entry_appended","entry":{"type":"custom_message","customType":"todo","display":false,"content":"Injected"}}), false),
        (json!({"type":"entry_appended","entry":{"type":"custom","customType":"todo"}}), false),
        (json!({"type":"extension_ui_request","method":"setStatus","statusKey":"progress"}), false),
        (json!({"type":"queue_update","steering":[],"followUp":[]}), false),
        (json!({"type":"compaction_start"}), false),
        (json!({"type":"response","command":"get_entries","success":true,"data":{"entries":[]}}), false),
    ]);
    for (record, accepted) in trials {
        for at in ["opening", "tool", "final"] {
            let mut c = ready();
            let id = input(&mut c, PROMPT);
            if at == "opening" {
                out(&mut c, record.clone());
            }
            let user = begin(&mut c, 1, "started", &id, PROMPT);
            let turn = start_tool(&mut c, 1, "read");
            if at == "tool" {
                out(&mut c, record.clone());
            }
            finish_tool(&mut c, &turn, "");
            let assistant = stream(&mut c, 10, "stop", &[FINISHED]);
            let [tool, result] = turn;
            manifest(&mut c, &[user, tool, result, assistant], false);
            if at == "final" {
                out(&mut c, record.clone());
            }
            report(&mut c, report_body(1, FINISHED));
            origin(&mut c, "settled", 1);
            let s = settle(&mut c, Some(false));
            assert_eq!(s.text, FINISHED);
            assert_eq!(s.report.is_some(), accepted, "{at}: {record}");
        }
    }
}

#[test]
fn report_only_openings_do_not_restore_attribution_to_a_witnessed_wait() {
    for case in [
        "strict",
        "attachment",
        "early send",
        "custom",
        "footer",
        "wrong digest",
        "missing wait end",
    ] {
        let mut c = PiCodec::new("lead".into(), 4, "session", "/repo");
        if case != "early send" {
            origin(&mut c, "ready", 0);
        }
        let (id, text) = if case == "attachment" {
            let prompt = attachment_input(&mut c);
            record_input(&mut c, &prompt);
            (
                prompt["id"].as_str().unwrap().to_owned(),
                prompt["message"].as_str().unwrap().to_owned(),
            )
        } else {
            (input(&mut c, PROMPT), PROMPT.to_owned())
        };
        match case {
            "early send" => origin(&mut c, "ready", 0),
            "custom" | "wrong digest" | "missing wait end" => {
                out(&mut c, custom(0, "todo"));
            }
            "footer" => {
                out(&mut c, footer(1));
            }
            _ => {}
        }
        let user = begin(&mut c, 1, "started", &id, &text);
        let turn = start_tool(&mut c, 1, "wait");
        let text = if case == "wrong digest" {
            "Different bytes"
        } else {
            turn[1]["content"][0]["text"].as_str().unwrap()
        };
        let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
        out(
            &mut c,
            set_status(
                "demi.project_wait.v1",
                json!({
                    "toolCallId":"call-1", "sha256":digest, "projectResult":{"rootId":"lead","leadId":"child"}
                }),
            ),
        );
        finish_tool(&mut c, &turn, case);
        let [tool, result] = turn;
        let assistant = stream(&mut c, 10, "stop", &[FINISHED]);
        manifest(&mut c, &[user, tool, result, assistant], false);
        report(&mut c, report_body(1, FINISHED));
        origin(&mut c, "settled", 1);
        let events = out(&mut c, json!({"type":"agent_settled","aborted":false}));
        let settled = events
            .iter()
            .find_map(|event| match event {
                Decoded::Settled(s) => Some(s),
                _ => None,
            })
            .unwrap();
        let valid = !matches!(case, "wrong digest" | "missing wait end");
        assert_eq!(
            settled.report.as_ref().map(|w| w.outcome),
            valid.then_some(ReportOutcome::Complete),
            "{case}"
        );
        let attributed = events.iter().any(|event| {
            matches!(event,
                Decoded::Event(AgentEvent::Update(SessionUpdate::AgentMessageChunk(chunk)))
                    if DemiMeta::read(chunk.meta.as_ref()).project_reply_to.is_some()
            )
        });
        assert_eq!(attributed, case == "strict", "{case}");
    }
}

#[test]
fn idle_delivery_can_start_a_report_but_never_restore_a_source_link() {
    for case in [
        "wake",
        "opening",
        "tool",
        "batch",
        "queued",
        "wrong root",
        "mixed",
        "competing",
    ] {
        let mut c = PiCodec::new("lead".into(), 4, "session", "/repo");
        let text = "<agent-result>Review ready</agent-result>";
        if case != "wake" {
            origin(&mut c, "ready", 0);
        }
        let command = if case == "batch" {
            HarnessCommand::Send {
                text: text.into(),
                mode: SendMode::FollowUp,
                origin: Origin::Demi,
            }
        } else {
            HarnessCommand::DeliverProjectResult {
                text: text.into(),
                provenance: ProjectResultProvenance {
                    root_id: if case == "wrong root" {
                        "other"
                    } else {
                        "lead"
                    }
                    .into(),
                    lead_id: "child".into(),
                },
            }
        };
        let encoded = c.encode_with_responses(&command).unwrap();
        let mut input: Value = serde_json::from_str(&encoded.lines[0]).unwrap();
        if case == "mixed" {
            input["_meta"]["demi"]["extra"] = json!(true);
        }
        record_input(&mut c, &input);
        match case {
            "wake" => origin(&mut c, "ready", 0),
            "tool" => {}
            _ => {
                out(&mut c, footer(1));
            }
        }
        let disposition = if case == "queued" {
            "queued"
        } else {
            "started"
        };
        let user = begin(&mut c, 1, disposition, &encoded.response_ids[0], text);
        let mut messages = vec![user];
        if case == "tool" {
            let turn = start_tool(&mut c, 1, "todo");
            out(&mut c, custom(1, "todo"));
            finish_tool(&mut c, &turn, "");
            messages.extend(turn);
        }
        if case == "competing" {
            submit(&mut c, &command);
        }
        messages.push(stream(&mut c, 101, "stop", &[FINISHED]));
        manifest(&mut c, &messages, false);
        report(&mut c, report_body(1, FINISHED));
        origin(&mut c, "settled", 1);
        let output = out(&mut c, json!({"type":"agent_settled","aborted":false}));
        let expected = matches!(case, "wake" | "opening" | "tool" | "batch");
        assert!(
            output
                .iter()
                .any(|r| matches!(r, Decoded::Settled(s) if s.report.is_some() == expected)),
            "{case}"
        );
        assert!(
            !output.iter().any(|r| matches!(r,
                Decoded::Event(AgentEvent::Update(SessionUpdate::AgentMessageChunk(chunk)))
                    if DemiMeta::read(chunk.meta.as_ref()).project_reply_to.is_some()
            )),
            "{case}"
        );
    }
}

#[test]
fn provisional_prompt_never_substitutes_for_a_complete_exclusive_startup() {
    for case in [
        "normal",
        "resume",
        "path",
        "path expanded",
        "skill",
        "no ready",
        "duplicate ready",
        "bad attempt",
        "earlier receipt",
        "premature report",
        "premature wait",
        "bad wait during tool",
        "gap",
        "overlap",
        "control",
        "queued",
        "slash",
        "mixed origin",
        "hydrate",
    ] {
        let mut c = PiCodec::new("lead".into(), 4, "session", "/repo");
        let (text, sender) = match case {
            "slash" => ("/template", Origin::Human),
            "skill" => ("/skill:review/fixture", Origin::Human),
            "path" | "path expanded" => ("/tmp/fixture inspect it", Origin::Human),
            "resume" => ("Demi: your previous turn was interrupted", Origin::Demi),
            _ => (PROMPT, Origin::Human),
        };
        let mut prompt = steer_input(&mut c, text, sender);
        if case == "mixed origin" {
            prompt["_meta"]["demi"]["extra"] = json!(true);
        }
        if case == "hydrate" {
            record_input(&mut c, &json!({"type":"get_entries","id":"entries"}));
        }
        record_input(&mut c, &prompt);
        match case {
            "duplicate ready" => origin(&mut c, "ready", 0),
            "earlier receipt" => {
                out(
                    &mut c,
                    json!({"type":"response","id":prompt["id"],"command":"prompt","success":true,"data":{"disposition":"started"}}),
                );
            }
            "premature report" => report(&mut c, report_body(1, FINISHED)),
            "premature wait" => {
                out(&mut c, set_status("demi.project_wait.v1", json!({})));
            }
            "gap" => c.history_gap(),
            "overlap" => {
                input(&mut c, text);
            }
            "control" => record_input(&mut c, &json!({"type":"set_model","id":"change"})),
            _ => {}
        }
        if case != "no ready" {
            origin(&mut c, "ready", 0);
        }
        let attempt = if case == "bad attempt" { 2 } else { 1 };
        let disposition = if case == "queued" {
            "queued"
        } else {
            "started"
        };
        let user = begin(
            &mut c,
            attempt,
            disposition,
            prompt["id"].as_str().unwrap(),
            if case == "path expanded" {
                "changed"
            } else {
                text
            },
        );
        let turn = start_tool(&mut c, 1, "read");
        out(&mut c, custom(1, "todo"));
        if case == "bad wait during tool" {
            out(&mut c, set_status("demi.project_wait.v1", json!({})));
        }
        finish_tool(&mut c, &turn, "");
        let [tool, result] = turn;
        let assistant = stream(&mut c, 10, "stop", &[FINISHED]);
        manifest(&mut c, &[user, tool, result, assistant], false);
        report(&mut c, report_body(attempt, FINISHED));
        origin(&mut c, "settled", attempt);
        assert_eq!(
            settle(&mut c, Some(false)).report.is_some(),
            matches!(case, "normal" | "resume" | "path"),
            "{case}"
        );
    }
}
