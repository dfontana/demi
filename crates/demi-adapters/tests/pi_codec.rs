use demi_adapters::command::{AgentCommand, SendMode};
use demi_adapters::pi::{Decoded, EncodeError, PiCodec};
use demi_protocol::acp::{
    CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction, ElicitationContentValue,
    ElicitationMode, ElicitationPropertySchema, NoticeSeverity, SessionUpdate, ToolCallContent,
    ToolCallStatus,
};
use demi_protocol::agent::RunStatus;
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::{AgentId, RequestId, Timestamp};
use demi_protocol::interaction::{
    CloseOutcome, InteractionRequest, InteractionResponse, RequestBody,
};
use demi_protocol::meta::DemiMeta;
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
            Decoded::Response(_) => None,
        })
        .collect()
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

fn respond(c: &mut PiCodec, native: &str, r: InteractionResponse) -> Result<Value, EncodeError> {
    let lines = c.encode(&AgentCommand::Respond {
        native_id: native.into(),
        response: r,
    })?;
    assert_eq!(lines.lines.len(), 1);
    Ok(serde_json::from_str(&lines.lines[0]).unwrap())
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
        ("w1/u1", "u1", Timestamp(7))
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
    let enc = c.encode(&AgentCommand::Interrupt).unwrap();
    assert_eq!(
        enc.events,
        [AgentEvent::InteractionClose {
            request_id: RequestId("w1/u9".into()),
            outcome: CloseOutcome::Cancelled
        }]
    );
    let lines = enc.lines;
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
fn send_always_prompts_with_streaming_behavior() {
    let mut c = codec();
    let send = |c: &mut PiCodec, mode| -> Value {
        serde_json::from_str(
            &c.encode(&AgentCommand::Send {
                text: "hi\nthere".into(),
                mode,
            })
            .unwrap()
            .lines[0],
        )
        .unwrap()
    };
    assert_eq!(
        send(&mut c, SendMode::Auto),
        json!({"id": "d1", "type": "prompt", "message": "hi\nthere", "streamingBehavior": "steer"})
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
        serde_json::from_str::<Value>(&compact.lines[0]).unwrap()["customInstructions"],
        "keep diffs"
    );
    let m = c
        .encode(&AgentCommand::SetModel {
            provider: "anthropic".into(),
            model: "sonnet".into(),
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&m.lines[0]).unwrap()["modelId"],
        "sonnet"
    );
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
            lines: Some(vec!["a".into(), "b".into()])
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

    // Exhausted retries do report the failure.
    let ev = feed(
        &mut c,
        &[
            json!({"type": "auto_retry_end", "success": false, "attempt": 3, "finalError": "gave up"}),
        ],
    );
    assert!(ev.iter().any(|e| matches!(e, AgentEvent::Update(SessionUpdate::Notice(n)) if n.description.as_deref() == Some("gave up"))));
    assert_eq!(statuses(&ev), [(RunStatus::Error, Some("gave up".into()))]);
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
    let enc = c
        .encode(&AgentCommand::Respond {
            native_id: "q".into(),
            response: answer("hi"),
        })
        .unwrap();
    assert_eq!(
        enc.events,
        [
            AgentEvent::InteractionClose {
                request_id: RequestId("w1/q".into()),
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
        request_id: RequestId("w1/q2".into()),
        outcome: CloseOutcome::Expired
    }));
    assert_eq!(c.open_dialogs().count(), 0);
    assert!(!c.close_dialog("nope"));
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
