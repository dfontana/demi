use super::*;
#[path = "runtime_tests.rs"]
mod runtime;
use super::fixture::{Reply, Server};
use demi_core::{CONTEXT_VERSION, ContextMessage, ContextRole};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};
fn request(model: &str) -> ProviderRequest {
    ProviderRequest {
        version: CONTEXT_VERSION,
        agent_id: "agent".into(),
        invocation_id: "invocation".into(),
        run_id: "run".into(),
        selection: ProviderSelection {
            provider: "openai-codex".into(),
            model: model.into(),
        },
        context: vec![ContextMessage {
            role: ContextRole::User,
            text: "hello".into(),
        }],
        tools: vec![],
    }
}
fn sse(events: Vec<Value>) -> String {
    events
        .into_iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect()
}
fn completed(output: Value) -> Value {
    json!({"type":"response.completed", "response":{"id":"resp_fixture", "status":"completed", "output":output, "usage":{"input_tokens":10,"output_tokens":3,"total_tokens":13}}})
}
fn answer(text: &str) -> String {
    sse(vec![completed(
        json!([{"type":"message","id":"msg_fixture","role":"assistant","status":"completed","content":[{"type":"output_text","text":text,"annotations":[]}]}]),
    )])
}
fn provider(temp: &tempfile::TempDir, server: &Server, model: &str) -> CodexProvider {
    let parent = temp.path().join("demi/auth");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&parent)
        .unwrap();
    let path = parent.join("chatgpt.json");
    if !path.exists() {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        file.write_all(json!({"access_token":"fixture-private-access","refresh_token":"fixture-private-refresh","account_id":"fixture-private-account","expires_at":4102444800i64}).to_string().as_bytes()).unwrap();
    }
    let mut provider =
        CodexProvider::new(model, CodexAuth::for_tests(path, server.base.clone())).unwrap();
    provider.endpoint = Some(server.base.clone());
    provider
}
#[tokio::test]
async fn canonical_subscription_wire_usage_redaction_and_tool_result_identity() {
    let id = format!("call_{}", "x".repeat(80));
    let item = json!({"type":"function_call","id":"fc_fixture","call_id":id,"name":"lookup","arguments":"{\"q\":\"fixture-private-refresh\"}","status":"completed"});
    let mut added = item.clone();
    added["arguments"] = json!("");
    let calls = sse(vec![
        json!({"type":"response.output_item.added","output_index":0,"item":added}),
        json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":"{\"q\":\"fixture-private-refresh\"}"}),
        json!({"type":"response.output_item.done","output_index":0,"item":item}),
        completed(json!([])),
    ]);
    let mut server = Server::new(vec![
        Reply::Sse(calls),
        Reply::Sse(answer(
            "safe fixture-private-access fixture-private-refresh fixture-private-account",
        )),
    ])
    .await;
    let temp = tempfile::tempdir().unwrap();
    let provider = provider(&temp, &server, "configured-codex");
    let (progress, _) = broadcast::channel(16);
    let mut first = request("configured-codex");
    first.tools.push(demi_core::ToolDefinition {
        name: "lookup".into(),
        description: "fixture".into(),
        parameters_json: "{\"type\":\"object\",\"properties\":{\"q\":{\"type\":\"string\"}}}"
            .into(),
    });
    let response = provider
        .invoke(first.clone(), progress.clone())
        .await
        .unwrap();
    assert_eq!(response.tool_calls[0].id, id);
    assert!(!response.tool_calls[0].arguments_json.contains("private"));
    let wire = server.next().await;
    assert_eq!(wire.path, "/responses");
    assert!(
        wire.headers
            .to_lowercase()
            .contains("authorization: bearer fixture-private-access")
    );
    assert!(
        wire.headers
            .to_lowercase()
            .contains("chatgpt-account-id: fixture-private-account")
    );
    let body: Value = serde_json::from_slice(&wire.body).unwrap();
    assert_eq!(body["model"], "configured-codex");
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
    assert!(body.get("messages").is_none());
    let mut second = first;
    for _ in 0..2 {
        second.context.push(ContextMessage {
            role: ContextRole::AssistantCalls,
            text: serde_json::to_string(&response).unwrap(),
        });
        second.context.push(ContextMessage {
            role: ContextRole::ToolResult,
            text: serde_json::to_string(&demi_core::ToolResult {
                call_id: id.clone(),
                text: "untrusted tool fixture".into(),
            })
            .unwrap(),
        });
    }
    let response = provider.invoke(second, progress).await.unwrap();
    assert_eq!(response.usage.total_tokens, Some(13));
    assert_eq!(response.response_id.as_deref(), Some("resp_fixture"));
    assert!(!response.text.contains("private"));
    let wire: Value = serde_json::from_slice(&server.next().await.body).unwrap();
    let input = wire["input"].as_array().unwrap();
    let call = input.iter().find(|i| i["type"] == "function_call").unwrap();
    let result = input
        .iter()
        .find(|i| i["type"] == "function_call_output")
        .unwrap();
    assert_eq!(call["call_id"], id);
    assert_eq!(result["call_id"], id);
    assert_eq!(
        input
            .iter()
            .filter(|i| i["type"] == "function_call" && i["call_id"] == id)
            .count(),
        2
    );
    assert_eq!(
        input
            .iter()
            .filter(|i| i["type"] == "function_call_output" && i["call_id"] == id)
            .count(),
        2
    );
    server.shutdown().await;
}
#[tokio::test]
async fn errors_truncation_and_cancellation_do_not_fallback_or_leak() {
    let mut server = Server::new(vec![
        Reply::Json(403, "raw-secret-upstream".into()),
        Reply::Sse(sse(vec![
            json!({"type":"response.output_text.delta","output_index":0,"delta":"partial"}),
        ])),
        Reply::Hold,
    ])
    .await;
    let temp = tempfile::tempdir().unwrap();
    let provider = Arc::new(provider(&temp, &server, "configured"));
    let (tx, _) = broadcast::channel(8);
    let error = provider
        .invoke(request("configured"), tx.clone())
        .await
        .unwrap_err();
    assert_eq!(error.http_status, Some(403));
    assert!(!format!("{error:?}").contains("secret"));
    server.next().await;
    assert!(
        provider
            .invoke(request("configured"), tx.clone())
            .await
            .is_err()
    );
    server.next().await;
    let worker = tokio::spawn(async move { provider.invoke(request("configured"), tx).await });
    server.next().await;
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), server.records.recv())
            .await
            .is_err()
    );
    server.shutdown().await;
}
#[tokio::test]
async fn missing_session_never_dispatches_backend_or_device_flow_or_invents_http_status() {
    let temp = tempfile::tempdir().unwrap();
    let mut server = Server::new(vec![]).await;
    let auth = CodexAuth::for_tests(
        temp.path().join("demi/auth/chatgpt.json"),
        server.base.clone(),
    );
    let mut provider = CodexProvider::new("configured", auth.clone()).unwrap();
    provider.endpoint = Some(server.base.clone());
    let (tx, _) = broadcast::channel(8);
    let error = provider
        .invoke(request("configured"), tx)
        .await
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::InvalidRequest);
    assert_eq!(error.http_status, None);
    assert!(auth.needs_login());
    assert!(auth::LOGIN_NEEDED.contains("/login"));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), server.records.recv())
            .await
            .is_err()
    );
    server.shutdown().await;
}

