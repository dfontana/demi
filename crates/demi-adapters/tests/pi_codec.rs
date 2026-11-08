use demi_adapters::command::{AgentCommand, SendMode};
use demi_adapters::pi::{Decoded, EncodeError, PiCodec};
use demi_protocol::acp::{
    CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction, ElicitationContentValue,
    ElicitationMode, ElicitationPropertySchema, NoticeSeverity, SessionUpdate, ToolCallContent,
    ToolCallStatus,
};
use demi_protocol::agent::RunStatus;
use demi_protocol::event::{AgentEvent, QueuedMessage, WidgetPlacement};
use demi_protocol::ids::{AgentId, RequestId, Timestamp};
use demi_protocol::interaction::{
    CloseOutcome, InteractionRequest, InteractionResponse, RequestBody,
};
use demi_protocol::meta::{DemiMeta, Origin};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn codec() -> PiCodec {
    PiCodec::new(AgentId::from("w1"), 1, "s1", "/repo")
}

fn feed(c: &mut PiCodec, recs: &[Value]) -> Vec<AgentEvent> {
    recs.iter()
        .flat_map(|r| c.decode(r.to_string().as_bytes(), Timestamp(7)))
        .filter_map(|d| match d {
            Decoded::Event(e) => Some(e),
            _ => None,
        })
        .collect()
}

