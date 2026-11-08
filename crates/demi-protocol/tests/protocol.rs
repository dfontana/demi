use demi_protocol::acp;
use demi_protocol::agent::{AgentRow, ContextUsage, Lifecycle, StopReason};
use demi_protocol::event::{AgentEvent, EventEnvelope};
use demi_protocol::ids::Timestamp;
use demi_protocol::interaction::{
    InteractionRequest, InteractionResponse, RequestBody, RequestsAckParams,
};
use demi_protocol::meta::{DemiMeta, ExtraToolKind, Origin};
use demi_protocol::workspace::{ForgetWorkspaceParams, WorkspaceParams};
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
fn reserved_subagent_count_accepts_omission_but_remains_on_the_wire() {
    // A new reader accepts rows that omit this currently unreported metric.
    let row: AgentRow = serde_json::from_value(row_wire()).unwrap();
    assert_eq!(row.subagents_running, 0);
    let wire = serde_json::to_value(row).unwrap();
    assert_eq!(wire["subagentsRunning"], 0);

    // Existing protocol-4 readers require the field: do not skip its zero.
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct LegacyCount {
        subagents_running: u32,
    }
    assert!(serde_json::from_value::<LegacyCount>(row_wire()).is_err());
    let legacy: LegacyCount = serde_json::from_value(wire).unwrap();
    assert_eq!(legacy.subagents_running, 0);

    for count in [0, 3, u32::MAX] {
        let mut wire = row_wire();
        wire["subagentsRunning"] = json!(count);
        assert_eq!(round_trip::<AgentRow>(wire).subagents_running, count);
    }
}

#[test]
fn optional_unreported_fields_preserve_supplied_values() {
    assert_eq!(
        round_trip::<ContextUsage>(json!({"window": 200000})).auto_compact_at,
        None
    );
    for threshold in [0, 180000] {
        let usage: ContextUsage = round_trip(json!({
            "used": 10000, "window": 200000, "percent": 5.0,
            "autoCompactAt": threshold
        }));
        assert_eq!(usage.auto_compact_at, Some(threshold));
    }
    for id in ["", "parent/1"] {
        let value = json!({"parentToolCallId": id});
        let demi: DemiMeta = round_trip(value.clone());
        assert!(!demi.is_empty());
        let mut meta: Option<acp::Meta> = serde_json::from_value(json!({"other": 7})).unwrap();
        demi.write(&mut meta);
        assert_eq!(
            serde_json::to_value(&meta).unwrap(),
            json!({"other": 7, "demi": value})
        );
        assert_eq!(DemiMeta::read(meta.as_ref()), demi);
    }
    assert!(round_trip::<DemiMeta>(json!({})).is_empty());
}

#[test]
fn skip_default_scalars_omit_only_the_default_value() {
    use demi_protocol::agent::SpawnSpec;
    use demi_protocol::daemon::RequestsListParams;
    use demi_protocol::delivery::{ResultParams, WaitResult};

    fn check<T: Serialize + DeserializeOwned>(base: Value, field: &str, nondefault: Value) {
        let absent: T = serde_json::from_value(base.clone()).unwrap();
        assert_eq!(serde_json::to_value(absent).unwrap(), base);
        let mut explicit_default = base.clone();
        explicit_default[field] = if nondefault.is_boolean() {
            json!(false)
        } else {
            json!(0)
        };
        let decoded: T = serde_json::from_value(explicit_default).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), base);
        let mut present = base;
        present[field] = nondefault;
        let decoded: T = serde_json::from_value(present.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), present);
    }

    check::<SpawnSpec>(
        json!({"role": "worker", "cwd": "/repo"}),
        "noQueue",
        json!(true),
    );
    check::<RequestsListParams>(json!({}), "subtree", json!(true));
    check::<ResultParams>(json!({"id": "a"}), "full", json!(true));
    check::<WaitResult>(json!({"deliveries": []}), "ownerMessage", json!(true));
    check::<ForgetWorkspaceParams>(json!({"id": "a"}), "deleteDir", json!(true));
    let mut row = row_wire();
    row["subagentsRunning"] = json!(0);
    check::<AgentRow>(row.clone(), "workspaceStale", json!(true));
    check::<AgentRow>(row, "held", json!(u32::MAX));
}

