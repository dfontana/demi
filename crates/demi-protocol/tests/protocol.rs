use demi_protocol::agent::{Lifecycle, StopReason, UsageSnapshot};
use demi_protocol::event::{AgentEvent, EventEnvelope};
use demi_protocol::ids::Timestamp;
use demi_protocol::interaction::{InteractionRequest, InteractionResponse, RequestBody};
use demi_protocol::meta::{DemiMeta, Origin};
use demi_protocol::workspace::{ForgetWorkspaceParams, WorkspaceParams};
use demi_protocol::{acp, schema};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::fmt::Debug;
use std::path::Path;

/// Decodes `wire`, checks it re-encodes to exactly `wire`, and returns it.
fn round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(wire: Value) -> T {
    let value: T = serde_json::from_value(wire.clone()).expect("decodes");
    assert_eq!(serde_json::to_value(&value).unwrap(), wire);
    value
}

#[test]
fn schema_snapshot_is_current() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema/demi-protocol.schema.json");
    let fresh = schema::json();
    if std::env::var_os("DEMI_UPDATE_SCHEMA").is_some() {
        std::fs::write(&path, &fresh).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == fresh,
        "schema/demi-protocol.schema.json is stale; rerun with DEMI_UPDATE_SCHEMA=1"
    );
}

#[test]
fn workspace_rpc_parameter_shapes() {
    round_trip::<WorkspaceParams>(json!({"id": "01JAGENT"}));
    assert_eq!(
        round_trip::<ForgetWorkspaceParams>(json!({"id": "01JAGENT"})),
        ForgetWorkspaceParams {
            id: "01JAGENT".into(),
            delete_dir: false,
        }
    );
    assert!(
        round_trip::<ForgetWorkspaceParams>(json!({
            "id": "01JAGENT",
            "deleteDir": true
        }))
        .delete_dir
    );
}

#[test]
fn rate_limited_stop_shape() {
    let lc: Lifecycle = round_trip(
        json!({"state": "stopped", "reason": "rate_limited", "resetsAt": 1700000000000u64}),
    );
    assert_eq!(
        lc,
        Lifecycle::Stopped(StopReason::RateLimited {
            resets_at: Some(Timestamp(1_700_000_000_000))
        })
    );
    round_trip::<Lifecycle>(json!({"state": "stopped", "reason": "rate_limited"}));
    round_trip::<Lifecycle>(json!({"state": "failed", "message": "spawn failed"}));
}

#[test]
fn tool_call_with_diff_rides_as_acp_update() {
    let wire = json!({
        "agentId": "01JAGENT",
        "cursor": {"launch": 1, "seq": 42, "idx": 0},
        "at": 1,
        "event": {"type": "update", "data": {
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "title": "edit src/a.ts",
            "kind": "edit",
            "status": "completed",
            "content": [{"type": "diff", "path": "/repo/src/a.ts", "oldText": "a\n", "newText": "b\n"}],
            "locations": [{"path": "/repo/src/a.ts", "line": 3}]
        }}
    });
    let env: EventEnvelope = round_trip(wire);
    let AgentEvent::Update(acp::SessionUpdate::ToolCall(call)) = env.event else {
        panic!("expected a tool call update");
    };
    assert_eq!(call.kind, acp::ToolKind::Edit);
    assert!(matches!(call.content[0], acp::ToolCallContent::Diff(_)));
}

#[test]
fn user_chunk_carries_origin_in_meta() {
    let wire = json!({"type": "update", "data": {
        "sessionUpdate": "user_message_chunk",
        "content": {"type": "text", "text": "continue"},
        "_meta": {"demi": {"origin": "demi"}, "other": 1}
    }});
    let ev: AgentEvent = round_trip(wire);
    let AgentEvent::Update(acp::SessionUpdate::UserMessageChunk(chunk)) = ev else {
        panic!("expected a user chunk");
    };
    assert_eq!(
        DemiMeta::read(chunk.meta.as_ref()).origin,
        Some(Origin::Demi)
    );
}