#[test]
fn logged_origins_reach_normalized_users_in_delivery_order_and_replay() {
    // Pi echoes no `_meta`; follow-up is submitted first but steer arrives first.
    let records = vec![
        (
            true,
            json!({"type":"prompt","id":"d1","message":"initial","_meta":{"demi":{"origin":"human"}}}),
        ),
        (
            false,
            json!({"type":"message_end","message":{"role":"user","content":"initial"}}),
        ),
        (
            false,
            json!({"type":"response","command":"prompt","id":"d1","success":true,"data":{"disposition":"started"}}),
        ),
        (
            true,
            json!({"type":"prompt","id":"d2","message":"follow","streamingBehavior":"followUp","_meta":{"demi":{"origin":"director"}}}),
        ),
        (
            false,
            json!({"type":"response","command":"prompt","id":"d2","success":true,"data":{"disposition":"queued"}}),
        ),
        (
            true,
            json!({"type":"prompt","id":"d3","message":"steer","streamingBehavior":"steer","_meta":{"demi":{"origin":"agent"}}}),
        ),
        (
            false,
            json!({"type":"response","command":"prompt","id":"d3","success":true,"data":{"disposition":"queued"}}),
        ),
        (
            false,
            json!({"type":"queue_update","steering":[],"followUp":["follow"]}),
        ),
        (
            false,
            json!({"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"steer"}]}}),
        ),
        (false, json!({"type":"agent_settled","aborted":true})),
        (
            false,
            json!({"type":"queue_update","steering":[],"followUp":[]}),
        ),
        (
            false,
            json!({"type":"message_end","message":{"role":"user","content":"follow"}}),
        ),
        (
            true,
            json!({"type":"prompt","id":"d4","message":"Demi: re-check, then continue","_meta":{"demi":{"origin":"demi"}}}),
        ),
        (
            false,
            json!({"type":"message_end","message":{"role":"user","content":"Demi: re-check, then continue"}}),
        ),
    ];
    let decode = || {
        let mut c = codec();
        records
            .iter()
            .flat_map(|(input, r)| {
                if *input {
                    c.decode_input(r.to_string().as_bytes(), Timestamp(7))
                } else {
                    feed(&mut c, std::slice::from_ref(r))
                }
            })
            .collect::<Vec<_>>()
    };
    let live = decode();
    let origins = live
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Update(SessionUpdate::UserMessageChunk(c)) => {
                Some(DemiMeta::read(c.meta.as_ref()).origin)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    use demi_protocol::meta::Origin::*;
    assert_eq!(
        origins,
        [Some(Human), Some(Agent), Some(Director), Some(Demi)]
    );
    assert_eq!(
        decode(),
        live,
        "a fresh reducer rebuilds attribution from both log directions"
    );
}

#[test]
fn refused_handled_and_cleared_prompts_cannot_attribute_a_later_identical_user() {
    for disposition in ["refused", "handled", "cleared"] {
        let mut c = codec();
        c.decode_input(br#"{"type":"prompt","id":"d1","message":"same","streamingBehavior":"followUp","_meta":{"demi":{"origin":"director"}}}"#, Timestamp(1));
        feed(
            &mut c,
            &[
                json!({"type":"response","command":"prompt","id":"d1","success":disposition != "refused",
            "data":{"disposition":if disposition == "cleared" { "queued" } else { disposition }}}),
            ],
        );
        if disposition == "cleared" {
            c.decode_input(br#"{"type":"clear_queue","id":"d2"}"#, Timestamp(2));
            feed(
                &mut c,
                &[
                    json!({"type":"response","command":"clear_queue","id":"d2","success":true,
                "data":{"steering":[],"followUp":["same"]}}),
                ],
            );
        }
        let events = feed(
            &mut c,
            &[json!({"type":"message_end","message":{"role":"user","content":"same"}})],
        );
        assert!(
            matches!(&events[..], [AgentEvent::Update(SessionUpdate::UserMessageChunk(chunk))]
            if DemiMeta::read(chunk.meta.as_ref()).origin.is_none()),
            "{disposition}: {events:?}"
        );
    }
}

#[test]
fn ambiguous_or_transformed_users_are_not_falsely_attributed() {
    let mut c = codec();
    for (id, origin) in [("d1", "human"), ("d2", "agent")] {
        let r =
            json!({"type":"prompt","id":id,"message":"same","_meta":{"demi":{"origin":origin}}});
        c.decode_input(r.to_string().as_bytes(), Timestamp(1));
    }
    let events = feed(
        &mut c,
        &[
            json!({"type":"message_end","message":{"role":"user","content":"transformed"}}),
            json!({"type":"message_end","message":{"role":"user","content":"same"}}),
            json!({"type":"message_end","message":{"role":"user","content":"same"}}),
        ],
    );
    assert!(events.iter().all(
        |e| matches!(e, AgentEvent::Update(SessionUpdate::UserMessageChunk(chunk))
        if DemiMeta::read(chunk.meta.as_ref()).origin.is_none())
    ));
}

fn opened(events: &[AgentEvent]) -> &InteractionRequest {
    events
        .iter()
        .find_map(|e| match e {
            AgentEvent::InteractionOpen(r) => Some(r),
            _ => None,
        })
        .expect("an interaction")
}

fn answer(v: impl Into<ElicitationContentValue>) -> InteractionResponse {
    let content = BTreeMap::from([("answer".to_owned(), v.into())]);
    let accept = ElicitationAction::Accept(ElicitationAcceptAction::new().content(content));
    InteractionResponse::Elicitation(CreateElicitationResponse::new(accept))
}

/// Encodes a command and decodes its lines back as the shim would log them,
/// returning the lines and the events the input side produced.
fn run(c: &mut PiCodec, cmd: AgentCommand) -> Result<(Vec<String>, Vec<AgentEvent>), EncodeError> {
    let lines = c.encode(&cmd)?;
    let events = lines
        .iter()
        .flat_map(|l| c.decode_input(l.as_bytes(), Timestamp(8)))
        .collect();
    Ok((lines, events))
}

fn respond(c: &mut PiCodec, native: &str, r: InteractionResponse) -> Result<Value, EncodeError> {
    let (lines, _) = run(
        c,
        AgentCommand::Respond {
            native_id: native.into(),
            response: r,
        },
    )?;
    assert_eq!(lines.len(), 1);
    Ok(serde_json::from_str(&lines[0]).unwrap())
}

fn statuses(events: &[AgentEvent]) -> Vec<(RunStatus, Option<String>)> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Status { status, detail } => Some((*status, detail.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn select_dialog_becomes_a_form_and_answers_with_the_option() {
    let mut c = codec();
    let ev = feed(
        &mut c,
        &[
            json!({"type": "extension_ui_request", "id": "u1", "method": "select",
        "title": "Which?", "options": ["red", "blue"], "timeout": 5000}),
        ],
    );
    let req = opened(&ev);
    assert_eq!(
        (req.id.0.as_str(), req.native_id.as_str(), req.created_at),
        ("w1/L1/u1", "u1", Timestamp(7))
    );
    let RequestBody::Elicitation(el) = &req.body else {
        panic!("form expected")
    };
    assert_eq!(el.message, "Which?");
    let ElicitationMode::Form(form) = &el.mode else {
        panic!("form mode")
    };
    let ElicitationPropertySchema::String(p) = &form.requested_schema.properties["answer"] else {
        panic!("string")
    };
    assert_eq!(
        p.enum_values.as_deref(),
        Some(&["red".to_owned(), "blue".to_owned()][..])
    );
    assert_eq!(DemiMeta::read(el.meta.as_ref()).timeout_ms, Some(5000));
    assert_eq!(statuses(&ev), [(RunStatus::WaitingInput, None)]);
    assert_eq!(c.open_dialogs().collect::<Vec<_>>(), ["u1"]);

    assert!(matches!(
        respond(&mut c, "u1", answer("green")),
        Err(EncodeError::BadResponse(_))
    ));
    assert_eq!(
        respond(&mut c, "u1", answer("blue")).unwrap(),
        json!({"type": "extension_ui_response", "id": "u1", "value": "blue"})
    );
    assert_eq!(c.open_dialogs().count(), 0);
    assert!(matches!(
        respond(&mut c, "u1", answer("blue")),
        Err(EncodeError::UnknownRequest(_))
    ));
}

#[test]
fn confirm_input_and_editor_dialogs() {
    let mut c = codec();
    let ev = feed(
        &mut c,
        &[
            json!({"type": "extension_ui_request", "id": "c", "method": "confirm", "title": "Clear?", "message": "All lost."}),
            json!({"type": "extension_ui_request", "id": "i", "method": "input", "title": "Name", "placeholder": "type"}),
            json!({"type": "extension_ui_request", "id": "e", "method": "editor", "title": "Edit", "prefill": "a\nb"}),
        ],
    );
    let reqs: Vec<_> = ev
        .iter()
        .filter_map(|e| match e {
            AgentEvent::InteractionOpen(r) => Some(r),
            _ => None,
        })
        .collect();
    let RequestBody::Elicitation(confirm) = &reqs[0].body else {
        panic!()
    };
    assert_eq!(confirm.message, "Clear?\n\nAll lost.");
    let RequestBody::Elicitation(editor) = &reqs[2].body else {
        panic!()
    };
    assert_eq!(DemiMeta::read(editor.meta.as_ref()).multiline, Some(true));

    assert_eq!(
        respond(&mut c, "c", answer(false)).unwrap()["confirmed"],
        false
    );
    assert!(matches!(
        respond(&mut c, "i", answer(true)),
        Err(EncodeError::BadResponse(_))
    ));
    assert_eq!(respond(&mut c, "i", answer("bob")).unwrap()["value"], "bob");
    let decline = InteractionResponse::Elicitation(CreateElicitationResponse::new(
        ElicitationAction::Decline,
    ));
    assert_eq!(
        respond(&mut c, "e", decline).unwrap(),
        json!({"type": "extension_ui_response", "id": "e", "cancelled": true})
    );
}

#[test]
fn interrupt_cancels_dialogs_then_clears_queue_then_aborts() {
    let mut c = codec();
    feed(
        &mut c,
        &[json!({"type": "extension_ui_request", "id": "u9", "method": "input", "title": "x"})],
    );
    // Encoding alone changes nothing; the dialog closes when the cancel is
    // decoded back from the log.
    c.encode(&AgentCommand::Interrupt).unwrap();
    assert_eq!(c.open_dialogs().count(), 1);
    let mut c = codec();
    feed(
        &mut c,
        &[json!({"type": "extension_ui_request", "id": "u9", "method": "input", "title": "x"})],
    );
    let encoded = c.encode_with_responses(&AgentCommand::Interrupt).unwrap();
    assert_eq!(encoded.response_ids, ["d1", "d2"]);
    assert_eq!(
        encoded.lines,
        [
            r#"{"type":"extension_ui_response","id":"u9","cancelled":true}"#,
            r#"{"id":"d1","type":"clear_queue"}"#,
            r#"{"id":"d2","type":"abort"}"#,
        ]
    );
    let lines = encoded.lines;
    let events: Vec<_> = lines
        .iter()
        .flat_map(|line| c.decode_input(line.as_bytes(), Timestamp(7)))
        .collect();
    assert_eq!(
        events,
        [AgentEvent::InteractionClose {
            request_id: RequestId("w1/L1/u9".into()),
            outcome: CloseOutcome::Cancelled
        }]
    );
    let v: Vec<Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        v,
        [
            json!({"type": "extension_ui_response", "id": "u9", "cancelled": true}),
            json!({"id": "d1", "type": "clear_queue"}),
            json!({"id": "d2", "type": "abort"}),
        ]
    );
    assert_eq!(c.open_dialogs().count(), 0);
    assert!(lines.iter().all(|l| !l.contains('\n')));
}

#[test]
fn send_encoding_exposes_its_prompt_response_id() {
    let encoded = codec()
        .encode_with_responses(&AgentCommand::Send {
            text: "delivery text".into(),
            mode: SendMode::FollowUp,
            origin: Origin::Demi,
        })
        .unwrap();

    assert_eq!(encoded.lines.len(), 1);
    let prompt: Value = serde_json::from_str(&encoded.lines[0]).unwrap();
    assert_eq!(prompt["type"], "prompt");
    assert_eq!(prompt["id"], "d1");
    assert_eq!(encoded.response_ids, ["d1"]);
}

#[test]
fn send_always_prompts_with_streaming_behavior() {
    let mut c = codec();
    let send = |c: &mut PiCodec, mode| -> Value {
        serde_json::from_str(
            &c.encode(&AgentCommand::Send {
                text: "hi\nthere".into(),
                mode,
                origin: demi_protocol::meta::Origin::Human,
            })
            .unwrap()[0],
        )
        .unwrap()
    };
    assert_eq!(
        send(&mut c, SendMode::Auto),
        json!({"id": "d1", "type": "prompt", "message": "hi\nthere", "streamingBehavior": "steer",
            "_meta": {"demi": {"origin": "human"}}})
    );
    assert_eq!(send(&mut c, SendMode::Steer)["streamingBehavior"], "steer");
    assert_eq!(
        send(&mut c, SendMode::FollowUp)["streamingBehavior"],
        "followUp"
    );
    let compact = c
        .encode(&AgentCommand::Compact {
            instructions: Some("keep diffs".into()),
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&compact[0]).unwrap()["customInstructions"],
        "keep diffs"
    );
    let m = c
        .encode(&AgentCommand::SetModel {
            provider: "anthropic".into(),
            model: "sonnet".into(),
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&m[0]).unwrap()["modelId"],
        "sonnet"
    );
}

#[test]
fn rpc_control_commands_have_exact_shapes_and_response_ids() {
    let mut c = codec();
    let cases = [
        (
            AgentCommand::GetCommands,
            json!({"id":"d1","type":"get_commands"}),
        ),
        (
            AgentCommand::Compact {
                instructions: Some("preserve the plan".into()),
            },
            json!({"id":"d2","type":"compact","customInstructions":"preserve the plan"}),
        ),
        (
            AgentCommand::SetModel {
                provider: "fake".into(),
                model: "m2".into(),
            },
            json!({"id":"d3","type":"set_model","provider":"fake","modelId":"m2"}),
        ),
        (
            AgentCommand::SetThinking("high".into()),
            json!({"id":"d4","type":"set_thinking_level","level":"high"}),
        ),
        (
            AgentCommand::GetModels,
            json!({"id":"d5","type":"get_available_models"}),
        ),
        (
            AgentCommand::GetThinkingLevels,
            json!({"id":"d6","type":"get_available_thinking_levels"}),
        ),
        (
            AgentCommand::SetSessionName {
                name: "feature".into(),
            },
            json!({"id":"d7","type":"set_session_name","name":"feature"}),
        ),
        (
            AgentCommand::ExportHtml {
                output_path: Some("/tmp/session.html".into()),
            },
            json!({"id":"d8","type":"export_html","outputPath":"/tmp/session.html"}),
        ),
        (
            AgentCommand::LastAssistantText,
            json!({"id":"d9","type":"get_last_assistant_text"}),
        ),
    ];
    for (command, expected) in cases {
        let encoded = c.encode_with_responses(&command).unwrap();
        assert_eq!(encoded.lines.len(), 1);
        assert_eq!(
            serde_json::from_str::<Value>(&encoded.lines[0]).unwrap(),
            expected
        );
        assert_eq!(encoded.response_ids, [expected["id"].as_str().unwrap()]);
    }
}

#[test]
fn rpc_commands_preserve_literal_wire_bytes_and_correlation() {
    // Keep these expectations independent of the adapter's private vocabulary.
    let cases = [
        (AgentCommand::GetState, r#"{"id":"d1","type":"get_state"}"#),
        (
            AgentCommand::GetStats,
            r#"{"id":"d1","type":"get_session_stats"}"#,
        ),
        (
            AgentCommand::GetCommands,
            r#"{"id":"d1","type":"get_commands"}"#,
        ),
        (
            AgentCommand::GetModels,
            r#"{"id":"d1","type":"get_available_models"}"#,
        ),
        (
            AgentCommand::GetThinkingLevels,
            r#"{"id":"d1","type":"get_available_thinking_levels"}"#,
        ),
        (
            AgentCommand::LastAssistantText,
            r#"{"id":"d1","type":"get_last_assistant_text"}"#,
        ),
        (AgentCommand::Dequeue, r#"{"id":"d1","type":"clear_queue"}"#),
        (
            AgentCommand::Compact { instructions: None },
            r#"{"id":"d1","type":"compact"}"#,
        ),
        (
            AgentCommand::Compact {
                instructions: Some("keep\nplan".into()),
            },
            r#"{"id":"d1","type":"compact","customInstructions":"keep\nplan"}"#,
        ),
        (
            AgentCommand::SetSessionName {
                name: "name".into(),
            },
            r#"{"id":"d1","type":"set_session_name","name":"name"}"#,
        ),
        (
            AgentCommand::ExportHtml { output_path: None },
            r#"{"id":"d1","type":"export_html"}"#,
        ),
        (
            AgentCommand::ExportHtml {
                output_path: Some("out.html".into()),
            },
            r#"{"id":"d1","type":"export_html","outputPath":"out.html"}"#,
        ),
        (
            AgentCommand::SetModel {
                provider: "fake".into(),
                model: "m".into(),
            },
            r#"{"id":"d1","type":"set_model","provider":"fake","modelId":"m"}"#,
        ),
        (
            AgentCommand::SetThinking("high".into()),
            r#"{"id":"d1","type":"set_thinking_level","level":"high"}"#,
        ),
        (
            AgentCommand::Hydrate { since: None },
            r#"{"id":"d1","type":"get_entries"}"#,
        ),
        (
            AgentCommand::Hydrate {
                since: Some("leaf".into()),
            },
            r#"{"id":"d1","type":"get_entries","since":"leaf"}"#,
        ),
        (
            AgentCommand::Send {
                text: "hi\nthere".into(),
                mode: SendMode::Auto,
                origin: Origin::Human,
            },
            r#"{"id":"d1","type":"prompt","message":"hi\nthere","streamingBehavior":"steer","_meta":{"demi":{"origin":"human"}}}"#,
        ),
        (
            AgentCommand::Send {
                text: "hi".into(),
                mode: SendMode::Steer,
                origin: Origin::Human,
            },
            r#"{"id":"d1","type":"prompt","message":"hi","streamingBehavior":"steer","_meta":{"demi":{"origin":"human"}}}"#,
        ),
        (
            AgentCommand::Send {
                text: "hi".into(),
                mode: SendMode::FollowUp,
                origin: Origin::Human,
            },
            r#"{"id":"d1","type":"prompt","message":"hi","streamingBehavior":"followUp","_meta":{"demi":{"origin":"human"}}}"#,
        ),
    ];
    for (command, expected) in cases {
        let encoded = codec().encode_with_responses(&command).unwrap();
        assert_eq!(encoded.lines, [expected], "{command:?}");
        assert_eq!(encoded.response_ids, ["d1"], "{command:?}");
    }
}

fn state_request(c: &mut PiCodec) -> Value {
    let (lines, _) = run(c, AgentCommand::GetState).unwrap();
    let input: Value = serde_json::from_str(&lines[0]).unwrap();
    json!({"type":"response","command":"get_state","id":input["id"],"success":true,
        "data":{"isStreaming":false,"isCompacting":false,"pendingMessageCount":0}})
}

#[test]
fn idle_requires_each_prompt_receipt_before_a_fresh_state_sample() {
    for receipt in [
        json!({"success":true,"data":{"disposition":"started"}}),
        json!({"success":true,"data":{"disposition":"queued"}}),
        json!({"success":true,"data":{"disposition":"handled"}}),
        json!({"success":false,"error":"preflight rejected"}),
    ] {
        let mut c = codec();
        c.decode_input(
            br#"{"type":"prompt","id":"d1","message":"one"}"#,
            Timestamp(1),
        );
        c.decode_input(
            br#"{"type":"prompt","id":"d2","message":"two"}"#,
            Timestamp(2),
        );
        let early_state = state_request(&mut c);
        feed(
            &mut c,
            &[
                early_state.clone(),
                json!({"type":"agent_settled","aborted":false}),
            ],
        );
        assert!(
            c.is_busy(),
            "idle/settlement must not discard pending preflight"
        );
        assert!(!c.idle_confirmed());
        // Strangers, missing ids, and other commands are not receipts.
        feed(
            &mut c,
            &[
                json!({"type":"response","command":"prompt","id":"stranger","success":true}),
                json!({"type":"response","command":"prompt","success":false}),
                json!({"type":"response","command":"get_session_stats","id":"d1","success":true}),
                json!({"type":"response","command":"prompt","id":"d1"}),
            ],
        );
        assert!(c.is_busy());
        let mut first = receipt.clone();
        first["type"] = json!("response");
        first["command"] = json!("prompt");
        first["id"] = json!("d1");
        feed(
            &mut c,
            &[first, json!({"type":"agent_settled","aborted":true})],
        );
        assert!(c.is_busy(), "second prompt still awaits a receipt");
        let during_preflight = state_request(&mut c);
        let mut second = receipt.clone();
        second["type"] = json!("response");
        second["command"] = json!("prompt");
        second["id"] = json!("d2");
        feed(&mut c, &[second, during_preflight, early_state]);
        assert!(!c.is_busy());
        assert!(
            !c.idle_confirmed(),
            "even a late state reply predating receipts is stale"
        );
        let fresh_state = state_request(&mut c);
        feed(&mut c, &[fresh_state]);
        assert!(c.idle_confirmed());
    }
}

#[test]
fn prompt_acceptance_is_not_run_completion() {
    let mut c = codec();
    c.decode_input(
        br#"{"type":"prompt","id":"d1","message":"one"}"#,
        Timestamp(1),
    );
    feed(
        &mut c,
        &[
            json!({"type":"response","command":"prompt","id":"d1","success":true,"data":{"disposition":"started"}}),
            json!({"type":"agent_start"}),
        ],
    );
    assert!(c.is_busy());
    let mut busy_state = state_request(&mut c);
    busy_state["data"]["isStreaming"] = json!(true);
    feed(&mut c, &[busy_state]);
    assert!(!c.idle_confirmed());
    assert!(c.is_busy());
    feed(&mut c, &[json!({"type":"agent_settled","aborted":false})]);
    assert!(!c.is_busy());
    assert!(!c.idle_confirmed());
    let idle = state_request(&mut c);
    feed(&mut c, &[idle]);
    assert!(c.idle_confirmed());
    c.decode_input(
        br#"{"type":"prompt","id":"d9","message":"next"}"#,
        Timestamp(9),
    );
    assert!(!c.idle_confirmed());
    assert!(c.is_busy());
}

#[test]
fn an_abort_is_not_reported_as_an_error_but_a_real_failure_is() {
    let failed_turn = |aborted: bool| {
        let mut c = codec();
        feed(
            &mut c,
            &[
                json!({"type": "agent_start"}),
                json!({"type": "message_start", "message": {"role": "assistant", "content": [], "provider": "p", "model": "m"}}),
                json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "boom"}}),
                json!({"type": "agent_settled", "aborted": aborted}),
            ],
        )
    };
    let aborted = failed_turn(true);
    assert!(
        !aborted
            .iter()
            .any(|e| matches!(e, AgentEvent::Update(SessionUpdate::Notice(_))))
    );
    assert_eq!(
        statuses(&aborted).last().unwrap(),
        &(RunStatus::Idle, Some("interrupted".into()))
    );

    let failed = failed_turn(false);
    let notice = failed.iter().find_map(|e| match e {
        AgentEvent::Update(SessionUpdate::Notice(n)) => Some(n),
        _ => None,
    });
    let n = notice.expect("error notice");
    assert_eq!(
        (&n.severity, n.description.as_deref()),
        (&NoticeSeverity::Error, Some("boom"))
    );
    assert_eq!(statuses(&failed).last().unwrap(), &(RunStatus::Idle, None));
}

#[test]
fn pi_1_4_aborted_stop_reason_fixture_is_an_interrupt_not_a_failure() {
    let mut c = codec();
    let mut events = Vec::new();
    for line in include_str!("fixtures/pi-1.4.0-aborted-stop-reason.jsonl").lines() {
        let decoded = c.decode(line.as_bytes(), Timestamp(7));
        for record in decoded {
            match record {
                Decoded::Event(AgentEvent::Raw(raw)) => {
                    panic!("synthetic Pi 1.4 fixture contains an unknown record: {raw}")
                }
                Decoded::Event(event) => events.push(event),
                Decoded::Response(response) => panic!("unexpected RPC response: {response:?}"),
                _ => {}
            }
        }
    }

    assert_eq!(
        statuses(&events).last().unwrap(),
        &(RunStatus::Idle, Some("interrupted".into()))
    );
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::Update(SessionUpdate::Notice(notice))
            if notice.severity == NoticeSeverity::Error
    )));
}

#[test]
fn edit_tools_carry_diffs_and_status_changes_are_deduplicated() {
    let mut c = codec();
    let args = json!({"path": "/repo/src/a.rs", "edits": [{"oldText": "a", "newText": "b"}, {"oldText": "c", "newText": "d"}]});
    let ev = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "message_start", "message": {"role": "assistant", "content": []}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "x"}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "y"}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "toolcall_start", "contentIndex": 1, "id": "t1", "toolName": "edit"}}),
            json!({"type": "tool_execution_start", "toolCallId": "t1", "toolName": "edit", "args": args}),
            json!({"type": "tool_execution_end", "toolCallId": "t1", "toolName": "edit", "result": {"content": [{"type": "text", "text": "ok"}]}, "isError": false}),
        ],
    );
    assert_eq!(
        statuses(&ev),
        [
            (RunStatus::Thinking, None),
            (RunStatus::Tool, Some("edit".into())),
            (RunStatus::Thinking, None)
        ]
    );
    let updates: Vec<_> = ev
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Update(SessionUpdate::ToolCallUpdate(u)) => Some(u),
            _ => None,
        })
        .collect();
    assert_eq!(updates[0].fields.title.as_deref(), Some("edit src/a.rs"));
    let last = updates.last().unwrap();
    assert_eq!(last.fields.status, Some(ToolCallStatus::Completed));
    let content = last.fields.content.as_ref().unwrap();
    assert_eq!(content.len(), 2);
    let ToolCallContent::Diff(d) = &content[1] else {
        panic!("diff")
    };
    assert_eq!(
        (d.old_text.as_deref(), d.new_text.as_str()),
        (Some("c"), "d")
    );

    let ev = feed(
        &mut c,
        &[
            json!({"type": "tool_execution_start", "toolCallId": "t2", "toolName": "edit", "args": args}),
            json!({"type": "tool_execution_end", "toolCallId": "t2", "toolName": "edit", "result": {"content": [{"type": "text", "text": "no match"}]}, "isError": true}),
        ],
    );
    let AgentEvent::Update(SessionUpdate::ToolCallUpdate(end)) = ev
        .iter()
        .rev()
        .find(|e| matches!(e, AgentEvent::Update(_)))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(end.fields.status, Some(ToolCallStatus::Failed));
    assert!(matches!(
        &end.fields.content.as_ref().unwrap()[0],
        ToolCallContent::Content(_)
    ));
}

