use super::tests::{provider, ready, req, sse, wait_state};
use super::*;
use demi_core::{
    AgentState, Command, InvocationState, ProviderErrorKind, Runtime, RuntimeConfig, Store,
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