#[test]
fn rpc_error_codes_remain_open_including_unused_standard_codes() {
    use demi_protocol::daemon::RpcError;
    for code in [-32600, -32099, 99] {
        assert_eq!(
            round_trip::<RpcError>(json!({"code": code, "message": "error"})).code,
            code
        );
    }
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
fn push_notification_shapes() {
    use demi_protocol::daemon::Notification;
    round_trip::<Notification>(json!({"method": "row_removed", "params": {"id": "01JAGENT"}}));
    round_trip::<Notification>(json!({"method": "resync", "params": {"id": "01JAGENT"}}));
    round_trip::<Notification>(json!({"method": "lagged"}));
    let e = round_trip::<Notification>(json!({"method": "event", "params": {
        "agentId": "01JAGENT", "cursor": {"launch": 1, "seq": 9, "idx": 0}, "at": 5,
        "event": {"type": "hydrated"}}}));
    assert!(matches!(
        e,
        Notification::Event(EventEnvelope {
            event: AgentEvent::Hydrated,
            ..
        })
    ));
}

#[test]
fn m2_lifecycle_role_and_hello_shapes() {
    use demi_protocol::agent::{AgentRow, AutoPark, Role};
    use demi_protocol::daemon::{
        ClientKind, DesktopEnvironment, Hello, NotificationSettings, TuiPresenceParams,
    };
    round_trip::<Lifecycle>(json!({"state": "queued"}));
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
    let row: AgentRow = round_trip(json!({
        "id": "01JDIRECTOR", "name": "director", "role": "director", "depth": 0,
        "harness": "pi", "cwd": "/home/o/.local/share/demi/director",
        "lifecycle": {"state": "queued"}, "status": "idle",
        "openRequests": 0, "subagentsRunning": 2
    }));
    assert_eq!(
        (row.role, row.lifecycle),
        (Role::Director, Lifecycle::Queued)
    );

    let bridge: Hello =
        round_trip(json!({"client": "bridge", "protocolVersion": 4, "agentId": "01JDIRECTOR"}));
    assert_eq!(bridge.client, ClientKind::Bridge);
    assert_eq!(bridge.agent_id, Some("01JDIRECTOR".into()));
    let tui: Hello = round_trip(json!({
        "client": "tui", "protocolVersion": 4,
        "desktopEnvironment": {"display": ":0", "xdgRuntimeDir": "/run/user/1000"}
    }));
    assert_eq!(tui.client, ClientKind::Tui);
    assert_eq!(
        tui.desktop_environment,
        Some(DesktopEnvironment {
            display: Some(":0".into()),
            xdg_runtime_dir: Some("/run/user/1000".into()),
            ..DesktopEnvironment::default()
        })
    );
    let presence: TuiPresenceParams = round_trip(json!({
        "visible": true, "focusedAgentId": "01JWORKER"
    }));
    assert_eq!(presence.focused_agent_id, Some("01JWORKER".into()));
    let settings: NotificationSettings = serde_json::from_value(json!({"desktop": false})).unwrap();
    assert_eq!(
        settings,
        NotificationSettings {
            desktop: false,
            bell: true
        }
    );
    let spawn: demi_protocol::agent::SpawnSpec = round_trip(json!({
        "role": "worker", "cwd": "/repo", "parentId": "01JDIRECTOR",
        "origin": "director", "tools": "read,edit"
    }));
    assert_eq!(spawn.origin, Some(Origin::Director));
    assert_eq!(spawn.tools.as_deref(), Some("read,edit"));
    assert!(!spawn.no_queue);
    let no_queue: demi_protocol::agent::SpawnSpec = round_trip(json!({
        "role": "worker", "cwd": "/repo", "noQueue": true
    }));
    assert!(no_queue.no_queue);
    // An M1 client's hello still decodes, so the daemon can answer it with
    // the version-mismatch error rather than a parse error.
    let m1: Hello = round_trip(json!({"client": "cli", "protocolVersion": 3}));
    assert_eq!((m1.protocol_version, m1.agent_id), (3, None));
    assert_eq!(demi_protocol::PROTOCOL_VERSION, 4);
}

#[test]
fn send_origin_and_requests_subtree_shapes() {
    use demi_protocol::daemon::{Disposition, RequestsListParams, SendMode, SendParams};
    let send: SendParams = round_trip(json!({
        "id": "01JWORKER", "text": "status?", "mode": "follow_up", "origin": "director"
    }));
    assert_eq!(
        (send.mode, send.origin),
        (SendMode::FollowUp, Some(Origin::Director))
    );
    // M1's shape: no origin means the human.
    let m1: SendParams = serde_json::from_value(json!({"id": "01JWORKER", "text": "hi"})).unwrap();
    assert_eq!((m1.mode, m1.origin), (SendMode::Auto, None));
    let worker_send: SendParams = round_trip(json!({
        "id": "01JWORKER", "text": "nested", "mode": "auto", "origin": "agent"
    }));
    assert_eq!(worker_send.origin, Some(Origin::Agent));
    assert_eq!(
        round_trip::<Disposition>(json!("relaunched")),
        Disposition::Relaunched
    );
    assert_eq!(
        round_trip::<Disposition>(json!("queued")),
        Disposition::Queued
    );

    assert_eq!(
        round_trip::<RequestsListParams>(json!({})),
        RequestsListParams::default()
    );
    round_trip::<RequestsListParams>(json!({"agentId": "01JWORKER"}));
    let sub: RequestsListParams = round_trip(json!({"agentId": "01JDIRECTOR", "subtree": true}));
    assert!(sub.subtree);
}

#[test]
fn wait_result_and_delivery_shapes() {
    use demi_protocol::agent::SessionRef;
    use demi_protocol::daemon::Notification;
    use demi_protocol::delivery::{
        AgentResult, DeliveryAckParams, MAX_WAIT_MS, RESULT_TEXT_CAP, ResultParams, TurnStatus,
        WaitParams, WaitResult,
    };
    assert_eq!((MAX_WAIT_MS, RESULT_TEXT_CAP), (120_000, 16_384));
    assert_eq!(round_trip::<WaitParams>(json!({})), WaitParams::default());
    let w: WaitParams = round_trip(json!({"ids": ["01JW1", "01JW2"], "timeoutMs": 30000}));
    assert_eq!(w.timeout_ms, Some(30_000));
    round_trip::<WaitResult>(json!({"deliveries": []}));

    assert!(!round_trip::<ResultParams>(json!({"id": "01JW1"})).full);
    assert!(round_trip::<ResultParams>(json!({"id": "01JW1", "full": true})).full);

    let usage = json!({"input": 10, "output": 5, "cacheRead": 0, "cacheWrite": 0, "at": 7});
    let r: AgentResult = round_trip(json!({
        "id": "01JW1", "name": "w1", "turn": 2, "status": "done",
        "text": "All tests pass.", "truncated": false, "usage": usage,
        "session": {"harness": "pi", "session_file": "/s/01JW1.jsonl"},
        "settledAt": 9
    }));
    assert_eq!((r.turn, r.status), (2, TurnStatus::Done));
    assert!(matches!(r.session, Some(SessionRef::Pi { .. })));
    for status in ["error", "aborted", "rate_limited", "interrupted"] {
        round_trip::<TurnStatus>(json!(status));
    }

    let delivery = json!({
        "id": "01JD1", "workerId": "01JW1", "workerName": "w1", "parentId": "01JDIRECTOR",
        "turn": 2, "status": "error", "text": "x", "truncated": true, "settledAt": 9
    });
    let n: Notification =
        round_trip(json!({"method": "deliveries.claim", "params": {"deliveries": [delivery]}}));
    let Notification::DeliveriesClaim(claim) = n else {
        panic!("expected a deliveries.claim push");
    };
    assert_eq!(claim.deliveries[0].parent_id, Some("01JDIRECTOR".into()));
    assert!(claim.deliveries[0].truncated);

    let request = json!({
        "id":"r1", "agentId":"01JWORKER", "createdAt":5, "nativeId":"ui-1",
        "body":{"kind":"elicitation","request":{"mode":"form","sessionId":"s1",
            "message":"Choose", "requestedSchema":{"type":"object","properties":{"answer":{"type":"string"}}}}}
    });
    let request_push: Notification = round_trip(json!({
        "method":"requests.claim", "params":{"requests":[{"request":request,"agentName":"w1"}]}
    }));
    let Notification::RequestsClaim(claim) = request_push else {
        panic!("expected a requests.claim push");
    };
    assert_eq!(claim.requests[0].request.agent_id, "01JWORKER".into());
    round_trip::<RequestsAckParams>(json!({"ids":["r1"]}));
    round_trip::<DeliveryAckParams>(json!({"ids": ["01JD1"]}));
}

#[test]
fn mcp_catalog_shapes() {
    use demi_protocol::mcp::{McpCatalogEntry, McpCatalogParams, McpTransport};
    round_trip::<McpCatalogParams>(json!({"cwd": "/repo"}));
    let e: McpCatalogEntry =
        round_trip(json!({"name": "linear", "transport": "http", "source": "/repo/.mcp.json"}));
    assert_eq!(e.transport, McpTransport::Http);
    round_trip::<McpTransport>(json!("stdio"));
    round_trip::<McpTransport>(json!("invalid"));
}

#[test]
fn slash_command_control_shapes() {
    use demi_protocol::control::{
        AgentCommand, AgentControl, AgentControlParams, AgentControlResult, CommandAction,
        CommandSource, CompactParams, CompactResult, ConfigureParams, ConfigureResult,
        ModelsResult,
    };
    let cmds: Vec<AgentCommand> = round_trip(json!([
        {"name": "compact", "description": "Compact the session", "source": "builtin", "action": "compact"},
        {"name": "skill:review", "source": "skill", "action": "prompt"},
        {"name": "mcp", "source": "extension", "action": "attach_only"},
        {"name": "fix", "source": "prompt", "action": "prompt"}
    ]));
    assert_eq!(cmds[1].source, CommandSource::Skill);
    assert_eq!(cmds[0].action, CommandAction::Compact);
    round_trip::<CompactParams>(json!({"id": "01JW1"}));
    round_trip::<CompactParams>(json!({"id": "01JW1", "instructions": "keep the plan"}));
    round_trip::<CompactResult>(json!({"tokensBefore": 120000, "estimatedTokensAfter": 9000}));
    round_trip::<ConfigureParams>(
        json!({"id": "01JW1", "model": "anthropic/claude-sonnet-4-6", "thinking": "high"}),
    );
    round_trip::<ConfigureParams>(json!({"id": "01JW1", "thinking": "off"}));
    round_trip::<ConfigureResult>(json!({"model": "openai/gpt-6", "thinking": "medium"}));
    round_trip::<ModelsResult>(json!({
        "models": [
            {"provider": "anthropic", "id": "claude-sonnet-4-6", "name": "Sonnet 4.6",
             "reasoning": true, "contextWindow": 200000},
            {"provider": "local", "id": "tiny", "reasoning": false}
        ],
        "thinkingLevels": ["off", "low", "high"],
        "currentModel": "anthropic/claude-sonnet-4-6",
        "thinking": "medium"
    }));
    round_trip::<AgentControlParams>(json!({"id":"01JW1", "action":{"kind":"session_stats"}}));
    round_trip::<AgentControl>(
        json!({"kind":"export_html", "data":{"output_path":"/tmp/session.html"}}),
    );
    round_trip::<AgentControlResult>(json!({"kind":"session_name", "data":{"name":"feature"}}));
}