#[test]
fn session_stats_become_usage() {
    let mut c = codec();
    let out = feed(
        &mut c,
        &[
            json!({"type": "message_start", "message": {"role": "assistant", "content": [], "provider": "openai-codex", "model": "gpt-6-luna"}}),
            json!({"id": "d4", "type": "response", "command": "get_session_stats", "success": true, "data": {
            "tokens": {"input": 6838, "output": 45, "cacheRead": 2048, "cacheWrite": 0},
            "cost": 0.0007, "contextUsage": {"tokens": 2290, "contextWindow": 272000, "percent": 0.84}}}),
        ],
    );
    let AgentEvent::Usage(u) = &out[0] else {
        panic!("usage")
    };
    assert_eq!(
        (u.input, u.output, u.cache_read, u.cost_usd),
        (6838, 45, 2048, Some(0.0007))
    );
    let ctx = u.context.unwrap();
    assert_eq!(
        (ctx.used, ctx.window, ctx.percent),
        (Some(2290), 272000, Some(0.84))
    );
    assert_eq!(u.model.as_deref(), Some("openai-codex/gpt-6-luna"));
}

#[test]
fn rejected_commands_and_malformed_records() {
    let mut c = codec();
    let raw = c.decode(
        b"{\"type\":\"response\",\"command\":\"parse\",\"success\":false,\"error\":\"bad\"}",
        Timestamp(0),
    );
    assert!(
        matches!(&raw[0], Decoded::Event(AgentEvent::Update(SessionUpdate::Notice(n))) if n.severity == NoticeSeverity::Warning)
    );
    assert!(matches!(&raw[1], Decoded::Response(r) if !r.success && r.command == "parse"));
    let unknown = c.decode(
        br#"{"type":"response","command":"future_command","id":"d51","success":true,"data":{"new":42}}"#,
        Timestamp(0),
    );
    assert!(matches!(unknown.as_slice(), [Decoded::Response(r)]
        if r.command == "future_command" && r.id.as_deref() == Some("d51") && r.data == json!({"new":42})));
    assert!(
        c.decode_input(br#"{"id":"d51","type":"future_command"}"#, Timestamp(0))
            .is_empty()
    );
    assert_eq!(
        c.encode(&AgentCommand::GetState).unwrap(),
        [r#"{"id":"d52","type":"get_state"}"#]
    );

    for bad in [
        &b"not json"[..],
        b"{\"no\":\"type\"}",
        b"{\"type\":\"from_the_future\"}",
        b"[1,2]",
        b"\xff\xfe",
    ] {
        let d = c.decode(bad, Timestamp(0));
        assert!(
            matches!(d.as_slice(), [Decoded::Event(AgentEvent::Raw(_))]),
            "{bad:?} -> {d:?}"
        );
    }
}

#[test]
fn notify_status_and_widget_requests() {
    let mut c = codec();
    let ev = feed(
        &mut c,
        &[
            json!({"type": "extension_ui_request", "id": "n", "method": "notify", "message": "careful", "notifyType": "warning"}),
            json!({"type": "extension_ui_request", "id": "s", "method": "setStatus", "statusKey": "mcp", "statusText": "2 servers"}),
            json!({"type": "extension_ui_request", "id": "s2", "method": "setStatus", "statusKey": "mcp"}),
            json!({"type": "extension_ui_request", "id": "w", "method": "setWidget", "widgetKey": "todo", "widgetLines": ["a", "b"]}),
            json!({"type": "extension_ui_request", "id": "t", "method": "setTitle", "title": "pi"}),
        ],
    );
    assert!(
        matches!(&ev[0], AgentEvent::Update(SessionUpdate::Notice(n)) if n.severity == NoticeSeverity::Warning && n.title == "careful")
    );
    assert_eq!(
        ev[1],
        AgentEvent::StatusLine {
            key: "mcp".into(),
            text: Some("2 servers".into())
        }
    );
    assert_eq!(
        ev[2],
        AgentEvent::StatusLine {
            key: "mcp".into(),
            text: None
        }
    );
    assert_eq!(
        ev[3],
        AgentEvent::Widget {
            key: "todo".into(),
            lines: Some(vec!["a".into(), "b".into()]),
            placement: WidgetPlacement::AboveEditor,
        }
    );
    assert_eq!(ev.len(), 4);
    assert_eq!(c.open_dialogs().count(), 0);
}

#[test]
fn a_successful_retry_is_not_reported_as_a_failure() {
    let mut c = codec();
    let ev = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "529 overloaded"}}),
            json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 3, "delayMs": 1, "errorMessage": "529 overloaded"}),
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "stop"}}),
            json!({"type": "auto_retry_end", "success": true, "attempt": 2}),
            json!({"type": "agent_settled", "aborted": false}),
        ],
    );
    assert!(
        !ev.iter()
            .any(|e| matches!(e, AgentEvent::Update(SessionUpdate::Notice(_)))),
        "{ev:?}"
    );

    // Exhausted retries are reported once, at settlement (not on both the
    // retry event and the held assistant error).
    let ev = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "gave up"}}),
            json!({"type": "auto_retry_end", "success": false, "attempt": 3, "finalError": "gave up"}),
            json!({"type": "agent_settled", "aborted": false}),
        ],
    );
    let notices: Vec<_> = ev
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Update(SessionUpdate::Notice(n)) => Some(n),
            _ => None,
        })
        .collect();
    assert_eq!(notices.len(), 1, "one final error notice: {ev:?}");
    assert_eq!(notices[0].description.as_deref(), Some("gave up"));
    assert_eq!(statuses(&ev).last(), Some(&(RunStatus::Idle, None)));
}

