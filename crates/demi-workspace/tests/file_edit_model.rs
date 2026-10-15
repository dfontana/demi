#![cfg(target_os = "linux")]
use demi_core::{
    AgentState, Command, EffectClass, EffectKind, InvocationIntent, InvocationState,
    ProposedToolCall, ProviderResponse, ProviderSelection, ProviderUsage, RunAuthority, Store,
};
use demi_workspace::{file_edit::model, registration};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::{sleep, timeout};

const PROVIDER_ID: &str = "independent provider id";
const APPROVAL_ID: &str = "independent approval id";
const CALL_ID: &str = "independent call id 🍰";

async fn fixture() -> (
    tempfile::TempDir,
    PathBuf,
    Store,
    String,
    String,
    RunAuthority,
) {
    fixture_with_history(0).await
}

async fn fixture_with_history(
    history: usize,
) -> (
    tempfile::TempDir,
    PathBuf,
    Store,
    String,
    String,
    RunAuthority,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), "before").unwrap();
    let store = Store::open(&dir.path().join("store.db")).await.unwrap();
    let scope = registration::register(&store, &root, vec![])
        .await
        .unwrap()
        .scope;
    let agent = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "send",
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    store
        .set_effect_grant(&agent, EffectKind::Write, Some(&scope))
        .await
        .unwrap();
    let (work, auth) = store.claim_authorized(&agent).await.unwrap().unwrap();
    for index in 0..history {
        let id = format!("prior observation {index}");
        store
            .prepare_invocation(InvocationIntent {
                id: id.clone(),
                run_id: work.run_id.clone(),
                agent_id: agent.clone(),
                generation: work.generation,
                class: EffectClass::ReadOnly,
                version: "fixture-v1".into(),
                target: "fixture".into(),
                scope: "fixture".into(),
                policy: "fixture".into(),
                operation_fingerprint: id.clone(),
                recipient_key: None,
                retry_of: None,
            })
            .await
            .unwrap();
        assert!(store.start_invocation(&id).await.unwrap());
        assert!(store.complete_invocation(&id).await.unwrap());
    }
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: PROVIDER_ID.into(),
                run_id: work.run_id,
                agent_id: agent.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "provider-v1".into(),
                target: "model".into(),
                scope: "provider".into(),
                policy: "selected".into(),
                operation_fingerprint: PROVIDER_ID.into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "test".into(),
                model: "fixture".into(),
            }),
        )
        .await
        .unwrap();
    assert!(store.start_invocation(PROVIDER_ID).await.unwrap());
    (dir, root, store, scope, agent, auth)
}
fn response(arguments_json: &str) -> ProviderResponse {
    ProviderResponse {
        text: "proposal".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: CALL_ID.into(),
            name: "replace_existing_file".into(),
            arguments_json: arguments_json.into(),
        }],
    }
}
fn good() -> ProviderResponse {
    response(r#"{"path":"file","replacement":"after"}"#)
}
async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Err(e) if e.to_string().contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                other => return other.unwrap(),
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn independent_ids_exact_mapping_survives_reopen_without_decision_or_write() {
    let (dir, root, store, scope, agent, auth) = fixture().await;
    let mapped = model::preflight_proposal(&store, &scope, APPROVAL_ID, &good())
        .await
        .unwrap();
    assert_eq!(mapped.invocation_id, APPROVAL_ID);
    assert_eq!(mapped.target, "file");
    assert_eq!(mapped.scope, scope);
    let parked = model::park_proposal(&store, &auth, PROVIDER_ID, good(), &scope, APPROVAL_ID)
        .await
        .unwrap();
    assert_eq!(parked.approval.request, mapped);
    assert_eq!(parked.call_id, CALL_ID);
    assert_eq!(parked.provider_invocation_id, PROVIDER_ID);
    assert_eq!(parked.approval.decision, None);
    assert_eq!(parked.approval.invocation_state, InvocationState::Intent);
    let review = model::revalidate_parked(&store, APPROVAL_ID).await.unwrap();
    assert_eq!(review.before, b"before");
    assert_eq!(review.replacement, b"after");
    assert!(review.diff.contains("-\"before\""));
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    assert_eq!(
        store.snapshot(&agent).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert_eq!(
        store
            .parked_approval(APPROVAL_ID)
            .await
            .unwrap()
            .approval
            .decision,
        None
    );
    drop(auth);
    drop(store);
    let store = reopen(&dir.path().join("store.db")).await;
    store.recover().await.unwrap();
    assert_eq!(
        model::revalidate_parked(&store, APPROVAL_ID).await.unwrap(),
        review
    );
    assert_eq!(
        store.snapshot(&agent).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
}

#[tokio::test]
async fn paged_history_repeat_park_and_private_review_remain_inert() {
    let (_dir, root, store, scope, agent, auth) = fixture_with_history(101).await;
    fs::write(root.join("file"), "owneronlybeforetoken").unwrap();
    let first = model::park_proposal(&store, &auth, PROVIDER_ID, good(), &scope, APPROVAL_ID)
        .await
        .unwrap();
    let repeat = model::park_proposal(&store, &auth, PROVIDER_ID, good(), &scope, APPROVAL_ID)
        .await
        .unwrap();
    assert_eq!(first, repeat);
    let view = model::revalidate_parked(&store, APPROVAL_ID).await.unwrap();
    assert_eq!(view.before, b"owneronlybeforetoken");
    assert_eq!(view.replacement, b"after");
    let snapshot = store.snapshot(&agent).await.unwrap();
    assert_eq!(snapshot.agent.state, AgentState::WaitingApproval);
    let proposal = snapshot
        .messages
        .iter()
        .find(|m| m.role == "assistant_calls")
        .unwrap();
    assert_eq!(
        serde_json::from_str::<ProviderResponse>(&proposal.content).unwrap(),
        good()
    );
    assert!(
        !serde_json::to_string(&snapshot)
            .unwrap()
            .contains("owneronlybeforetoken")
    );
    assert!(
        !serde_json::to_string(&store.events(0, 1000).await.unwrap())
            .unwrap()
            .contains("owneronlybeforetoken")
    );
    assert!(
        store
            .search(&agent, "owneronlybeforetoken", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        model::park_proposal(
            &store,
            &auth,
            PROVIDER_ID,
            response(r#"{"path":"file","replacement":"changed"}"#),
            &scope,
            APPROVAL_ID,
        )
        .await
        .is_err()
    );
    assert_eq!(store.parked_approval(APPROVAL_ID).await.unwrap(), first);
    assert_eq!(
        fs::read(root.join("file")).unwrap(),
        b"owneronlybeforetoken"
    );
}

#[tokio::test]
async fn model_string_bytes_and_argument_bounds_are_not_character_counts() {
    let (_dir, _root, store, scope, _agent, _auth) = fixture().await;
    let proposal = |replacement: &str| {
        response(
            &serde_json::json!({
                "path": "file", "replacement": replacement,
            })
            .to_string(),
        )
    };
    let accepted = "é".repeat(256); // 512 UTF-8 bytes
    let request = model::preflight_proposal(&store, &scope, APPROVAL_ID, &proposal(&accepted))
        .await
        .unwrap();
    assert_eq!(
        demi_workspace::file_edit::inspect(&request)
            .unwrap()
            .replacement,
        accepted.as_bytes()
    );
    assert!(
        model::preflight_proposal(&store, &scope, APPROVAL_ID, &proposal(&"é".repeat(257)))
            .await
            .is_err()
    );
    let mut exact = good();
    let args = &mut exact.tool_calls[0].arguments_json;
    args.push_str(&" ".repeat(2048 - args.len()));
    assert!(
        model::preflight_proposal(&store, &scope, APPROVAL_ID, &exact)
            .await
            .is_ok()
    );
    exact.tool_calls[0].arguments_json.push(' ');
    assert!(
        model::preflight_proposal(&store, &scope, APPROVAL_ID, &exact)
            .await
            .is_err()
    );
    let escaped = response(r#"{ "replacement":"caf\u00e9\n\u0000", "path":"f\u0069le" }"#);
    let request = model::preflight_proposal(&store, &scope, APPROVAL_ID, &escaped)
        .await
        .unwrap();
    assert_eq!(
        demi_workspace::file_edit::inspect(&request)
            .unwrap()
            .replacement,
        "café\n\0".as_bytes()
    );
}

#[tokio::test]
async fn malformed_schema_and_multiple_or_unsupported_calls_fail_before_parking() {
    let (_dir, root, store, scope, _agent, auth) = fixture().await;
    for json in [
        r#"{"path":"file","replacement":"after","scope":"other"}"#,
        r#"{"path":"file","path":"else","replacement":"after"}"#,
        r#"{"path":"file","\u0070ath":"else","replacement":"after"}"#,
        r#"{"path":"file","replacement":"after","replacement":"else"}"#,
        r#"{"path":"file","replacement":"after","\u0072eplacement":"else"}"#,
        r#"{"path":"file","replacement":"after","before":"forged"}"#,
        r#"{"path":"file","replacement":"after","invocation_id":"forged"}"#,
        r#"{"path":"file","replacement":"after","approved":true}"#,
        r#"{"path":"../file","replacement":"after"}"#,
        r#"{"path":"/file","replacement":"after"}"#,
        r#"{"path":"file","replacement":"before"}"#,
        r#"{"path":1,"replacement":"after"}"#,
        r#"{"path":"file","replacement":null}"#,
        r#"{"path":"file"}"#,
        r#"["file","after"]"#,
        r#"{"path":"file","replacement":"after"} garbage"#,
        "{",
        "",
        r#"{"path":"file","replacement":""}"#,
    ] {
        assert!(
            model::preflight_proposal(&store, &scope, APPROVAL_ID, &response(json))
                .await
                .is_err(),
            "preflight accepted {json}"
        );
        assert!(
            model::park_proposal(
                &store,
                &auth,
                PROVIDER_ID,
                response(json),
                &scope,
                APPROVAL_ID
            )
            .await
            .is_err(),
            "accepted {json}"
        );
    }
    let mut too_large = good();
    too_large.tool_calls[0].arguments_json = format!("{}{}", " ".repeat(2048), "{}");
    assert!(
        model::preflight_proposal(&store, &scope, APPROVAL_ID, &too_large)
            .await
            .is_err()
    );
    let mut wrong = good();
    wrong.tool_calls[0].name = "read_file".into();
    assert!(
        model::park_proposal(&store, &auth, PROVIDER_ID, wrong, &scope, APPROVAL_ID)
            .await
            .is_err()
    );
    let mut multiple = good();
    multiple.tool_calls.push(multiple.tool_calls[0].clone());
    assert!(
        model::park_proposal(&store, &auth, PROVIDER_ID, multiple, &scope, APPROVAL_ID)
            .await
            .is_err()
    );
    assert!(
        model::park_proposal(
            &store,
            &auth,
            PROVIDER_ID,
            good(),
            "wrong scope",
            APPROVAL_ID
        )
        .await
        .is_err()
    );
    assert!(store.parked_approval(APPROVAL_ID).await.is_err());
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    assert!(store.approval(APPROVAL_ID).await.is_err());
}

#[tokio::test]
async fn raw_store_bypass_cannot_bind_a_different_model_proposal_to_owner_request() {
    for mismatch in ["path", "replacement", "operation"] {
        let (_dir, root, store, scope, _agent, auth) = fixture().await;
        let mut request = model::preflight_proposal(&store, &scope, APPROVAL_ID, &good())
            .await
            .unwrap();
        let mut proposed = good();
        match mismatch {
            "path" => {
                proposed.tool_calls[0].arguments_json =
                    r#"{"path":"other","replacement":"after"}"#.into()
            }
            "replacement" => {
                proposed.tool_calls[0].arguments_json =
                    r#"{"path":"file","replacement":"different"}"#.into()
            }
            _ => {
                request.operation = "other_operation".into();
                proposed.tool_calls[0].name = "other_operation".into();
            }
        }
        store
            .park_approval_proposal(&auth, PROVIDER_ID, proposed, request)
            .await
            .unwrap();
        assert!(
            model::revalidate_parked(&store, APPROVAL_ID).await.is_err(),
            "{mismatch}"
        );
        assert_eq!(
            store
                .parked_approval(APPROVAL_ID)
                .await
                .unwrap()
                .approval
                .decision,
            None
        );
        assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    }
}

#[tokio::test]
async fn changed_file_policy_and_root_fail_fresh_inspection_without_dispatch() {
    for scenario in ["content", "policy", "root", "inode"] {
        let (dir, root, store, scope, _agent, auth) = fixture().await;
        model::park_proposal(&store, &auth, PROVIDER_ID, good(), &scope, APPROVAL_ID)
            .await
            .unwrap();
        match scenario {
            "content" => fs::write(root.join("file"), "changed").unwrap(),
            "policy" => fs::write(root.join(".gitignore"), "file\n").unwrap(),
            "root" => {
                fs::rename(&root, dir.path().join("old-root")).unwrap();
                fs::create_dir(&root).unwrap();
                fs::write(root.join("file"), "before").unwrap();
            }
            _ => {
                fs::rename(root.join("file"), root.join("old")).unwrap();
                fs::write(root.join("file"), "before").unwrap();
            }
        }
        assert!(
            model::revalidate_parked(&store, APPROVAL_ID).await.is_err(),
            "{scenario}"
        );
        assert_eq!(store.approval(APPROVAL_ID).await.unwrap().decision, None);
        assert_eq!(
            store.approval(APPROVAL_ID).await.unwrap().invocation_state,
            InvocationState::Intent
        );
    }
}

#[tokio::test]
async fn host_grant_run_fences_are_separate_from_observation() {
    for scenario in ["read_only", "regrant", "cancel", "deny"] {
        let (_dir, root, store, scope, agent, auth) = fixture().await;
        if scenario == "read_only" {
            store
                .set_workspace_grant(&agent, Some(&scope))
                .await
                .unwrap();
            store
                .set_effect_grant(&agent, EffectKind::Write, None)
                .await
                .unwrap();
            assert!(
                model::park_proposal(&store, &auth, PROVIDER_ID, good(), &scope, APPROVAL_ID)
                    .await
                    .is_err()
            );
            assert!(store.parked_approval(APPROVAL_ID).await.is_err());
            continue;
        }
        model::park_proposal(&store, &auth, PROVIDER_ID, good(), &scope, APPROVAL_ID)
            .await
            .unwrap();
        match scenario {
            "regrant" => store
                .set_effect_grant(&agent, EffectKind::Write, Some(&scope))
                .await
                .unwrap(),
            "cancel" => {
                store
                    .execute("cancel", Command::Cancel { target_id: agent })
                    .await
                    .unwrap();
            }
            _ => {
                store.deny_parked_approval(APPROVAL_ID).await.unwrap();
            }
        }
        // Unchanged filesystem can still be observed; this is not authority.
        assert!(model::revalidate_parked(&store, APPROVAL_ID).await.is_ok());
        let request = store.approval(APPROVAL_ID).await.unwrap().request;
        assert!(store.approve_parked_approval(&request).await.is_err());
        assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    }
}
