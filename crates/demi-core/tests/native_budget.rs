use demi_core::{
    Command, ContextRole, EffectClass, InvocationIntent, ProposedToolCall, ProviderErrorKind,
    ProviderResponse, ProviderSelection, ProviderUsage, Store, Work,
    native::{MAX_OUTPUT_BYTES, NativeToolResult},
    provider::{MAX_CONTEXT_BYTES, MAX_ORDINARY_MESSAGE_BYTES, project, valid_context},
};

fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: "mock".into(),
        model: "fixture".into(),
    }
}
fn proposal(id: &str, text: &str) -> ProviderResponse {
    ProviderResponse {
        text: text.into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: id.into(),
            name: "read_file".into(),
            arguments_json: r#"{"path":"a","max_bytes":16384}"#.into(),
        }],
    }
}
async fn prepared() -> (Store, Work, demi_core::RunAuthority, String) {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&root, Some("scope"))
        .await
        .unwrap();
    store
        .execute(
            "task",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "read".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(&root).await.unwrap().unwrap();
    let id = "owner-chosen-provider-invocation".to_owned();
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: id.clone(),
                run_id: work.run_id.clone(),
                agent_id: root.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "1".into(),
                target: "mock".into(),
                scope: root,
                policy: "test".into(),
                operation_fingerprint: work.run_id.clone(),
                recipient_key: None,
                retry_of: None,
            },
            Some(selection()),
        )
        .await
        .unwrap();
    assert!(store.start_invocation(&id).await.unwrap());
    (store, work, authority, id)
}

#[tokio::test]
async fn public_proposals_enforce_actual_id_and_whole_response_before_persistence() {
    let (store, work, authority, id) = prepared().await;
    for bad in [
        proposal(&"a".repeat(129), "reading"),
        proposal("", "reading"),
        proposal("call", ""),
        proposal("call", "\0"),
        proposal("call", &"x".repeat(4096)),
    ] {
        assert!(
            store
                .finish_authorized_native_provider_invocation(
                    &authority,
                    &id,
                    &bad.text.clone(),
                    false,
                    Some(bad)
                )
                .await
                .is_err()
        );
        assert!(store.pending_native(&work.run_id).await.unwrap().is_none());
        assert!(
            !store
                .snapshot(&work.agent.id)
                .await
                .unwrap()
                .messages
                .iter()
                .any(|m| m.role == "assistant_calls")
        );
    }
    // No convention about a UUID or `native:` prefix for provider call IDs.
    let call_id = "x".repeat(128);
    let mut accepted = proposal(&call_id, "");
    // Exercise the largest accepted serialized response, including proposal text.
    let overhead = serde_json::to_vec(&accepted).unwrap().len();
    accepted.text = "x".repeat(4096 - overhead);
    assert_eq!(serde_json::to_vec(&accepted).unwrap().len(), 4096);
    assert!(
        store
            .finish_authorized_native_provider_invocation(
                &authority,
                &id,
                &accepted.text.clone(),
                false,
                Some(accepted)
            )
            .await
            .unwrap()
    );
    let native_id = store.pending_native(&work.run_id).await.unwrap().unwrap();
    let dispatch = store.start_native(&native_id).await.unwrap().unwrap();
    assert_eq!(dispatch.call.id, call_id);
    // Valid JSON with maximally escaping ASCII pairs: the second JSON layer doubles them.
    let raw = format!("\"{}\"", "\\\\".repeat((MAX_OUTPUT_BYTES - 2) / 2));
    assert_eq!(raw.len(), MAX_OUTPUT_BYTES);
    assert!(
        store
            .finish_native(&dispatch, NativeToolResult::Output(raw.clone()))
            .await
            .unwrap()
    );
    let snapshot = store.snapshot(&work.agent.id).await.unwrap();
    let pair = snapshot
        .messages
        .iter()
        .position(|m| m.role == "assistant_calls")
        .unwrap();
    let result = &snapshot.messages[pair + 1];
    assert_eq!(result.role, "tool_result");
    let paired: demi_core::ToolResult = serde_json::from_str(&result.content).unwrap();
    assert_eq!(paired.call_id, call_id);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&paired.text).unwrap()["data"],
        serde_json::from_str::<serde_json::Value>(&raw).unwrap()
    );
    assert!(result.content.len() > MAX_ORDINARY_MESSAGE_BYTES);
    assert!(result.content.len() < 36 * 1024);
    let mut pair_work = Work {
        messages: snapshot.messages.clone(),
        ..work
    };
    let projected = project(&pair_work, selection()).unwrap();
    assert!(valid_context(&projected.context));
    assert!(
        projected
            .context
            .iter()
            .map(|m| m.text.len())
            .sum::<usize>()
            <= MAX_CONTEXT_BYTES
    );
    assert_eq!(
        projected
            .context
            .iter()
            .find(|m| m.role == ContextRole::ToolResult)
            .unwrap()
            .text,
        result.content
    );
    // Maximum accepted proposal + escaping result + two full ordinary inputs
    // fit together. Subsequent oversized input must fail, not evict the pair.
    let mut notice = pair_work.messages.last().unwrap().clone();
    notice.role = "user".into();
    notice.content = "n".repeat(MAX_ORDINARY_MESSAGE_BYTES);
    pair_work.messages.extend([notice.clone(), notice]);
    let adjacent = project(&pair_work, selection()).unwrap();
    assert_eq!(
        adjacent
            .context
            .iter()
            .rev()
            .take(4)
            .map(|m| &m.role)
            .collect::<Vec<_>>(),
        vec![
            &ContextRole::User,
            &ContextRole::User,
            &ContextRole::ToolResult,
            &ContextRole::AssistantCalls
        ]
    );
    assert!(adjacent.context.iter().map(|m| m.text.len()).sum::<usize>() <= MAX_CONTEXT_BYTES);
}