#[test]
fn pi_rate_limit_patterns_match_usage_errors_and_exhausted_retries() {
    let mut c = codec();
    let codex = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "You have hit your ChatGPT usage limit (Plus plan). Try again in ~5 min."}}),
            json!({"type": "agent_settled", "aborted": false}),
        ],
    );
    assert_eq!(
        statuses(&codex).last(),
        Some(&(
            RunStatus::RateLimited,
            Some("You have hit your ChatGPT usage limit (Plus plan). Try again in ~5 min.".into())
        ))
    );
    assert!(codex.iter().any(|event| matches!(event, AgentEvent::Update(SessionUpdate::Notice(n)) if n.title == "rate limited")));

    let mut c = codec();
    let exhausted = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "HTTP 429"}}),
            json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 2, "delayMs": 1, "errorMessage": "HTTP 429"}),
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "429 TOO MANY REQUESTS"}}),
            json!({"type": "auto_retry_end", "success": false, "attempt": 2, "finalError": "429 TOO MANY REQUESTS"}),
            json!({"type": "agent_settled", "aborted": false}),
        ],
    );
    let notices = exhausted
        .iter()
        .filter(|event| matches!(event, AgentEvent::Update(SessionUpdate::Notice(_))))
        .count();
    assert_eq!(
        notices, 1,
        "the retry and assistant errors are deduplicated: {exhausted:?}"
    );
    assert_eq!(
        statuses(&exhausted).last().map(|(status, _)| *status),
        Some(RunStatus::RateLimited)
    );
}

