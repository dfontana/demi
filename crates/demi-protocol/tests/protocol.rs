use demi_protocol::acp;
use demi_protocol::agent::{AgentRow, Lifecycle, StopReason};
use demi_protocol::event::AgentEvent;
use demi_protocol::ids::Timestamp;
use demi_protocol::meta::{DemiMeta, ExtraToolKind, Origin};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::fmt::Debug;

/// Decodes `wire`, checks it re-encodes to exactly `wire`, and returns it.
fn round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(wire: Value) -> T {
    let value: T = serde_json::from_value(wire.clone()).expect("decodes");
    assert_eq!(serde_json::to_value(&value).unwrap(), wire);
    value
}

fn row_wire() -> Value {
    json!({
        "id": "01JAGENT", "name": "worker", "role": "worker", "depth": 0,
        "harness": "pi", "cwd": "/repo", "lifecycle": {"state": "running"},
        "status": "idle", "openRequests": 0
    })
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
fn demi_tool_title_metadata_is_optional_and_roundtrips() {
    let legacy: acp::Meta = serde_json::from_value(json!({
        "demi": {"toolKind": "delegate"}
    }))
    .unwrap();
    let decoded = DemiMeta::read(Some(&legacy));
    assert_eq!(decoded.tool_kind, Some(ExtraToolKind::Delegate));
    assert_eq!(decoded.tool_title_has_metadata, None);

    let value = DemiMeta {
        tool_kind: Some(ExtraToolKind::Delegate),
        tool_title_has_metadata: Some(true),
        ..Default::default()
    };
    let mut meta = None;
    value.write(&mut meta);
    assert_eq!(
        serde_json::to_value(&meta).unwrap(),
        json!({"demi": {"toolKind": "delegate", "toolTitleHasMetadata": true}})
    );
    assert_eq!(DemiMeta::read(meta.as_ref()), value);
}

#[test]
fn legacy_lifecycle_hello_spawn_and_delivery_shapes_still_decode() {
    use demi_protocol::agent::{AutoPark, SpawnSpec};
    use demi_protocol::daemon::Hello;
    use demi_protocol::delivery::{Delivery, TurnStatus};
    assert_eq!(
        round_trip::<Lifecycle>(json!({"state": "parked"})),
        Lifecycle::Parked { auto: None }
    );
    let auto = AutoPark {
        idle_minutes: 1,
        at: Timestamp(42_000),
    };
    assert_eq!(
        round_trip::<Lifecycle>(json!({
            "state": "parked", "auto": {"idleMinutes": 1, "at": 42_000}
        })),
        Lifecycle::Parked { auto: Some(auto) }
    );
    // A row without the optional workspaceStale/held fields.
    let row: AgentRow = round_trip(row_wire());
    assert_eq!(row.lifecycle, Lifecycle::Running);
    // A registry SpawnSpec stored before noQueue existed.
    let spawn: SpawnSpec = round_trip(json!({"role": "worker", "cwd": "/repo"}));
    assert!(!spawn.no_queue);
    // A stored delivery without the optional error and usage.
    let delivery: Delivery = round_trip(json!({
        "id": "01JD1", "workerId": "01JW1", "workerName": "w1", "parentId": null,
        "turn": 2, "status": "error", "text": "x", "truncated": true, "settledAt": 9
    }));
    assert_eq!((delivery.status, delivery.error), (TurnStatus::Error, None));
    // An M1 client's hello still decodes, so the daemon can answer it with
    // the version-mismatch error rather than a parse error.
    let m1: Hello = round_trip(json!({"client": "cli", "protocolVersion": 3}));
    assert_eq!((m1.protocol_version, m1.agent_id), (3, None));
}

#[test]
fn v7_bridge_claims_are_one_typed_notification_and_wait_rendering_is_required() {
    use demi_protocol::daemon::Notification;
    use demi_protocol::delivery::{BridgeAckParams, BridgeClaim, BridgeClaimKind, WaitResult};

    let notification: Notification = round_trip(json!({
        "method":"bridge.claim",
        "params":{"kind":"requests", "token":"opaque-token", "text":"<agent-request>…"}
    }));
    assert_eq!(
        notification,
        Notification::BridgeClaim(BridgeClaim {
            kind: BridgeClaimKind::Requests,
            token: "opaque-token".into(),
            text: "<agent-request>…".into(),
        })
    );
    let ack: BridgeAckParams = round_trip(json!({"token":"opaque-token"}));
    assert_eq!(ack.token, "opaque-token");
    assert!(
        serde_json::from_value::<Notification>(json!({
            "method":"deliveries.claim", "params":{"deliveries":[]}
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<Notification>(json!({
            "method":"requests.claim", "params":{"requests":[]}
        }))
        .is_err()
    );

    let wait: WaitResult = round_trip(json!({"deliveries":[], "renderedResults":""}));
    assert_eq!(wait.rendered_results, "");
    assert!(serde_json::from_value::<WaitResult>(json!({"deliveries":[]})).is_err());
}

#[test]
fn report_outcome_is_explicit_optional_and_not_a_turn_status() {
    use demi_protocol::agent::{ReportOutcome, SettledTurnSummary};
    let old: SettledTurnSummary = round_trip(json!({"turn":1, "status":"done"}));
    assert_eq!(old.report_outcome, None);
    let verified: SettledTurnSummary =
        round_trip(json!({"turn":2, "status":"done", "reportOutcome":"complete"}));
    assert_eq!(verified.report_outcome, Some(ReportOutcome::Complete));
    assert_eq!(
        ReportOutcome::parse("Outcome: complete\r\nReport\n"),
        (ReportOutcome::Complete, "Report\n")
    );
    assert_eq!(
        ReportOutcome::parse("Outcome: chat\nNo"),
        (ReportOutcome::Chat, "No")
    );
    assert_eq!(
        ReportOutcome::parse("Outcome: blocked\nPermission"),
        (ReportOutcome::Blocked, "Permission")
    );
    for text in [
        "Outcome: complete",
        "Outcome: complete\n  \n",
        "Outcome: Complete\nA",
        " Outcome: complete\nA",
        "header\nOutcome: complete\nA",
    ] {
        assert_eq!(ReportOutcome::parse(text), (ReportOutcome::Missing, text));
    }
}

#[test]
fn m1_send_without_origin_still_decodes() {
    use demi_protocol::daemon::{SendMode, SendParams};
    // M1's shape: no origin means the human.
    let m1: SendParams = serde_json::from_value(json!({"id": "01JWORKER", "text": "hi"})).unwrap();
    assert_eq!((m1.mode, m1.origin), (SendMode::Auto, None));
}