#[test]
fn demi_meta_merges_and_clears() {
    let mut meta: Option<acp::Meta> = serde_json::from_value(json!({"other": true})).unwrap();
    let demi = DemiMeta {
        origin: Some(Origin::Director),
        ..Default::default()
    };
    demi.write(&mut meta);
    assert_eq!(
        serde_json::to_value(&meta).unwrap(),
        json!({"other": true, "demi": {"origin": "director"}})
    );
    assert_eq!(DemiMeta::read(meta.as_ref()), demi);

    DemiMeta::default().write(&mut meta);
    assert_eq!(serde_json::to_value(&meta).unwrap(), json!({"other": true}));

    let mut only: Option<acp::Meta> = None;
    demi.write(&mut only);
    DemiMeta::default().write(&mut only);
    assert!(only.is_none());

    // A malformed entry reads as empty instead of failing.
    let bad: acp::Meta = serde_json::from_value(json!({"demi": {"origin": 7}})).unwrap();
    assert!(DemiMeta::read(Some(&bad)).is_empty());
}

#[test]
fn pi_select_dialog_is_a_form_elicitation() {
    let wire = json!({
        "id": "r1",
        "agentId": "01JAGENT",
        "createdAt": 5,
        "nativeId": "ui-7",
        "body": {"kind": "elicitation", "request": {
            "mode": "form",
            "sessionId": "s1",
            "message": "Which colour?",
            "requestedSchema": {
                "type": "object",
                "properties": {"answer": {"type": "string", "enum": ["red", "blue"]}},
                "required": ["answer"]
            }
        }}
    });
    let req: InteractionRequest = round_trip(wire);
    assert!(matches!(req.body, RequestBody::Elicitation(_)));

    round_trip::<InteractionResponse>(json!({"kind": "elicitation", "response": {
        "action": "accept", "content": {"answer": "red"}
    }}));
}

#[test]
fn permission_request_and_cancel() {
    let req: InteractionRequest = round_trip(json!({
        "id": "r2",
        "agentId": "01JAGENT",
        "createdAt": 6,
        "nativeId": "req-9",
        "body": {"kind": "permission", "request": {
            "sessionId": "s1",
            "toolCall": {"toolCallId": "call_2", "title": "rm -rf build", "kind": "execute"},
            "options": [
                {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
            ]
        }}
    }));
    assert!(matches!(req.body, RequestBody::Permission(_)));
    round_trip::<InteractionResponse>(
        json!({"kind": "permission", "response": {"outcome": {"outcome": "cancelled"}}}),
    );
}

#[test]
fn cache_hit_ratio() {
    let mut u = UsageSnapshot {
        input: 0,
        output: 0,
        cache_read: 0,
        cache_write: 0,
        cost_usd: None,
        context: None,
        model: None,
        at: Timestamp(0),
    };
    assert_eq!(u.cache_hit_ratio(), None);
    u.input = 100;
    u.cache_read = 300;
    assert_eq!(u.cache_hit_ratio(), Some(0.75));
}

#[test]
fn push_notification_shapes() {
    use demi_protocol::daemon::Notification;
    round_trip::<Notification>(json!({"method": "row_removed", "params": {"id": "01JAGENT"}}));
    round_trip::<Notification>(json!({"method": "resync", "params": {"id": "01JAGENT"}}));
    round_trip::<Notification>(json!({"method": "lagged"}));
    let e = round_trip::<Notification>(json!({"method": "event", "params": {
        "agentId": "01JAGENT", "cursor": {"launch": 1, "seq": 9, "idx": 0}, "at": 5,
        "event": {"type": "hydrated", "data": {"reset": true}}}}));
    assert!(matches!(
        e,
        Notification::Event(EventEnvelope {
            event: AgentEvent::Hydrated { reset: true },
            ..
        })
    ));
}
