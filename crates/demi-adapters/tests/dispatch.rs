//! Native dispatch presentation stays inside the Pi adapter, not the renderer.
use demi_adapters::pi::{Decoded, PiCodec, hydrate_entries};
use demi_protocol::{
    acp::{SessionUpdate, ToolCallStatus},
    event::AgentEvent,
    ids::{AgentId, Timestamp},
    meta::{DemiMeta, ExtraToolKind},
    transcript::Transcript,
};
use serde_json::{Value, json};

// The bridge returns a protocol AgentRow, not a renderer-specific partial shape.
fn row(name: &str, model: Option<&str>, thinking: Option<&str>) -> Value {
    json!({
        "id":"worker-id", "name":name, "role":"worker", "depth":1,
        "harness":"pi", "cwd":"/repo", "lifecycle":{"state":"starting"},
        "status":"starting", "openRequests":0, "subagentsRunning":0,
        "model":model, "thinking":thinking,
    })
}

fn dispatch(args: Value, result: Value, failed: bool) -> Vec<SessionUpdate> {
    let mut codec = PiCodec::new(AgentId::from("w1"), 1, "s1", "/repo");
    [
        json!({"type":"message_update","assistantMessageEvent":{"type":"toolcall_start","id":"t1","toolName":"dispatch"}}),
        json!({"type":"tool_execution_start","toolCallId":"t1","toolName":"dispatch","args":args}),
        json!({"type":"tool_execution_end","toolCallId":"t1","toolName":"dispatch","result":result,"isError":failed}),
    ]
    .into_iter()
    .flat_map(|r| codec.decode(r.to_string().as_bytes(), Timestamp(7)))
    .filter_map(|d| match d {
        Decoded::Event(AgentEvent::Update(u)) => Some(u),
        _ => None,
    })
    .collect()
}

#[test]
fn dispatch_title_uses_explicit_args_then_the_actual_returned_selection() {
    let result = json!({"content":[{"type":"text","text":"scout: starting\nraw row detail"}],"details":{"row":row("scout-2", Some("openai-codex/gpt-6-luna"), Some("max"))}});
    let updates = dispatch(
        json!({"name":"scout","model":"sol","thinking":"high","task":"long task should not dominate"}),
        result.clone(),
        false,
    );
    let SessionUpdate::ToolCall(start) = &updates[0] else {
        panic!()
    };
    let meta = DemiMeta::read(start.meta.as_ref());
    assert_eq!(
        meta.tool_kind, None,
        "dispatch output is the agent row, kept verbatim"
    );
    assert_eq!(meta.tool_title_has_metadata, Some(true));
    let SessionUpdate::ToolCallUpdate(args) = &updates[1] else {
        panic!()
    };
    assert_eq!(
        args.fields.title.as_deref(),
        Some("dispatch scout · sol · high")
    );
    let SessionUpdate::ToolCallUpdate(end) = updates.last().unwrap() else {
        panic!()
    };
    assert_eq!(
        end.fields.title.as_deref(),
        Some("dispatch scout-2 · gpt-6-luna · max")
    );
    assert_eq!(end.fields.raw_output.as_ref(), Some(&result));
    let mut transcript = Transcript::default();
    for update in updates {
        transcript.apply(Timestamp(7), &update);
    }
    let SessionUpdate::ToolCall(call) = &transcript.entries()[0].update else {
        panic!()
    };
    assert_eq!(call.title, "dispatch scout-2 · gpt-6-luna · max");
    assert_eq!(call.status, ToolCallStatus::Completed);
    assert_eq!(call.raw_output.as_ref(), Some(&result));
    assert!(
        serde_json::to_string(&call.content)
            .unwrap()
            .contains("raw row detail")
    );
}

