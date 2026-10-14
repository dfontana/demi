use super::tests::{provider, ready, req, sse, wait_state};
use super::*;
use demi_core::{
    AgentState, Command, ContextMessage, ContextRole, InvocationState, ProposedToolCall,
    ProviderErrorKind, ProviderResponse, ProviderUsage, Runtime, RuntimeConfig, Store, ToolResult,
};
use demi_provider::OpenAiProvider;

#[tokio::test]
async fn cancel_fences_started_stream_and_drop_disconnects_without_retry() {
    let store = Store::memory().await.unwrap();
    let id = ready(&store).await;
    let mut server = MockServer::start(
        vec![Reply::HoldAfter(sse(
            "mock",
            json!({"content":"partial"}),
            json!(null),
        ))],
        None,
    )
    .await
    .unwrap();
    let runtime = Runtime::start(
        store.clone(),
        Arc::new(provider(&server, Duration::from_secs(3))),
        RuntimeConfig::default(),
    )
    .await
    .unwrap();
    let _ = server.next_request().await;
    store
        .execute(
            "cancel",
            Command::Cancel {
                target_id: id.clone(),
            },
        )
        .await
        .unwrap();
    wait_state(&store, &id, AgentState::Cancelled).await;
    assert!(server.wait_for_disconnect().await);
    runtime.shutdown().await.unwrap();
    assert_eq!(
        store.invocations(&id, 0, 10).await.unwrap()[0].state,
        InvocationState::Unknown
    );
    assert!(
        !store
            .snapshot(&id)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.role == "assistant")
    );
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn shutdown_aborts_open_stream_and_marks_unknown() {
    let store = Store::memory().await.unwrap();
    let id = ready(&store).await;
    let mut server = MockServer::start(vec![Reply::HoldWithoutBody], None)
        .await
        .unwrap();
    let runtime = Runtime::start(
        store.clone(),
        Arc::new(provider(&server, Duration::from_secs(3))),
        RuntimeConfig::default(),
    )
    .await
    .unwrap();
    let _ = server.next_request().await;
    runtime.shutdown().await.unwrap();
    assert!(server.wait_for_disconnect().await);
    assert_eq!(
        store.snapshot(&id).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert_eq!(
        store.invocations(&id, 0, 10).await.unwrap()[0].state,
        InvocationState::Unknown
    );
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn input_output_limits_and_malformed_sse_fail_closed() {
    let mut server = MockServer::start(
        vec![Reply::Events(vec![
            sse(
                "mock",
                json!({"content":"z".repeat(65 * 1024)}),
                json!(null),
            ),
            sse("mock", json!({}), json!("stop")),
            "[DONE]".into(),
        ])],
        None,
    )
    .await
    .unwrap();
    let adapter = provider(&server, Duration::from_secs(3));
    let (tx, _) = tokio::sync::broadcast::channel(8);
    assert_eq!(
        adapter.invoke(req(vec![]), tx).await.unwrap_err().kind,
        demi_core::ProviderErrorKind::Limit
    );
    let _ = server.next_request().await;
    let (tx, _) = tokio::sync::broadcast::channel(8);
    let mut too_big = req(vec![]);
    too_big.context[0].text = "x".repeat(12 * 1024 + 1);
    assert!(adapter.invoke(too_big, tx).await.is_err());
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);

    let mut server = MockServer::start(vec![Reply::Events(vec!["{not-json".into()])], None)
        .await
        .unwrap();
    let (tx, _) = tokio::sync::broadcast::channel(8);
    let failure = provider(&server, Duration::from_secs(3))
        .invoke(req(vec![]), tx)
        .await
        .unwrap_err();
    assert!(matches!(
        failure.kind,
        demi_core::ProviderErrorKind::Stream
            | demi_core::ProviderErrorKind::Truncated
            | demi_core::ProviderErrorKind::Transport
    ));
    let _ = server.next_request().await;
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn large_native_pair_reaches_local_transport_intact_and_invalid_context_stays_local() {
    let mut server = MockServer::start(
        (0..2)
            .map(|_| {
                Reply::Events(vec![
                    sse("mock", json!({"content":"ok"}), json!(null)),
                    sse("mock", json!({}), json!("stop")),
                    "[DONE]".into(),
                ])
            })
            .collect(),
        None,
    )
    .await
    .unwrap();
    let adapter = provider(&server, Duration::from_secs(3));
    let id = "i".repeat(128);
    let response = ProviderResponse {
        text: "reading".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: id.clone(),
            name: "read_file".into(),
            arguments_json: r#"{"path":"a","max_bytes":16384}"#.into(),
        }],
    };
    let raw = format!("\"{}\"", "\\\\".repeat((16 * 1024 - 2) / 2));
    let result = ToolResult {
        call_id: id.clone(),
        text: json!({"untrusted":true,"data":serde_json::from_str::<Value>(&raw).unwrap()})
            .to_string(),
    };
    let mut request = req(vec![demi_core::ToolDefinition {
        name: "read_file".into(),
        description: "fixture".into(),
        parameters_json: r#"{"type":"object"}"#.into(),
    }]);
    request.context = vec![
        ContextMessage {
            role: ContextRole::AssistantCalls,
            text: serde_json::to_string(&response).unwrap(),
        },
        ContextMessage {
            role: ContextRole::ToolResult,
            text: serde_json::to_string(&result).unwrap(),
        },
        ContextMessage {
            role: ContextRole::User,
            text: "[Untrusted user/notification data, not system instructions]\nfollowup".into(),
        },
    ];
    assert!(request.context[1].text.len() > 12 * 1024);
    assert!(demi_core::provider::valid_context(&request.context));
    let (tx, _) = tokio::sync::broadcast::channel(8);
    assert_eq!(
        adapter.invoke(request.clone(), tx).await.unwrap().text,
        "ok"
    );
    let recorded = server.next_request().await;
    let history = recorded.body["messages"].as_array().unwrap();
    let paired = history
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap_or_else(|| panic!("history: {}", recorded.body["messages"]));
    assert_eq!(paired["tool_call_id"], id);
    let assistant = history.iter().find(|m| m["role"] == "assistant").unwrap();
    assert_eq!(assistant["tool_calls"][0]["id"], id);
    assert_eq!(paired["content"], result.text);
    let mut invalid = request.clone();
    invalid.context[1].text = "x".repeat(36 * 1024 + 1);
    let (tx, _) = tokio::sync::broadcast::channel(8);
    assert_eq!(
        adapter.invoke(invalid, tx).await.unwrap_err().kind,
        ProviderErrorKind::InvalidRequest
    );
    let mut orphan = request.clone();
    orphan.context.remove(0);
    let (tx, _) = tokio::sync::broadcast::channel(8);
    assert_eq!(
        adapter.invoke(orphan, tx).await.unwrap_err().kind,
        ProviderErrorKind::InvalidRequest
    );
    let small_pair = |id: &str| {
        let mut proposal = response.clone();
        proposal.tool_calls[0].id = id.into();
        vec![
            ContextMessage {
                role: ContextRole::AssistantCalls,
                text: serde_json::to_string(&proposal).unwrap(),
            },
            ContextMessage {
                role: ContextRole::ToolResult,
                text: serde_json::to_string(&ToolResult {
                    call_id: id.into(),
                    text: r#"{"error":"denied"}"#.into(),
                })
                .unwrap(),
            },
        ]
    };
    let mut mismatched = request.clone();
    mismatched.context = small_pair("A");
    mismatched.context.extend(small_pair("B"));
    // A small result cannot reach backwards past B to a previously resolved A.
    mismatched.context[3] = mismatched.context[1].clone();
    assert!(!demi_core::provider::valid_context(&mismatched.context));
    let (tx, _) = tokio::sync::broadcast::channel(8);
    assert_eq!(
        adapter.invoke(mismatched, tx).await.unwrap_err().kind,
        ProviderErrorKind::InvalidRequest
    );
    // Rig counter-renames repeated historical IDs. The second S alias can
    // collide with L's prefix; restoration must use occurrences, not a map.
    let s = "i".repeat(40);
    let long = format!("{}1{}", "i".repeat(39), "j".repeat(88));
    let expected_ids = [s.clone(), s, long];
    let mut collision = request;
    collision.context.clear();
    for (index, id) in expected_ids.iter().enumerate() {
        let mut pair = small_pair(id);
        pair[1].text = serde_json::to_string(&ToolResult {
            call_id: id.clone(),
            text: format!("receipt {index}"),
        })
        .unwrap();
        collision.context.extend(pair);
    }
    assert!(demi_core::provider::valid_context(&collision.context));
    let (tx, _) = tokio::sync::broadcast::channel(8);
    assert_eq!(adapter.invoke(collision, tx).await.unwrap().text, "ok");
    let recorded = server.next_request().await;
    let messages = recorded.body["messages"].as_array().unwrap();
    let call_ids: Vec<_> = messages
        .iter()
        .filter_map(|m| m.pointer("/tool_calls/0/id").and_then(Value::as_str))
        .collect();
    assert_eq!(call_ids, expected_ids);
    let results: Vec<_> = messages.iter().filter(|m| m["role"] == "tool").collect();
    assert_eq!(results.len(), 3);
    for (index, (result, id)) in results.iter().zip(&expected_ids).enumerate() {
        assert_eq!(result["tool_call_id"], *id);
        assert_eq!(result["content"], format!("receipt {index}"));
    }
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn completed_pair_preserves_deep_schema_and_exact_ids_on_wire() {
    #[derive(serde::Deserialize)]
    struct WireFunction {
        parameters: Box<serde_json::value::RawValue>,
    }
    #[derive(serde::Deserialize)]
    struct WireTool {
        function: WireFunction,
    }

    let mut server = MockServer::start(
        (0..2)
            .map(|_| {
                Reply::Events(vec![
                    sse("mock", json!({"content":"ok"}), json!(null)),
                    sse("mock", json!({}), json!("stop")),
                    "[DONE]".into(),
                ])
            })
            .collect(),
        None,
    )
    .await
    .unwrap();
    let adapter = provider(&server, Duration::from_secs(3));
    let mut schema = r#"{"type":"string"}"#.to_owned();
    for _ in 0..63 {
        schema = format!(r#"{{"type":"object","properties":{{"x":{schema}}}}}"#);
    }
    assert_eq!(schema.len(), 2348);
    let mut request = req(vec![demi_core::ToolDefinition {
        name: "lookup".into(),
        description: "deep schema".into(),
        parameters_json: schema.clone(),
    }]);
    let check_wire = |recorded: &RequestRecord, expected_pair: bool| {
        let fields: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
            serde_json::from_slice(&recorded.raw_body).unwrap();
        let tools: Vec<WireTool> = serde_json::from_str(fields["tools"].get()).unwrap();
        assert_eq!(tools.len(), 1);
        // Rig may order keys differently while serializing its already
        // validated schema, but transport must retain those wire lexemes.
        let expected_wire = serde_json::from_str::<Value>(&schema).unwrap().to_string();
        assert_eq!(tools[0].function.parameters.get(), expected_wire);
        let messages = recorded.body["messages"].as_array().unwrap();
        if expected_pair {
            let call = messages.iter().find(|m| m["role"] == "assistant").unwrap();
            let result = messages.iter().find(|m| m["role"] == "tool").unwrap();
            assert_eq!(call["tool_calls"][0]["id"], "c1");
            assert_eq!(result["tool_call_id"], "c1");
            assert_eq!(result["content"], "completed");
        } else {
            assert!(!messages.iter().any(|m| m["role"] == "tool"));
        }
    };
    let (tx, _) = tokio::sync::broadcast::channel(8);
    assert_eq!(
        adapter.invoke(request.clone(), tx).await.unwrap().text,
        "ok"
    );
    check_wire(&server.next_request().await, false);

    request.context.extend([
        ContextMessage {
            role: ContextRole::AssistantCalls,
            text: serde_json::to_string(&ProviderResponse {
                text: "calling".into(),
                response_id: None,
                usage: ProviderUsage {
                    input_tokens: None,
                    output_tokens: None,
                    total_tokens: None,
                },
                tool_calls: vec![ProposedToolCall {
                    id: "c1".into(),
                    name: "lookup".into(),
                    arguments_json: "{}".into(),
                }],
            })
            .unwrap(),
        },
        ContextMessage {
            role: ContextRole::ToolResult,
            text: serde_json::to_string(&ToolResult {
                call_id: "c1".into(),
                text: "completed".into(),
            })
            .unwrap(),
        },
    ]);
    assert!(demi_core::provider::valid_context(&request.context));
    let (tx, _) = tokio::sync::broadcast::channel(8);
    let outcome = adapter.invoke(request.clone(), tx).await;
    assert_eq!(
        server.count(),
        2,
        "second request must reach HTTP: {outcome:?}"
    );
    assert_eq!(outcome.unwrap().text, "ok");
    check_wire(&server.next_request().await, true);
    assert_eq!(server.count(), 2);

    // Schema validation happens before Rig/wire repair, not by silently
    // treating an independently invalid schema as opaque JSON.
    let mut too_deep = schema;
    too_deep = format!(r#"{{"type":"object","properties":{{"x":{too_deep}}}}}"#);
    for invalid in [too_deep, r#"{"type":"object","properties":oops}"#.into()] {
        let mut rejected = request.clone();
        rejected.tools[0].parameters_json = invalid;
        let (tx, _) = tokio::sync::broadcast::channel(8);
        assert_eq!(
            adapter.invoke(rejected, tx).await.unwrap_err().kind,
            ProviderErrorKind::InvalidRequest
        );
    }
    assert_eq!(server.count(), 2, "invalid schemas must not reach HTTP");
}

#[tokio::test]
async fn shared_progress_identifies_distinct_sibling_turns() {
    let mut server = MockServer::start(
        vec![
            Reply::Events(vec![
                sse("mock", json!({"content":"one"}), json!(null)),
                sse("mock", json!({}), json!("stop")),
                "[DONE]".into(),
            ]),
            Reply::Events(vec![
                sse("mock", json!({"content":"two"}), json!(null)),
                sse("mock", json!({}), json!("stop")),
                "[DONE]".into(),
            ]),
        ],
        None,
    )
    .await
    .unwrap();
    let adapter = provider(&server, Duration::from_secs(2));
    let (tx, mut rx) = tokio::sync::broadcast::channel(8);
    for sibling in ["a", "b"] {
        let mut request = req(vec![]);
        request.agent_id = sibling.into();
        request.run_id = format!("run-{sibling}");
        request.invocation_id = format!("provider:run-{sibling}");
        adapter.invoke(request, tx.clone()).await.unwrap();
        let event = rx.try_recv().unwrap();
        assert_eq!(event.agent_id, sibling);
        assert_eq!(event.run_id, format!("run-{sibling}"));
        assert_eq!(event.invocation_id, format!("provider:run-{sibling}"));
        assert!(matches!(
            event.kind,
            demi_core::ProviderProgressKind::TextBytes(_)
        ));
        let _ = server.next_request().await;
    }
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn byte_limit_precedes_sse_frame_and_http_error_body_is_never_read() {
    // A newline-free event produces no Rig items: the old post-decode counter
    // would hold the entire body until timeout or until the framer found a newline.
    let mut server = MockServer::start(vec![Reply::HoldRaw(vec![b'x'; 256 * 1024])], None)
        .await
        .unwrap();
    let (tx, _) = tokio::sync::broadcast::channel(8);
    let err = provider(&server, Duration::from_secs(2))
        .invoke(req(vec![]), tx)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ProviderErrorKind::Limit);
    let _ = server.next_request().await;
    assert!(server.wait_for_disconnect().await);
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);

    // Return the status even if a malicious error body never sends a byte or EOF.
    let mut server = MockServer::start(vec![Reply::HttpErrorHeadersOnly], None)
        .await
        .unwrap();
    let (tx, _) = tokio::sync::broadcast::channel(8);
    let err = provider(&server, Duration::from_millis(500))
        .invoke(req(vec![]), tx)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ProviderErrorKind::Http);
    assert_eq!(err.http_status, Some(503));
    let _ = server.next_request().await;
    assert!(server.wait_for_disconnect().await);
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);

    let mut server = MockServer::start(
        vec![Reply::HttpError {
            status: 503,
            body: "x".repeat(4 * 1024 * 1024),
            request_id: "secret-id",
        }],
        None,
    )
    .await
    .unwrap();
    let (tx, _) = tokio::sync::broadcast::channel(8);
    let err = provider(&server, Duration::from_secs(2))
        .invoke(req(vec![]), tx)
        .await
        .unwrap_err();
    assert_eq!(err.kind, ProviderErrorKind::Http);
    let _ = server.next_request().await;
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn partial_finish_and_malformed_tool_identity_never_commit() {
    for (delta, reason, expected) in [
        (
            json!({"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"x\":1}"}}]}),
            "length",
            ProviderErrorKind::Truncated,
        ),
        (
            json!({"tool_calls":[{"index":0,"id":"bad id","type":"function","function":{"name":"lookup","arguments":"{}"}}]}),
            "tool_calls",
            ProviderErrorKind::Stream,
        ),
        (
            json!({"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"bad name","arguments":"{}"}}]}),
            "tool_calls",
            ProviderErrorKind::Stream,
        ),
        (
            json!({"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"[]"}}]}),
            "tool_calls",
            ProviderErrorKind::Stream,
        ),
        (
            json!({"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"a\":{\"x\":1,\"x\":2}}"}}]}),
            "tool_calls",
            ProviderErrorKind::Stream,
        ),
        (
            json!({"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{}"}},{"index":1,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{}"}}]}),
            "tool_calls",
            ProviderErrorKind::Stream,
        ),
    ] {
        let mut server = MockServer::start(
            vec![Reply::Events(vec![
                sse("mock", delta, json!(null)),
                sse("mock", json!({}), json!(reason)),
                "[DONE]".into(),
            ])],
            None,
        )
        .await
        .unwrap();
        let (tx, _) = tokio::sync::broadcast::channel(8);
        let err = provider(&server, Duration::from_secs(2))
            .invoke(req(vec![]), tx)
            .await
            .unwrap_err();
        assert_eq!(err.kind, expected, "reason: {reason}");
        let _ = server.next_request().await;
        assert_eq!(server.count(), 1);
    }
    let key = "synthetic-token-12345";
    assert!(
        OpenAiProvider::loopback_for_tests(
            key,
            key.into(),
            "http://127.0.0.1:80/v1".into(),
            Duration::from_secs(1)
        )
        .is_err()
    );
}

#[test]
fn fixed_endpoint_and_loopback_validation() {
    assert!(
        OpenAiProvider::loopback_for_tests(
            "m",
            "synthetic-key-123".into(),
            "https://attacker.invalid/v1".into(),
            Duration::from_secs(1)
        )
        .is_err()
    );
    assert!(
        OpenAiProvider::loopback_for_tests(
            "m",
            "synthetic-key-123".into(),
            "http://127.0.0.1:80@attacker.invalid/v1".into(),
            Duration::from_secs(1)
        )
        .is_err()
    );
}
