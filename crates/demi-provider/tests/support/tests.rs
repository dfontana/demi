use super::*;
use demi_core::{
    AgentState, CONTEXT_VERSION, Command, ContextMessage, ContextRole, EffectClass,
    InvocationState, Provider, ProviderProgressKind, ProviderRequest, ProviderSelection, Runtime,
    RuntimeConfig, Store, ToolDefinition as DemiTool, ToolResult,
};
use demi_provider::{OpenAiProvider, completed_tool_result};
use rig_core::message::Message;

pub(super) fn provider(server: &MockServer, deadline: Duration) -> OpenAiProvider {
    OpenAiProvider::loopback_for_tests(
        "demi-local-mock",
        "synthetic-token-12345".into(),
        server.base_url.clone(),
        deadline,
    )
    .unwrap()
}
pub(super) fn req(tools: Vec<DemiTool>) -> ProviderRequest {
    ProviderRequest {
        version: CONTEXT_VERSION,
        agent_id: "fixture-agent".into(),
        invocation_id: "i-1".into(),
        run_id: "r-1".into(),
        selection: ProviderSelection {
            provider: "openai".into(),
            model: "demi-local-mock".into(),
        },
        context: vec![ContextMessage {
            role: ContextRole::User,
            text: "test input".into(),
        }],
        tools,
    }
}
pub(super) fn sse(_id: &str, delta: serde_json::Value, finish: serde_json::Value) -> String {
    json!({"id":"mock-response-1","object":"chat.completion.chunk", "model":"demi-local-mock",
        "choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
    .to_string()
}
fn final_events(text: &str) -> Vec<String> {
    vec![
        sse("unused", json!({"content":text}), json!(null)),
        sse("unused", json!({}), json!("stop")),
        "[DONE]".into(),
    ]
}
fn tool_events() -> Vec<String> {
    vec![
        sse("unused",json!({"content":"split "}),json!(null)),
        sse("unused",json!({"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"lookup","arguments":"{\"x\":"}}]}),json!(null)),
        sse("unused",json!({"content":"answer"}),json!(null)),
        sse("unused",json!({"tool_calls":[{"index":1,"id":"call_b","type":"function","function":{"name":"lookup","arguments":"{\"y\":2}"}}]}),json!(null)),
        sse("unused",json!({"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]}),json!(null)),
        sse("unused",json!({}),json!("tool_calls")),
        json!({"id":"mock-response-1","object":"chat.completion.chunk","model":"demi-local-mock", "choices":[],"usage":{"prompt_tokens":13,"completion_tokens":9,"total_tokens":22}}).to_string(),
        "[DONE]".into()]
}
fn test_tool() -> DemiTool {
    DemiTool {
        name: "lookup".into(),
        description: "fixture lookup".into(),
        parameters_json: json!({"type":"object"}).to_string(),
    }
}
#[tokio::test]
async fn fragmented_interleaved_calls_usage_and_stable_result_identity_no_loop() {
    let mut server = MockServer::start(
        vec![
            Reply::Events(tool_events()),
            Reply::Events(tool_events()),
            Reply::Events(final_events("explicit")),
        ],
        None,
    )
    .await
    .unwrap();
    let adapter = provider(&server, Duration::from_secs(3));
    let (progress, mut receiver) = tokio::sync::broadcast::channel(8);
    let output = adapter
        .invoke(req(vec![test_tool()]), progress)
        .await
        .unwrap();
    let first = server.next_request().await;
    assert_eq!(first.path, "/v1/chat/completions");
    assert_eq!(first.body["stream"], true);
    assert_eq!(first.body["tools"][0]["function"]["name"], "lookup");
    assert!(matches!(
        receiver.try_recv(),
        Ok(progress) if progress.agent_id == "fixture-agent" && progress.run_id == "r-1"
            && progress.invocation_id == "i-1" && matches!(progress.kind, ProviderProgressKind::TextBytes(_))
    ));
    assert_eq!(output.text, "split answer");
    assert_eq!(output.usage.input_tokens, Some(13));
    assert_eq!(output.usage.output_tokens, Some(9));
    assert_eq!(output.response_id.as_deref(), Some("mock-response-1"));
    assert_eq!(output.tool_calls.len(), 2);
    assert_eq!(output.tool_calls[0].id, "call_a");
    assert_eq!(output.tool_calls[0].arguments_json, "{\"x\":1}");
    assert_eq!(output.tool_calls[1].id, "call_b");
    let result = ToolResult {
        call_id: "call_a".into(),
        text: "42".into(),
    };
    let converted = completed_tool_result(&output.tool_calls[0], &result).unwrap();
    assert!(
        matches!(&converted, Message::User { content } if content.iter().any(|c| matches!(c, rig_core::message::UserContent::ToolResult(t) if t.call.wire()=="call_a")))
    );
    assert!(completed_tool_result(&output.tool_calls[1], &result).is_err());
    let mut malformed = output.tool_calls[0].clone();
    malformed.arguments_json = "[]".into();
    assert!(completed_tool_result(&malformed, &result).is_err());
    sleep(QUIET_WINDOW).await;
    assert_eq!(
        server.count(),
        1,
        "tool proposal cannot cause a second request"
    );
    // Only a *trusted caller's explicit* subsequent operation can put a completed
    // result in history. Verify Rig emits the same tool_call_id on the wire.
    // Only a wire-origin call is replayed as native OpenAI tool history.
    let model = server.model();
    let original = rig_core::completion::CompletionRequest::new("question").tool(
        rig_core::completion::ToolDefinition::new(
            rig_core::message::ToolName::new("lookup").unwrap(),
            "fixture lookup",
            json!({"type":"object"}),
        ),
    );
    let mut first_stream = model.stream(original.clone()).unwrap();
    while let Some(item) = first_stream.next().await {
        item.unwrap();
    }
    let wire_response = first_stream.finish().await.unwrap();
    let _explicit_first = server.next_request().await;
    let mut follow_up = original;
    follow_up
        .chat_history
        .push(wire_response.message().unwrap());
    follow_up.chat_history.push(converted);
    let mut stream = server.model().stream(follow_up).unwrap();
    while let Some(item) = stream.next().await {
        item.unwrap();
    }
    stream.finish().await.unwrap();
    let next = server.next_request().await;
    let tool = next.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap_or_else(|| panic!("mock request messages: {}", next.body["messages"]));
    assert_eq!(tool["tool_call_id"], "call_a");
    assert_eq!(tool["content"], "42");
    assert_eq!(server.count(), 3);
}

#[tokio::test]
async fn error_truncation_and_http_body_secret_are_not_exposed_or_retried() {
    for (reply, expected) in [
        (
            Reply::HttpError {
                status: 503,
                body: json!({"error":{"message":"synthetic-token-12345","code":"secret"}})
                    .to_string(),
                request_id: "synthetic-token-12345",
            },
            demi_core::ProviderErrorKind::Http,
        ),
        (
            Reply::Events(vec![sse(
                "unused",
                json!({"content":"partial"}),
                json!(null),
            )]),
            demi_core::ProviderErrorKind::Truncated,
        ),
        (
            Reply::Events(vec![
                json!({"error":{"message":"synthetic-token-12345","code":"secret"}}).to_string(),
            ]),
            demi_core::ProviderErrorKind::Stream,
        ),
    ] {
        let mut server = MockServer::start(vec![reply], None).await.unwrap();
        let (tx, _) = tokio::sync::broadcast::channel(8);
        let error = provider(&server, Duration::from_secs(2))
            .invoke(req(vec![]), tx)
            .await
            .unwrap_err();
        assert_eq!(error.kind, expected);
        assert!(
            !serde_json::to_string(&error)
                .unwrap()
                .contains("synthetic-token-12345")
        );
        let _ = server.next_request().await;
        sleep(QUIET_WINDOW).await;
        assert_eq!(server.count(), 1);
    }
}

#[tokio::test]
async fn deadline_and_task_abort_close_http_stream_without_retry() {
    let mut server = MockServer::start(
        vec![Reply::HoldAfter(sse(
            "unused",
            json!({"content":"one"}),
            json!(null),
        ))],
        None,
    )
    .await
    .unwrap();
    let (tx, _) = tokio::sync::broadcast::channel(8);
    let error = provider(&server, Duration::from_millis(80))
        .invoke(req(vec![]), tx)
        .await
        .unwrap_err();
    assert_eq!(error.kind, demi_core::ProviderErrorKind::Deadline);
    let _ = server.next_request().await;
    assert!(server.wait_for_disconnect().await);
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);

    let mut server = MockServer::start(vec![Reply::HoldWithoutBody], None)
        .await
        .unwrap();
    let adapter = provider(&server, Duration::from_secs(3));
    let task = tokio::spawn(async move {
        let (tx, _) = tokio::sync::broadcast::channel(8);
        adapter.invoke(req(vec![]), tx).await
    });
    let _ = server.next_request().await;
    task.abort();
    let _ = task.await;
    assert!(server.wait_for_disconnect().await);
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);
}

pub(super) async fn ready(store: &Store) -> String {
    let id = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "Fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "send",
            Command::Send {
                target_id: id.clone(),
                source_id: None,
                text: "ask".into(),
            },
        )
        .await
        .unwrap();
    id
}
pub(super) async fn wait_state(store: &Store, id: &str, state: AgentState) {
    timeout(Duration::from_secs(3), async {
        loop {
            if store.snapshot(id).await.unwrap().agent.state == state {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rig_loopback_two_round_control_result_identity_without_adapter_effects() {
    let first = vec![
        sse(
            "unused",
            json!({"tool_calls":[{"index":0,"id":"call_input","type":"function","function":{"name":"request_input","arguments":"{\"question\":\"Pick one\"}"}}]}),
            json!(null),
        ),
        sse("unused", json!({}), json!("tool_calls")),
        "[DONE]".into(),
    ];
    let mut server = MockServer::start(
        vec![
            Reply::Events(first),
            Reply::Events(final_events("Acknowledged")),
        ],
        None,
    )
    .await
    .unwrap();
    let store = Store::memory().await.unwrap();
    let id = ready(&store).await;
    let runtime = Runtime::start(
        store.clone(),
        Arc::new(provider(&server, Duration::from_secs(3))),
        RuntimeConfig::default(),
    )
    .await
    .unwrap();
    let first = server.next_request().await;
    assert!(first.body.get("run_id").is_none() && first.body.get("invocation_id").is_none());
    assert!(
        first.body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "request_input")
    );
    wait_state(&store, &id, AgentState::WaitingInput).await;
    assert_eq!(server.count(), 1, "parked wait never calls the provider");
    store
        .execute(
            "queued-steer",
            Command::Steer {
                target_id: id.clone(),
                text: "remember tests".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.snapshot(&id).await.unwrap().agent.state,
        AgentState::WaitingInput
    );
    store
        .execute(
            "answer",
            Command::Send {
                target_id: id.clone(),
                source_id: None,
                text: "A".into(),
            },
        )
        .await
        .unwrap();
    let second = server.next_request().await;
    let history = second.body["messages"].as_array().unwrap();
    assert!(
        history
            .iter()
            .any(|m| m["role"] == "assistant" && m["tool_calls"][0]["id"] == "call_input"),
        "{history:?}"
    );
    let tool = history.iter().find(|m| m["role"] == "tool").unwrap();
    assert_eq!(tool["tool_call_id"], "call_input");
    assert!(
        tool["content"].as_str().unwrap().contains("answered"),
        "{history:?}"
    );
    assert!(
        history.iter().position(|m| m["role"] == "tool").unwrap()
            < history
                .iter()
                .position(|m| m["content"]
                    .as_str()
                    .is_some_and(|s| s.contains("remember tests")))
                .unwrap()
    );
    wait_state(&store, &id, AgentState::Idle).await;
    assert_eq!(store.invocations(&id, 0, 10).await.unwrap().len(), 2);
    assert_eq!(server.count(), 2);
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn production_path_intent_before_request_atomic_result_reopen_and_attention() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("provider.sqlite");
    let store = Store::open(&path).await.unwrap();
    let id = ready(&store).await;
    let mut server = MockServer::start(vec![Reply::Events(tool_events())], None)
        .await
        .unwrap();
    let runtime = Runtime::start(
        store.clone(),
        Arc::new(provider(&server, Duration::from_secs(3))),
        RuntimeConfig::default(),
    )
    .await
    .unwrap();
    let _request = server.next_request().await;
    let entries = store.invocations(&id, 0, 10).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].intent.class, EffectClass::ProviderBillable);
    assert_eq!(
        entries[0].provider_turn.as_ref().unwrap().selection.model,
        "demi-local-mock"
    );
    assert!(matches!(
        entries[0].state,
        InvocationState::Started | InvocationState::Succeeded
    ));
    wait_state(&store, &id, AgentState::NeedsAttention).await;
    assert!(
        store
            .execute(
                "retry-proposal",
                Command::Retry {
                    target_id: id.clone()
                }
            )
            .await
            .is_err()
    );
    let entry = &store.invocations(&id, 0, 10).await.unwrap()[0];
    assert_eq!(entry.state, InvocationState::Succeeded);
    assert_eq!(
        entry
            .provider_turn
            .as_ref()
            .unwrap()
            .response
            .as_ref()
            .unwrap()
            .tool_calls[0]
            .id,
        "call_a"
    );
    assert_eq!(
        store
            .snapshot(&id)
            .await
            .unwrap()
            .messages
            .last()
            .unwrap()
            .content,
        "split answer"
    );
    runtime.shutdown().await.unwrap();
    drop(store);
    let reopened = timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(&path).await {
                Ok(s) => break s,
                Err(_) => sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(
        reopened.snapshot(&id).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert_eq!(
        reopened.invocations(&id, 0, 10).await.unwrap()[0]
            .provider_turn
            .as_ref()
            .unwrap()
            .response
            .as_ref()
            .unwrap()
            .usage
            .total_tokens,
        Some(22)
    );
    let persisted = reopened.invocations(&id, 0, 10).await.unwrap();
    let restored_call = &persisted[0]
        .provider_turn
        .as_ref()
        .unwrap()
        .response
        .as_ref()
        .unwrap()
        .tool_calls[0];
    let converted = completed_tool_result(
        restored_call,
        &ToolResult {
            call_id: "call_a".into(),
            text: "42".into(),
        },
    )
    .unwrap();
    assert!(
        matches!(converted, Message::User { content } if content.iter().any(|item| matches!(item,rig_core::message::UserContent::ToolResult(result) if result.call.wire()=="call_a")))
    );
    assert_eq!(
        reopened
            .search(&id, "split answer", 10)
            .await
            .unwrap()
            .len(),
        1
    );
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn provider_error_is_unknown_after_restart_no_raw_secret_in_db() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("error.sqlite");
    let store = Store::open(&path).await.unwrap();
    let id = ready(&store).await;
    let mut server = MockServer::start(
        vec![Reply::HttpError {
            status: 503,
            body: json!({"error":{"message":"synthetic-token-12345"}}).to_string(),
            request_id: "synthetic-token-12345",
        }],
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
    wait_state(&store, &id, AgentState::NeedsAttention).await;
    let entry = &store.invocations(&id, 0, 10).await.unwrap()[0];
    assert_eq!(entry.state, InvocationState::Unknown);
    assert_eq!(
        entry
            .provider_turn
            .as_ref()
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .http_status,
        Some(503)
    );
    runtime.shutdown().await.unwrap();
    drop(store);
    // WAL contents may still be present; no known credential can occur in either file.
    for suffix in ["", "-wal"] {
        if let Ok(bytes) = std::fs::read(format!("{}{suffix}", path.display())) {
            assert!(!bytes.windows(21).any(|w| w == b"synthetic-token-12345"));
        }
    }
    let reopened = Store::open(&path).await.unwrap();
    assert_eq!(
        reopened.invocations(&id, 0, 10).await.unwrap()[0].state,
        InvocationState::Unknown
    );
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn successful_secret_bearing_output_is_sanitized_before_durable_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("success-secret.sqlite");
    let store = Store::open(&path).await.unwrap();
    let id = ready(&store).await;
    let mut server = MockServer::start(
        vec![Reply::Events(vec![
            sse("unused", json!({"content":"synthetic-token-"}), json!(null)),
            sse("unused", json!({"content":"12345"}), json!(null)),
            sse("unused", json!({}), json!("stop")),
            "[DONE]".into(),
        ])],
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
    wait_state(&store, &id, AgentState::Idle).await;
    assert_eq!(
        store
            .snapshot(&id)
            .await
            .unwrap()
            .messages
            .last()
            .unwrap()
            .content,
        "[REDACTED]"
    );
    runtime.shutdown().await.unwrap();
    drop(store);
    for suffix in ["", "-wal"] {
        if let Ok(bytes) = std::fs::read(format!("{}{suffix}", path.display())) {
            assert!(!bytes.windows(21).any(|w| w == b"synthetic-token-12345"));
        }
    }
    sleep(QUIET_WINDOW).await;
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn selected_compaction_is_untrusted_user_data_on_actual_wire_not_verbatim_history() {
    use demi_core::context::SummaryMetadata;
    let store = Store::memory().await.unwrap();
    let id = ready(&store).await;
    let work = store.claim(&id).await.unwrap().unwrap();
    store
        .finish(&work, "ORIGINAL_ASSISTANT_SOURCE", false)
        .await
        .unwrap();
    let end = store
        .snapshot(&id)
        .await
        .unwrap()
        .messages
        .last()
        .unwrap()
        .id;
    let source = store.compaction_source(&id, end).await.unwrap();
    let summary = store
        .compact_context(
            "selected-v1",
            source.basis,
            "LOCAL_SUMMARY_ONLY".into(),
            SummaryMetadata {
                provenance: "owner/local-fixture".into(),
                model: None,
                usage: None,
            },
        )
        .await
        .unwrap();
    store
        .execute(
            "followup",
            Command::Send {
                target_id: id.clone(),
                source_id: None,
                text: "current question".into(),
            },
        )
        .await
        .unwrap();
    let work = store.claim(&id).await.unwrap().unwrap();
    let mut server = MockServer::start(vec![Reply::Events(final_events("answer"))], None)
        .await
        .unwrap();
    let adapter = provider(&server, Duration::from_secs(3));
    let request = store
        .project_context(&work, adapter.selection().unwrap())
        .await
        .unwrap();
    assert_eq!(request.context[0].role, ContextRole::Summary);
    let (tx, _) = tokio::sync::broadcast::channel(8);
    adapter.invoke(request, tx).await.unwrap();
    let wire = server.next_request().await;
    let messages = wire.body["messages"].as_array().unwrap();
    // Rig may coalesce adjacent user messages; it must not promote the
    // summary to assistant/system history or lose its provenance/order.
    assert!(messages.iter().all(|m| m["role"] == "user"));
    let text = serde_json::to_string(messages).unwrap();
    assert!(text.find("LOCAL_SUMMARY_ONLY").unwrap() < text.find("current question").unwrap());
    assert!(text.contains("not verbatim source"));
    assert!(text.contains("LOCAL_SUMMARY_ONLY"));
    assert!(text.contains(&summary.basis.source_sha256));
    assert!(!wire.body.to_string().contains("ORIGINAL_ASSISTANT_SOURCE"));
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn secret_in_stream_fragments_or_tool_arguments_is_redacted_before_commit() {
    let key = "synthetic-token-12345";
    let mut server = MockServer::start(vec![Reply::Events(vec![
        sse("unused",json!({"content":"synthetic-token-"}),json!(null)),
        sse("unused",json!({"content":"12345"}),json!(null)),
        sse("unused",json!({"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":format!("{{\"secret\":\"{key}\"}}")}}]}),json!(null)),
        sse("unused",json!({}),json!("tool_calls")), "[DONE]".into()])],None).await.unwrap();
    let (tx, _) = tokio::sync::broadcast::channel(8);
    let response = provider(&server, Duration::from_secs(2))
        .invoke(req(vec![test_tool()]), tx)
        .await
        .unwrap();
    assert!(!serde_json::to_string(&response).unwrap().contains(key));
    assert_eq!(response.text, "[REDACTED]");
    assert!(response.tool_calls[0].arguments_json.contains("[REDACTED]"));
    let _ = server.next_request().await;
}