#[test]
fn dispatch_title_marker_is_distinct_from_wait_and_result_delegates() {
    let mut codec = PiCodec::new(AgentId::from("w1"), 1, "s1", "/repo");
    for name in ["dispatch", "wait", "result"] {
        let record = json!({
            "type":"message_update",
            "assistantMessageEvent":{"type":"toolcall_start","id":format!("t-{name}"),"toolName":name}
        });
        let call = codec
            .decode(record.to_string().as_bytes(), Timestamp(7))
            .into_iter()
            .find_map(|decoded| match decoded {
                Decoded::Event(AgentEvent::Update(SessionUpdate::ToolCall(call))) => Some(call),
                _ => None,
            })
            .expect("tool start");
        let meta = DemiMeta::read(call.meta.as_ref());
        if name == "dispatch" {
            assert_eq!(meta.tool_title_has_metadata, Some(true));
            assert_eq!(meta.tool_kind, None);
        } else {
            assert_eq!(meta.tool_title_has_metadata, None);
            assert_eq!(meta.tool_kind, Some(ExtraToolKind::Delegate));
        }
    }
}

#[test]
fn hydrated_dispatch_results_use_the_same_normalized_title() {
    let data = json!({"leafId":"result", "entries":[
        {"id":"call", "type":"message", "message":{"role":"assistant", "content":[{"type":"toolCall", "id":"t1", "name":"dispatch", "arguments":{"name":"requested"}}]}},
        {"id":"result", "parentId":"call", "type":"message", "message":{"role":"toolResult", "toolCallId":"t1", "toolName":"dispatch", "isError":false, "content":[{"type":"text", "text":"raw starting row"}], "details":{"row":row("探索👩‍💻", Some("provider/luna"), Some("max"))}}}
    ]});
    let hydration = hydrate_entries(
        AgentId::from("w1"),
        std::path::Path::new("/repo"),
        &data,
        None,
        Timestamp(7),
    )
    .unwrap();
    let call = hydration
        .entries
        .iter()
        .find_map(|entry| match &entry.update {
            SessionUpdate::ToolCall(call) => Some(call),
            _ => None,
        })
        .unwrap();
    assert_eq!(call.title, "dispatch 探索👩‍💻 · luna · max");
    assert_eq!(call.status, ToolCallStatus::Completed);
    assert!(
        serde_json::to_string(&call.content)
            .unwrap()
            .contains("raw starting row")
    );
}

#[test]
fn inherited_dispatch_metadata_is_shown_only_when_returned_and_failures_stay_failures() {
    for (args, result, failed, expected) in [
        (
            json!({"task":"test"}),
            json!({"details":{"row":row("generated", Some("provider/sol"), Some("xhigh"))}}),
            false,
            Some("dispatch generated · sol · xhigh"),
        ),
        (
            json!({"name":"requested","model":"luna","thinking":"max"}),
            json!({"details":{"row":row("actual", None, None)}}),
            false,
            Some("dispatch actual"),
        ),
        (
            json!({"name":"requested"}),
            json!({"details":{"row":{"model":"sol"}}}),
            false,
            None,
        ),
        (
            json!({"name":"requested"}),
            json!({"content":[{"type":"text","text":"maximum dispatch depth exceeded"}],"details":{"row":row("do not use", Some("sol"), None)}}),
            true,
            None,
        ),
    ] {
        let updates = dispatch(args, result, failed);
        let SessionUpdate::ToolCallUpdate(end) = updates.last().unwrap() else {
            panic!()
        };
        assert_eq!(end.fields.title.as_deref(), expected);
        assert_eq!(
            end.fields.status,
            Some(if failed {
                ToolCallStatus::Failed
            } else {
                ToolCallStatus::Completed
            })
        );
        if failed {
            assert!(
                serde_json::to_string(&end.fields.content)
                    .unwrap()
                    .contains("maximum dispatch depth exceeded")
            );
        }
    }
}

#[test]
fn wait_and_result_are_classified_as_delegation_prose() {
    for (name, args, title) in [
        ("wait", json!({"agent_ids":["a"]}), "wait"),
        ("result", json!({"agent_id":"scout"}), "result scout"),
    ] {
        let desc = demi_adapters::tools::describe_pi(name, &args, std::path::Path::new("/repo"));
        assert_eq!(desc.extra, Some(ExtraToolKind::Delegate), "{name}");
        assert_eq!(desc.title, title);
    }
}