#[test]
fn rate_limit_patterns_are_configurable_and_normal_errors_stay_errors() {
    let mut c = codec();
    c.set_rate_limit_patterns(&["custom window".to_owned()]);
    let matched = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "CUSTOM WINDOW exceeded"}}),
            json!({"type": "agent_settled", "aborted": false}),
        ],
    );
    assert_eq!(
        statuses(&matched).last().map(|(status, _)| *status),
        Some(RunStatus::RateLimited)
    );

    let mut c = codec();
    let normal = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "provider exploded"}}),
            json!({"type": "agent_settled", "aborted": false}),
        ],
    );
    assert_eq!(statuses(&normal).last(), Some(&(RunStatus::Idle, None)));
    assert!(normal.iter().any(|event| matches!(event, AgentEvent::Update(SessionUpdate::Notice(n)) if n.title == "turn failed")));
}

#[test]
fn rate_limit_errors_during_retry_abort_are_not_classified() {
    let mut c = codec();
    let backoff = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "429 rate limit"}}),
            json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 2, "delayMs": 1000, "errorMessage": "429 rate limit"}),
            json!({"type": "auto_retry_end", "success": false, "finalError": "Retry cancelled"}),
            json!({"type": "agent_settled", "aborted": true}),
        ],
    );
    assert!(!backoff.iter().any(|event| matches!(
        event,
        AgentEvent::Status {
            status: RunStatus::RateLimited,
            ..
        } | AgentEvent::Update(SessionUpdate::Notice(_))
    )));

    let mut c = codec();
    let streaming = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "429 rate limit"}}),
            json!({"type": "auto_retry_start", "attempt": 1, "maxAttempts": 2, "delayMs": 1, "errorMessage": "429 rate limit"}),
            json!({"type": "agent_start"}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "aborted", "errorMessage": "429 rate limit"}}),
            json!({"type": "auto_retry_end", "success": true}),
            json!({"type": "agent_settled", "aborted": true}),
        ],
    );
    assert!(!streaming.iter().any(|event| matches!(
        event,
        AgentEvent::Status {
            status: RunStatus::RateLimited,
            ..
        } | AgentEvent::Update(SessionUpdate::Notice(_))
    )));
}