#[tokio::test]
async fn host_json_representation_and_depth_boundaries_survive_projection() {
    let mut inputs: Vec<_> = [("-0", 5461), ("1e15", 3276)]
        .into_iter()
        .map(|(number, count)| format!("[{}{number}]", format!("{number},").repeat(count - 1)))
        .collect();
    inputs.push(format!(
        "{}\"{}\"{}",
        "[".repeat(127),
        "x".repeat(12_500),
        "]".repeat(127)
    ));
    for raw in inputs {
        assert!(serde_json::from_str::<serde_json::Value>(&raw).is_ok());
        let (store, work, authority, id) = prepared().await;
        let response = proposal(&"n".repeat(128), "reading");
        store
            .finish_authorized_native_provider_invocation(
                &authority,
                &id,
                "reading",
                false,
                Some(response),
            )
            .await
            .unwrap();
        let native_id = store.pending_native(&work.run_id).await.unwrap().unwrap();
        let dispatch = store.start_native(&native_id).await.unwrap().unwrap();
        assert!(raw.len() <= MAX_OUTPUT_BYTES);
        assert!(raw.len() > MAX_ORDINARY_MESSAGE_BYTES);
        assert!(
            store
                .finish_native(&dispatch, NativeToolResult::Output(raw.clone()))
                .await
                .unwrap()
        );
        let snapshot = store.snapshot(&work.agent.id).await.unwrap();
        let result: demi_core::ToolResult =
            serde_json::from_str(&snapshot.messages.last().unwrap().content).unwrap();
        assert_eq!(
            result.text,
            format!("{{\"untrusted\":true,\"data\":{raw}}}")
        );
        assert!(
            snapshot.messages.last().unwrap().content.len()
                <= demi_core::native::MAX_RESULT_MESSAGE_BYTES
        );
        assert!(valid_context(
            &project(
                &Work {
                    messages: snapshot.messages,
                    ..work
                },
                selection()
            )
            .unwrap()
            .context
        ));
    }
}