#[tokio::test]
async fn backend_401_future_token_requires_explicit_login_refresh_or_device_without_replay() {
    for invalid_grant in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let mut server = Server::new(vec![Reply::Json(401, "private-rejection".into())]).await;
        let provider = provider(&temp, &server, "configured");
        let path = temp.path().join("demi/auth/chatgpt.json");
        let original = fs::read(&path).unwrap();
        let (tx, _) = broadcast::channel(8);
        let failure = provider
            .invoke(request("configured"), tx.clone())
            .await
            .unwrap_err();
        assert_eq!(failure.http_status, Some(401));
        assert_eq!(server.next().await.path, "/responses");
        assert!(provider.auth.needs_login());
        assert_eq!(
            fs::read(&path).unwrap(),
            original,
            "401 does not mutate the cache"
        );
        let failure = provider
            .invoke(request("configured"), tx.clone())
            .await
            .unwrap_err();
        assert_eq!(failure.kind, ProviderErrorKind::InvalidRequest);
        assert_eq!(failure.http_status, None);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), server.records.recv())
                .await
                .is_err(),
            "ordinary work cannot prompt, refresh the rejected token, or replay the request"
        );
        // A future-expiry JWT lets Rig save/reuse the replacement without another refresh.
        let token = "x.eyJleHAiOjQxMDI0NDQ4MDB9.x";
        if invalid_grant {
            server.push(Reply::Json(
                401,
                json!({"error":"invalid_grant"}).to_string(),
            ));
            server.push(fixture::json(
                json!({"device_auth_id":"private-device", "user_code":"NEW-CODE", "interval":0}),
            ));
            server.push(fixture::json(
                json!({"authorization_code":"private-code", "code_verifier":"private-verifier"}),
            ));
        }
        server.push(fixture::json(
            json!({"access_token":token, "refresh_token":"new-private-refresh"}),
        ));
        let mut login = provider.auth.start_login();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), login.join())
                .await
                .unwrap()
        );
        assert!(matches!(*login.status.borrow(), auth::LoginStatus::Success));
        assert!(!provider.auth.needs_login());
        let refresh = server.next().await;
        assert_eq!(refresh.path, "/oauth/token");
        assert!(
            String::from_utf8(refresh.body)
                .unwrap()
                .contains("grant_type=refresh_token")
        );
        if invalid_grant {
            assert_eq!(
                server.next().await.path,
                "/api/accounts/deviceauth/usercode"
            );
            assert_eq!(server.next().await.path, "/api/accounts/deviceauth/token");
            assert_eq!(server.next().await.path, "/oauth/token");
        }
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["access_token"], token);
        assert_eq!(saved["expires_at"], 4102444800i64);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), server.records.recv())
                .await
                .is_err(),
            "login cannot retry/resume provider work"
        );
        server.push(Reply::Sse(answer("explicit fresh attempt")));
        assert_eq!(
            provider
                .invoke(request("configured"), tx)
                .await
                .unwrap()
                .text,
            "explicit fresh attempt"
        );
        let fresh = server.next().await;
        assert_eq!(fresh.path, "/responses");
        assert!(fresh.headers.contains(token));
        server.shutdown().await;
    }
}