#[test]
fn interrupted_tool_calls_are_closed_and_responses_close_requests() {
    let mut c = codec();
    let ev = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "toolcall_start", "contentIndex": 0, "id": "t1", "toolName": "bash"}}),
            json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "error", "errorMessage": "This operation was aborted"}}),
            json!({"type": "agent_settled", "aborted": true}),
        ],
    );
    let closed = ev.iter().any(|e| {
        matches!(e, AgentEvent::Update(SessionUpdate::ToolCallUpdate(u))
        if u.tool_call_id.to_string() == "t1" && u.fields.status == Some(ToolCallStatus::Failed))
    });
    assert!(closed, "{ev:?}");
    // The next settle has nothing left to close.
    let ev = feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "agent_settled", "aborted": false}),
        ],
    );
    assert!(
        !ev.iter()
            .any(|e| matches!(e, AgentEvent::Update(SessionUpdate::ToolCallUpdate(_))))
    );

    feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "tool_execution_start", "toolCallId": "t2", "toolName": "ask_user_question", "args": {}}),
            json!({"type": "extension_ui_request", "id": "q", "method": "input", "title": "?"}),
        ],
    );
    let (_, events) = run(
        &mut c,
        AgentCommand::Respond {
            native_id: "q".into(),
            response: answer("hi"),
        },
    )
    .unwrap();
    assert_eq!(
        events,
        [
            AgentEvent::InteractionClose {
                request_id: RequestId("w1/L1/q".into()),
                outcome: CloseOutcome::Answered
            },
            AgentEvent::Status {
                status: RunStatus::Tool,
                detail: None
            },
        ]
    );

    // A harness that dies mid-tool with a dialog open: everything closes.
    feed(
        &mut c,
        &[json!({"type": "extension_ui_request", "id": "q2", "method": "confirm", "title": "?"})],
    );
    let fin = c.finish();
    assert!(fin.iter().any(|e| matches!(e, AgentEvent::Update(SessionUpdate::ToolCallUpdate(u)) if u.tool_call_id.to_string() == "t2")));
    assert!(fin.contains(&AgentEvent::InteractionClose {
        request_id: RequestId("w1/L1/q2".into()),
        outcome: CloseOutcome::Expired
    }));
    assert_eq!(c.open_dialogs().count(), 0);
}