#[tokio::test]
async fn malformed_and_oversized_host_results_are_whole_limit_errors() {
    for raw in ["{bad".into(), "x".repeat(MAX_OUTPUT_BYTES + 1)] {
        let (store, work, authority, id) = prepared().await;
        let call_id = "\"".repeat(128);
        let response = proposal(&call_id, "reading");
        assert!(
            store
                .finish_authorized_native_provider_invocation(
                    &authority,
                    &id,
                    "reading",
                    false,
                    Some(response)
                )
                .await
                .unwrap()
        );
        let native_id = store.pending_native(&work.run_id).await.unwrap().unwrap();
        let dispatch = store.start_native(&native_id).await.unwrap().unwrap();
        assert!(
            store
                .finish_native(&dispatch, NativeToolResult::Output(raw))
                .await
                .unwrap()
        );
        let snapshot = store.snapshot(&work.agent.id).await.unwrap();
        let result: demi_core::ToolResult =
            serde_json::from_str(&snapshot.messages.last().unwrap().content).unwrap();
        assert_eq!(result.call_id, call_id);
        assert_eq!(result.text, r#"{"error":"limit"}"#);
        let projected = project(
            &Work {
                messages: snapshot.messages,
                ..work
            },
            selection(),
        )
        .unwrap();
        assert!(valid_context(&projected.context));
    }
}

#[tokio::test]
async fn active_pair_and_deferred_input_survive_reopen_or_fail_closed_on_overflow() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("budget.sqlite");
    let store = Store::open(&path).await.unwrap();
    let agent = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&agent, Some("scope"))
        .await
        .unwrap();
    store
        .execute(
            "task",
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "read".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(&agent).await.unwrap().unwrap();
    let id = format!("provider:{}", work.run_id);
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: id.clone(),
                run_id: work.run_id.clone(),
                agent_id: agent.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "1".into(),
                target: "mock".into(),
                scope: agent.clone(),
                policy: "test".into(),
                operation_fingerprint: work.run_id.clone(),
                recipient_key: None,
                retry_of: None,
            },
            Some(selection()),
        )
        .await
        .unwrap();
    store.start_invocation(&id).await.unwrap();
    let response = proposal(&"c".repeat(128), "reading");
    store
        .finish_authorized_native_provider_invocation(
            &authority,
            &id,
            "reading",
            false,
            Some(response),
        )
        .await
        .unwrap();
    let native_id = store.pending_native(&work.run_id).await.unwrap().unwrap();
    let dispatch = store.start_native(&native_id).await.unwrap().unwrap();
    store
        .execute(
            "later",
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "deferred input".into(),
            },
        )
        .await
        .unwrap();
    let raw = format!("\"{}\"", "\\\\".repeat((MAX_OUTPUT_BYTES - 2) / 2));
    store
        .finish_native(&dispatch, NativeToolResult::Output(raw))
        .await
        .unwrap();
    let expected = store.snapshot(&agent).await.unwrap().messages;
    assert_eq!(expected[expected.len() - 1].content, "deferred input");
    drop(store);
    let store = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Ok(reopened) = Store::open(&path).await {
                break reopened;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let reopened = store.snapshot(&agent).await.unwrap().messages;
    assert_eq!(
        reopened
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>()
    );
    let (work, _) = store.claim_authorized(&agent).await.unwrap().unwrap();
    let projection = project(&work, selection()).unwrap();
    assert_eq!(
        projection
            .context
            .iter()
            .rev()
            .map(|m| &m.role)
            .take(3)
            .collect::<Vec<_>>(),
        vec![
            &ContextRole::User,
            &ContextRole::ToolResult,
            &ContextRole::AssistantCalls
        ]
    );
    assert!(valid_context(&projection.context));
    // Newest entries may fill the budget, but cannot silently displace this active pair.
    let mut crowded = work;
    let mut extra = crowded.messages.last().unwrap().clone();
    extra.content = "n".repeat(MAX_ORDINARY_MESSAGE_BYTES - 70);
    for i in 0..4 {
        extra.id += i + 1;
        crowded.messages.push(extra.clone());
    }
    assert_eq!(
        project(&crowded, selection()).unwrap_err().kind,
        ProviderErrorKind::Limit
    );
}