#[tokio::test]
async fn stale_backend_401_does_not_invalidate_another_models_refreshed_credential() {
    let temp = tempfile::tempdir().unwrap();
    let (release, gate) = tokio::sync::oneshot::channel();
    let mut old_server = Server::new(vec![Reply::GatedJson(
        401,
        gate,
        "private-rejection".into(),
    )])
    .await;
    let old = provider(&temp, &old_server, "old-model");
    let path = temp.path().join("demi/auth/chatgpt.json");
    let token = "x.eyJleHAiOjQxMDI0NDQ4MDB9.x";
    let mut auth_server = Server::new(vec![fixture::json(
        json!({"access_token":token, "refresh_token":"rotated-private-refresh"}),
    )])
    .await;
    let auth = CodexAuth::for_tests(path.clone(), auth_server.base.clone());
    let old = Arc::new(CodexProvider {
        auth: auth.clone(),
        ..old
    });
    let (tx, _) = broadcast::channel(8);
    let worker = {
        let old = old.clone();
        let tx = tx.clone();
        tokio::spawn(async move { old.invoke(request("old-model"), tx).await })
    };
    let first = old_server.next().await;
    assert!(first.headers.contains("fixture-private-access"));
    // While that request is in flight, another model refreshes the shared session.
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["expires_at"] = json!(0);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let mut new_server = Server::new(vec![Reply::Sse(answer("new model"))]).await;
    let mut newer = CodexProvider::new("new-model", auth.clone()).unwrap();
    newer.endpoint = Some(new_server.base.clone());
    newer.invoke(request("new-model"), tx).await.unwrap();
    assert_eq!(auth_server.next().await.path, "/oauth/token");
    assert!(new_server.next().await.headers.contains(token));
    let replacement = fs::read(&path).unwrap();
    release.send(()).unwrap();
    assert_eq!(worker.await.unwrap().unwrap_err().http_status, Some(401));
    assert!(
        !auth.needs_login(),
        "stale rejection must not poison the newer session"
    );
    let mut login = auth.start_login();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), login.join())
            .await
            .unwrap()
    );
    assert!(matches!(*login.status.borrow(), auth::LoginStatus::Success));
    assert_eq!(fs::read(&path).unwrap(), replacement);
    for server in [&mut old_server, &mut new_server, &mut auth_server] {
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(30), server.records.recv())
                .await
                .is_err()
        );
        server.shutdown().await;
    }
}

#[tokio::test]
async fn malformed_snapshot_receipts_and_oversize_streams_fail_closed() {
    let malformed = [
        json!([{"type":"function_call","id":"fc_1","name":"lookup","arguments":"{}"}]),
        json!([{"type":"function_call","id":"fc_1","call_id":"duplicate","name":"lookup","arguments":"{}"},{"type":"function_call","id":"fc_2","call_id":"duplicate","name":"lookup","arguments":"{}"}]),
    ];
    let mut replies: Vec<_> = malformed
        .into_iter()
        .map(|output| Reply::Sse(sse(vec![completed(output)])))
        .collect();
    replies.push(Reply::Sse(answer(&"x".repeat(129 * 1024))));
    let mut server = Server::new(replies).await;
    let temp = tempfile::tempdir().unwrap();
    let provider = provider(&temp, &server, "configured");
    let (tx, _) = broadcast::channel(8);
    for _ in 0..2 {
        let error = provider
            .invoke(request("configured"), tx.clone())
            .await
            .unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::Stream);
        server.next().await;
    }
    let error = provider
        .invoke(request("configured"), tx)
        .await
        .unwrap_err();
    assert_eq!(error.kind, ProviderErrorKind::Limit);
    server.shutdown().await;
}

#[test]
fn configured_pool_exposes_only_selected_backend_and_rejects_thinking() {
    use crate::model_pool::*;
    let config = ModelPoolConfig::from_json(br#"{"version":1,"models":[{"model":"openai-codex/configured-pro"},{"model":"openai-codex/configured-lite"},{"model":"openai/billed-api"}],"default":"configured-pro","cheap":"configured-lite"}"#).unwrap();
    let router = config
        .build_router(ProviderAvailability {
            openai: false,
            codex: true,
        })
        .unwrap();
    assert_eq!(router.registry().models().len(), 2);
    let model = router
        .select_for_foreground_turn(ModelPreset::Default, &ModelRequest::default())
        .unwrap();
    assert_eq!(model.canonical_id(), "openai-codex/configured-pro");
    assert!(
        router
            .registry()
            .resolve(
                &ModelRequest::new(Some("configured-pro".into()))
                    .with_thinking(ThinkingLevel::High)
            )
            .is_err()
    );
    assert!(
        router
            .registry()
            .resolve_exact(&ModelRequest::new(Some("openai/configured-pro".into())))
            .is_err()
    );
}