#[test]
fn dialog_timeouts_expire_at_the_deadline() {
    let mut c = codec();
    // Opened at t=7 with a 100 ms timeout: due at 107.
    feed(
        &mut c,
        &[
            json!({"type": "agent_start"}),
            json!({"type": "extension_ui_request", "id": "t", "method": "confirm", "title": "?", "timeout": 100}),
            json!({"type": "extension_ui_request", "id": "n", "method": "confirm", "title": "?"}),
        ],
    );
    assert_eq!(c.next_deadline(), Some(Timestamp(107)));
    assert!(c.expire(Timestamp(106)).is_empty());
    assert_eq!(
        c.expire(Timestamp(107)),
        [AgentEvent::InteractionClose {
            request_id: RequestId("w1/L1/t".into()),
            outcome: CloseOutcome::Expired
        }]
    );
    assert_eq!(c.open_dialogs().collect::<Vec<_>>(), ["n"]);
    assert_eq!(c.next_deadline(), None);

    // During replay, the first record stamped past the deadline expires it.
    let mut c = codec();
    feed(
        &mut c,
        &[
            json!({"type": "extension_ui_request", "id": "t", "method": "input", "title": "?", "timeout": 100}),
        ],
    );
    let ev = c.decode(br#"{"type":"turn_end"}"#, Timestamp(500));
    assert!(ev.contains(&Decoded::Event(AgentEvent::InteractionClose {
        request_id: RequestId("w1/L1/t".into()),
        outcome: CloseOutcome::Expired
    })));
}

#[test]
fn input_side_restores_the_id_counter_and_ignores_strangers() {
    let mut c = codec();
    assert!(
        c.decode_input(br#"{"id":"d41","type":"abort"}"#, Timestamp(1))
            .is_empty()
    );
    assert!(c.decode_input(b"not json", Timestamp(1)).is_empty());
    // An answer to a dialog that isn't open closes nothing.
    assert!(
        c.decode_input(
            br#"{"type":"extension_ui_response","id":"zz","value":"x"}"#,
            Timestamp(1)
        )
        .is_empty()
    );
    let next: Value = serde_json::from_str(&c.encode(&AgentCommand::GetState).unwrap()[0]).unwrap();
    assert_eq!(next["id"], "d42");
}

/// Replaying a launch's whole log (both directions, in order) through a fresh
/// codec yields exactly the events the live codec produced, so a restarted
/// daemon can rebuild state and skip what it already emitted.
#[test]
fn replaying_the_log_reproduces_the_live_events() {
    enum Rec {
        Out(Value),
        In(String),
    }
    let mut live = codec();
    let mut log = Vec::new();
    let mut live_events = Vec::new();
    let out = |c: &mut PiCodec,
               log: &mut Vec<(u64, Rec)>,
               ev: &mut Vec<AgentEvent>,
               at: u64,
               v: Value| {
        ev.extend(
            c.decode(v.to_string().as_bytes(), Timestamp(at))
                .into_iter()
                .filter_map(|d| match d {
                    Decoded::Event(e) => Some(e),
                    _ => None,
                }),
        );
        log.push((at, Rec::Out(v)));
    };
    out(
        &mut live,
        &mut log,
        &mut live_events,
        1,
        json!({"type": "agent_start"}),
    );
    out(
        &mut live,
        &mut log,
        &mut live_events,
        2,
        json!({"type": "tool_execution_start", "toolCallId": "t1", "toolName": "ask_user_question", "args": {}}),
    );
    out(
        &mut live,
        &mut log,
        &mut live_events,
        3,
        json!({"type": "extension_ui_request", "id": "a", "method": "select", "title": "?", "options": ["x", "y"]}),
    );
    out(
        &mut live,
        &mut log,
        &mut live_events,
        4,
        json!({"type": "extension_ui_request", "id": "b", "method": "input", "title": "?", "timeout": 50}),
    );
    for line in live
        .encode(&AgentCommand::Respond {
            native_id: "a".into(),
            response: answer("y"),
        })
        .unwrap()
    {
        live_events.extend(live.decode_input(line.as_bytes(), Timestamp(5)));
        log.push((5, Rec::In(line)));
    }
    out(
        &mut live,
        &mut log,
        &mut live_events,
        90,
        json!({"type": "tool_execution_end", "toolCallId": "t1", "toolName": "ask_user_question", "result": {"content": []}, "isError": false}),
    );
    for line in live.encode(&AgentCommand::Interrupt).unwrap() {
        live_events.extend(live.decode_input(line.as_bytes(), Timestamp(91)));
        log.push((91, Rec::In(line)));
    }
    out(
        &mut live,
        &mut log,
        &mut live_events,
        92,
        json!({"type": "agent_settled", "aborted": true}),
    );

    // Another prompt can be in async input/auth preflight while Pi is idle.
    // Restart must preserve it even across an unrelated settled record.
    for line in live
        .encode(&AgentCommand::Send {
            text: "awaiting preflight".into(),
            mode: SendMode::Auto,
            origin: demi_protocol::meta::Origin::Human,
        })
        .unwrap()
    {
        live_events.extend(live.decode_input(line.as_bytes(), Timestamp(93)));
        log.push((93, Rec::In(line)));
    }
    out(
        &mut live,
        &mut log,
        &mut live_events,
        94,
        json!({"type":"agent_settled","aborted":false}),
    );

    let mut replay = codec();
    let mut replayed = Vec::new();
    for (at, rec) in &log {
        match rec {
            Rec::Out(v) => replayed.extend(
                replay
                    .decode(v.to_string().as_bytes(), Timestamp(*at))
                    .into_iter()
                    .filter_map(|d| match d {
                        Decoded::Event(e) => Some(e),
                        _ => None,
                    }),
            ),
            Rec::In(l) => replayed.extend(replay.decode_input(l.as_bytes(), Timestamp(*at))),
        }
    }
    assert_eq!(replayed, live_events);
    // Answered, then expired by time, with nothing left open.
    let closes: Vec<CloseOutcome> = live_events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::InteractionClose { outcome, .. } => Some(*outcome),
            _ => None,
        })
        .collect();
    assert_eq!(closes, [CloseOutcome::Answered, CloseOutcome::Expired]);
    assert_eq!(replay.open_dialogs().count(), 0);
    assert!(live.is_busy());
    assert!(
        replay.is_busy(),
        "pending preflight survives replay and settlement"
    );
    assert!(!replay.idle_confirmed());
    // The replayed codec allocates after the ids the live one sent.
    assert_eq!(
        replay.encode(&AgentCommand::GetState).unwrap(),
        live.encode(&AgentCommand::GetState).unwrap()
    );
}

#[test]
fn diff_paths_are_absolute_and_message_ids_carry_the_launch() {
    let mut c = PiCodec::new(AgentId::from("w1"), 3, "s1", "/repo");
    let ev = feed(
        &mut c,
        &[
            json!({"type": "message_start", "message": {"role": "assistant", "content": []}}),
            json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "contentIndex": 0, "delta": "x"}}),
            json!({"type": "tool_execution_start", "toolCallId": "t", "toolName": "write", "args": {"path": "src/new.rs", "content": "fn x() {}"}}),
        ],
    );
    let AgentEvent::Update(SessionUpdate::AgentMessageChunk(chunk)) = &ev[0] else {
        panic!("{ev:?}")
    };
    assert_eq!(chunk.message_id.as_ref().unwrap().to_string(), "L3m1");
    let diff = ev
        .iter()
        .find_map(|e| match e {
            AgentEvent::Update(SessionUpdate::ToolCallUpdate(u)) => u.fields.content.clone(),
            _ => None,
        })
        .unwrap();
    let ToolCallContent::Diff(d) = &diff[0] else {
        panic!()
    };
    assert_eq!(d.path, std::path::PathBuf::from("/repo/src/new.rs"));
}

#[test]
fn oversized_records_skip_agent_end_and_warn_otherwise() {
    let mut c = codec();
    let at = Timestamp(7);
    feed(
        &mut c,
        &[json!({"type":"agent_start"}), json!({"type":"turn_start"})],
    );
    // The run's huge agent_end is dropped silently; agent_settled still ends it.
    let end = br#"{"type":"agent_end","messages":[{"role":"user","content":"#;
    assert!(c.decode_oversized(end, 9 << 20, at).is_empty());
    let settled = feed(&mut c, &[json!({"type":"agent_settled","aborted":false})]);
    assert_eq!(statuses(&settled), [(RunStatus::Idle, None)]);
    assert!(!c.is_busy());

    // Anything else is a bounded warning.
    let head = vec![b'x'; 1024];
    let mut big = br#"{"type":"tool_execution_end","result":""#.to_vec();
    big.extend(&head);
    let out = c.decode_oversized(&big, 12_345_678, at);
    let [Decoded::Event(AgentEvent::Update(SessionUpdate::Notice(n)))] = &out[..] else {
        panic!("{out:?}");
    };
    assert_eq!(n.severity, NoticeSeverity::Warning);
    let desc = n.description.as_deref().unwrap();
    assert!(
        desc.starts_with(
            "12345678 bytes, over the 8 MiB cap; it began: {\"type\":\"tool_execution_end\""
        ),
        "{desc}"
    );
    assert!(desc.len() < 300, "bounded: {}", desc.len());
}

