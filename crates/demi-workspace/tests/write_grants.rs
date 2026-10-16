use demi_core::{Command, EffectKind, Store};
use demi_workspace::registration;

#[cfg(target_os = "linux")]
#[tokio::test]
async fn registered_same_scope_regrant_invalidates_unparked_proposal_without_fencing_provider() {
    use demi_core::{
        AgentState, ApprovalRequest, EffectClass, InvocationIntent, InvocationState,
        ProposedToolCall, ProviderResponse, ProviderSelection, ProviderUsage,
    };
    let dir = tempfile::tempdir().unwrap();
    let store = Store::memory().await.unwrap();
    let reg = registration::register(&store, dir.path(), vec![])
        .await
        .unwrap();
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
    registration::grant_write(&store, &agent, &reg.scope)
        .await
        .unwrap();
    store
        .execute(
            "send",
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "begin".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(&agent).await.unwrap().unwrap();
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: "independent provider".into(),
                run_id: work.run_id,
                agent_id: agent.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "v1".into(),
                target: "offline".into(),
                scope: "offline".into(),
                policy: "explicit".into(),
                operation_fingerprint: "fixture".into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "offline".into(),
                model: "fixture".into(),
            }),
        )
        .await
        .unwrap();
    assert!(
        store
            .start_invocation("independent provider")
            .await
            .unwrap()
    );
    let token = store
        .begin_write_proposal(
            &authority,
            "independent provider",
            ProviderResponse {
                text: "proposal".into(),
                response_id: None,
                usage: ProviderUsage {
                    input_tokens: None,
                    output_tokens: None,
                    total_tokens: None,
                },
                tool_calls: vec![ProposedToolCall {
                    id: "independent call".into(),
                    name: "replace_existing_file".into(),
                    arguments_json: r#"{"path":"file","replacement":"after"}"#.into(),
                }],
            },
        )
        .await
        .unwrap();
    let request = ApprovalRequest {
        invocation_id: token.approval_id().into(),
        kind: EffectKind::Write,
        operation: "replace_existing_file".into(),
        target: "file".into(),
        parameters: b"opaque trusted-host fixture".to_vec(),
        version: "v1".into(),
        scope: reg.scope.clone(),
    };
    assert!(store.approvals(&agent, 0, 100).await.unwrap().is_empty());
    registration::grant_write(&store, &agent, &reg.scope)
        .await
        .unwrap();
    assert_eq!(
        store
            .effect_grant(&agent, EffectKind::Write)
            .await
            .unwrap()
            .epoch,
        2
    );
    assert!(!store.write_proposal_live(&token).await.unwrap());
    assert!(store.park_write_proposal(&token, request).await.is_err());
    assert!(store.approvals(&agent, 0, 100).await.unwrap().is_empty());
    assert_eq!(
        store.snapshot(&agent).await.unwrap().agent.state,
        AgentState::Running
    );
    assert_eq!(
        store.invocations(&agent, 0, 100).await.unwrap()[0].state,
        InvocationState::Started
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn write_helper_fails_closed_without_mutating_stored_opaque_grant() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::memory().await.unwrap();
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
        .set_effect_grant(&agent, EffectKind::Write, Some("opaque legacy"))
        .await
        .unwrap();
    let reg = store.register_workspace(dir.path().to_str().unwrap(), r#"{"version":2,"identity":{"boot":"fixture","mount":1,"dev_major":1,"dev_minor":1,"inode":1,"birth_seconds":1,"birth_nanos":0},"ignored":[]}"#)
        .await.unwrap();
    let before = store.effect_grant(&agent, EffectKind::Write).await.unwrap();
    let events = serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap();
    assert!(
        registration::grant_write(&store, &agent, &reg.scope)
            .await
            .is_err()
    );
    assert_eq!(
        store.effect_grant(&agent, EffectKind::Write).await.unwrap(),
        before
    );
    assert_eq!(
        serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap(),
        events
    );
    store
        .set_effect_grant(&agent, EffectKind::Write, None)
        .await
        .unwrap();
    assert_eq!(
        store
            .effect_grant(&agent, EffectKind::Write)
            .await
            .unwrap()
            .scope,
        None
    );
}