#[test]
fn queue_updates_carry_demi_origins_and_widgets_their_placement() {
    let mut c = codec();
    for prompt in [
        r#"{"type":"prompt","id":"d1","message":"owner steer","streamingBehavior":"steer","_meta":{"demi":{"origin":"human"}}}"#,
        r#"{"type":"prompt","id":"d2","message":"worker result","streamingBehavior":"followUp","_meta":{"demi":{"origin":"demi"}}}"#,
    ] {
        c.decode_input(prompt.as_bytes(), Timestamp(1));
    }
    let ev = feed(
        &mut c,
        &[
            json!({"type":"queue_update","steering":["owner steer"],"followUp":["worker result","typed in pi"]}),
            json!({"type":"extension_ui_request","id":"u1","method":"setWidget","widgetKey":"plan",
                "widgetLines":["step 1"],"widgetPlacement":"belowEditor"}),
        ],
    );
    assert_eq!(
        ev[0],
        AgentEvent::Queue(vec![
            QueuedMessage {
                text: "owner steer".into(),
                follow_up: false,
                origin: Some(Origin::Human)
            },
            QueuedMessage {
                text: "worker result".into(),
                follow_up: true,
                origin: Some(Origin::Demi)
            },
            QueuedMessage {
                text: "typed in pi".into(),
                follow_up: true,
                origin: None
            },
        ])
    );
    assert_eq!(
        ev[1],
        AgentEvent::Widget {
            key: "plan".into(),
            lines: Some(vec!["step 1".into()]),
            placement: WidgetPlacement::BelowEditor,
        }
    );
}

#[test]
fn dequeue_clears_the_queue_without_aborting() {
    let mut c = codec();
    let lines = c.encode(&AgentCommand::Dequeue).unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let sent: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(sent["type"], "clear_queue");
}

#[test]
fn crafted_pi_1_5_images_decode_in_user_messages_and_tool_results() {
    use demi_protocol::acp::ContentBlock;
    use demi_protocol::transcript::Transcript;

    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
    let mut c = codec();
    let mut events = Vec::new();
    for line in include_str!("fixtures/pi-1.5.0-crafted-images.jsonl").lines() {
        for d in c.decode(line.as_bytes(), Timestamp(7)) {
            match d {
                Decoded::Event(AgentEvent::Raw(raw)) => panic!("unknown record: {raw}"),
                Decoded::Event(e) => events.push(e),
                _ => {}
            }
        }
    }
    let updates: Vec<&SessionUpdate> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Update(u) => Some(u),
            _ => None,
        })
        .collect();

    // The user's text, then its image as a chunk of the same message.
    let users: Vec<_> = updates
        .iter()
        .filter_map(|u| match u {
            SessionUpdate::UserMessageChunk(c) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), 2);
    assert!(
        matches!(&users[0].content, ContentBlock::Text(t) if t.text == "What is in this screenshot?")
    );
    assert!(matches!(&users[1].content,
        ContentBlock::Image(i) if i.mime_type == "image/png" && i.data == PNG_1X1));
    assert_eq!(users[0].message_id, users[1].message_id);

    // The read result keeps its note and its image; the raw copy drops the payload.
    let mut transcript = Transcript::default();
    for u in &updates {
        transcript.apply(Timestamp(7), u);
    }
    let entries = transcript.entries();
    assert!(matches!(&entries[1].update,
        SessionUpdate::UserMessageChunk(c) if matches!(c.content, ContentBlock::Image(_))));
    let call = entries
        .iter()
        .find_map(|e| match &e.update {
            SessionUpdate::ToolCall(t) => Some(t),
            _ => None,
        })
        .expect("read call");
    assert_eq!(call.status, ToolCallStatus::Completed);
    assert_eq!(call.content.len(), 2);
    assert!(matches!(&call.content[0],
        ToolCallContent::Content(c) if matches!(&c.content, ContentBlock::Text(t) if t.text == "Read image file [image/png]")));
    assert!(matches!(&call.content[1],
        ToolCallContent::Content(c) if matches!(&c.content, ContentBlock::Image(i) if i.data == PNG_1X1)));
    let raw = call.raw_output.as_ref().unwrap();
    assert_eq!(raw["content"][1]["data"], "");
    assert_eq!(raw["content"][1]["omittedBytes"], PNG_1X1.len());
    assert_eq!(raw["content"][1]["mimeType"], "image/png");
}

#[test]
fn malformed_tool_result_shapes_do_not_panic_or_change_raw_data() {
    for result in [
        json!("a plain result"),
        json!(["array", {"type":"image", "data":"kept outside content"}]),
        json!(null),
        json!(42),
        json!(true),
        json!({"content":"not an array"}),
        json!({"content":{"type":"image", "data":"not an array"}}),
        json!({"content":[null, "text", [], {"type":"text", "text":"ok"}]}),
    ] {
        let mut c = codec();
        let events = feed(
            &mut c,
            &[
                json!({"type":"tool_execution_start", "toolCallId":"t1", "toolName":"read", "args":{"path":"shot.png"}}),
                json!({"type":"tool_execution_end", "toolCallId":"t1", "toolName":"read", "result":result, "isError":false}),
            ],
        );
        let raw = events
            .iter()
            .find_map(|e| match e {
                AgentEvent::Update(SessionUpdate::ToolCallUpdate(u)) => {
                    u.fields.raw_output.as_ref()
                }
                _ => None,
            })
            .expect("tool completion keeps raw output");
        assert_eq!(raw, &result);
    }
}

#[test]
fn oversized_image_payloads_are_dropped_but_still_marked() {
    use demi_adapters::pi::MAX_IMAGE_BASE64;
    use demi_protocol::acp::ContentBlock;

    let mut c = codec();
    let big = "A".repeat(MAX_IMAGE_BASE64 + 4);
    let events = feed(
        &mut c,
        &[
            json!({"type":"message_end","message":{"role":"user","content":[
            {"type":"image","data":big,"mimeType":"image/jpeg"}]}}),
        ],
    );
    let image = events.iter().find_map(|e| match e {
        AgentEvent::Update(SessionUpdate::UserMessageChunk(c)) => match &c.content {
            ContentBlock::Image(i) => Some(i),
            _ => None,
        },
        _ => None,
    });
    let image = image.expect("image chunk");
    assert_eq!(
        (image.data.as_str(), image.mime_type.as_str()),
        ("", "image/jpeg")
    );
}
