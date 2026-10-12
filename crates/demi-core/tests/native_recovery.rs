use demi_core::{
    AgentState, Command, ContextRole, EffectClass, Invocation, InvocationIntent, InvocationState,
    ProposedToolCall, ProviderResponse, ProviderSelection, ProviderUsage, Resolution, Store, Work,
    native::NativeToolResult, provider::project, store::NativeDispatch,
};
use std::{path::Path, time::Duration};
use tokio::time::{sleep, timeout};

fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: "mock".into(),
        model: "fixture".into(),
    }
}
fn proposal(call_id: &str) -> ProviderResponse {
    ProviderResponse {
        text: "reading".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: call_id.into(),
            name: "read_file".into(),
            arguments_json: r#"{"path":"file.txt","max_bytes":1024}"#.into(),
        }],
    }
}
async fn root(store: &Store) -> String {
    let id = store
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
        .set_workspace_grant(&id, Some("opaque-scope"))
        .await
        .unwrap();
    store
        .execute(
            "task",
            Command::Send {
                target_id: id.clone(),
                source_id: None,
                text: "read this".into(),
            },
        )
        .await
        .unwrap();
    id
}
async fn propose(store: &Store, agent: &str, call_id: &str) -> (Work, String) {
    let (work, authority) = store.claim_authorized(agent).await.unwrap().unwrap();
    let id = format!("provider:{}", work.run_id);
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: id.clone(),
                run_id: work.run_id.clone(),
                agent_id: agent.into(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "1".into(),
                target: "mock".into(),
                scope: work.agent.root_id.clone(),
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
    assert!(
        store
            .finish_authorized_native_provider_invocation(
                &authority,
                &id,
                "reading",
                false,
                Some(proposal(call_id))
            )
            .await
            .unwrap()
    );
    let native_id = store.pending_native(&work.run_id).await.unwrap().unwrap();
    (work, native_id)
}
async fn native(store: &Store, agent: &str, id: &str) -> Invocation {
    store
        .invocations(agent, 0, 20)
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.intent.id == id)
        .unwrap()
}
async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(path).await {
                Ok(store) => return store,
                Err(_) => sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn intent_only_recovery_closes_without_dispatch_and_retry_is_explicit() {
    let store = Store::memory().await.unwrap();
    let root = root(&store).await;
    let (work, id) = propose(&store, &root, "read-1").await;
    assert_eq!(store.recover().await.unwrap(), 1);
    assert_eq!(
        native(&store, &root, &id).await.state,
        InvocationState::NotStarted
    );
    assert!(store.start_native(&id).await.unwrap().is_none());
    assert!(
        store
            .execute(
                "premature",
                Command::Retry {
                    target_id: root.clone()
                }
            )
            .await
            .is_err()
    );
    let closed = store
        .close_interrupted_native(&id, "operator inspected interrupted run")
        .await
        .unwrap();
    assert_eq!(closed.state, InvocationState::NotStarted);
    let detail = closed.native_call.unwrap();
    assert_eq!(
        (
            detail.call_id.as_str(),
            detail.status.as_str(),
            detail.error.as_deref()
        ),
        ("read-1", "error", Some("interrupted"))
    );
    assert_eq!(
        detail.recovery_evidence.as_deref(),
        Some("operator inspected interrupted run")
    );
    assert_eq!(closed.evidence, None); // not effect reconciliation
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert!(store.claim(&root).await.unwrap().is_none());
    assert!(store.pending_native(&work.run_id).await.unwrap().is_none());
    let messages = store.snapshot(&root).await.unwrap().messages;
    let last = &messages[messages.len() - 2..];
    assert_eq!(
        (last[0].role.as_str(), last[1].role.as_str()),
        ("assistant_calls", "tool_result")
    );
    let result: serde_json::Value = serde_json::from_str(&last[1].content).unwrap();
    assert_eq!(result["call_id"], "read-1");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(result["text"].as_str().unwrap()).unwrap(),
        serde_json::json!({"error":"interrupted"})
    );
    assert!(!last[1].content.contains("operator inspected"));
    assert!(
        store
            .search(&root, "interrupted", 10)
            .await
            .unwrap()
            .iter()
            .any(|hit| hit.message_id == last[1].id)
    );
    let request = project(&Work { messages, ..work }, selection()).unwrap();
    assert_eq!(
        request.context[request.context.len() - 2].role,
        ContextRole::AssistantCalls
    );
    assert_eq!(
        request.context.last().unwrap().role,
        ContextRole::ToolResult
    );
    store
        .execute(
            "retry",
            Command::Retry {
                target_id: root.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert_eq!(
        store
            .close_interrupted_native(&id, "operator inspected interrupted run")
            .await
            .unwrap()
            .native_call
            .unwrap()
            .error
            .as_deref(),
        Some("interrupted")
    );
}

#[tokio::test]
async fn started_recovery_keeps_ambiguity_and_closure_orders_queued_input_and_notices() {
    let store = Store::memory().await.unwrap();
    let root = root(&store).await;
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: root.clone(),
                name: "child".into(),
                prompt: "work".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let (work, id) = propose(&store, &root, "call:original").await;
    let dispatch = store.start_native(&id).await.unwrap().unwrap();
    assert_eq!(store.recover().await.unwrap(), 1);
    store
        .execute(
            "followup",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "owner followup".into(),
            },
        )
        .await
        .unwrap();
    let child_work = store.claim(&child).await.unwrap().unwrap();
    assert!(
        store
            .finish(&child_work, "child finished", false)
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .last()
            .unwrap()
            .role,
        "assistant_calls"
    );
    assert!(
        store
            .snapshot(&root)
            .await
            .unwrap()
            .mailbox
            .iter()
            .any(|mail| mail.source_id.as_deref() == Some(child.as_str()))
    );
    let closed = store
        .close_interrupted_native(&id, "operator saw dispatch ambiguity")
        .await
        .unwrap();
    assert_eq!(closed.state, InvocationState::Unknown);
    assert_eq!(closed.evidence, None);
    assert!(
        store
            .unresolved_invocations(0, 20)
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.intent.id == id)
    );
    let messages = store.snapshot(&root).await.unwrap().messages;
    let pair = messages
        .iter()
        .position(|m| m.role == "assistant_calls")
        .unwrap();
    let roles: Vec<_> = messages[pair..].iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["assistant_calls", "tool_result", "user", "user"]);
    assert_eq!(messages[pair + 2].content, "owner followup");
    assert!(messages[pair + 3].content.contains("child finished"));
    assert!(
        project(
            &Work {
                messages: messages.clone(),
                ..work
            },
            selection()
        )
        .is_ok()
    );
    let before = messages.clone();
    assert!(
        !store
            .finish_native(
                &dispatch,
                NativeToolResult::Output("sensitive late output".into())
            )
            .await
            .unwrap()
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().messages.len(),
        before.len()
    );
    assert_eq!(
        native(&store, &root, &id).await.state,
        InvocationState::Unknown
    );
    assert!(
        store
            .search(&root, "sensitive late output", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .execute("retry-readonly", Command::Retry { target_id: root })
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn cancellation_and_reconciliation_before_or_after_closure_do_not_rewrite_effect_outcome() {
    for started in [false, true] {
        for before in [false, true] {
            let store = Store::memory().await.unwrap();
            let root = root(&store).await;
            let (_work, id) = propose(&store, &root, "cancelled-call").await;
            let dispatch: Option<NativeDispatch> = if started {
                Some(store.start_native(&id).await.unwrap().unwrap())
            } else {
                None
            };
            store
                .execute(
                    "cancel",
                    Command::Cancel {
                        target_id: root.clone(),
                    },
                )
                .await
                .unwrap();
            let state = if started {
                InvocationState::Unknown
            } else {
                InvocationState::Cancelled
            };
            assert_eq!(native(&store, &root, &id).await.state, state);
            if before && started {
                store
                    .reconcile_invocation(&id, Resolution::Succeeded, "separate effect proof")
                    .await
                    .unwrap();
            }
            let closed = store
                .close_interrupted_native(&id, "owner closure note")
                .await
                .unwrap();
            assert_eq!(
                closed.state,
                if before && started {
                    InvocationState::Succeeded
                } else {
                    state
                }
            );
            assert_eq!(
                closed.evidence.as_deref(),
                if before && started {
                    Some("separate effect proof")
                } else {
                    None
                }
            );
            assert_eq!(
                closed.native_call.unwrap().recovery_evidence.as_deref(),
                Some("owner closure note")
            );
            if started && !before {
                let reconciled = store
                    .reconcile_invocation(&id, Resolution::Failed, "separate outcome proof")
                    .await
                    .unwrap();
                assert_eq!(reconciled.state, InvocationState::Failed);
                assert_eq!(
                    reconciled.native_call.unwrap().error.as_deref(),
                    Some("interrupted")
                );
            }
            if let Some(dispatch) = dispatch {
                assert!(
                    !store
                        .finish_native(&dispatch, NativeToolResult::Output("late".into()))
                        .await
                        .unwrap()
                );
            }
            assert_eq!(
                store.snapshot(&root).await.unwrap().agent.state,
                AgentState::Cancelled
            );
            assert!(store.claim(&root).await.unwrap().is_none());
        }
    }
}

#[tokio::test]
async fn rejects_active_wrong_completed_and_malformed_calls_without_changing_transcript() {
    let store = Store::memory().await.unwrap();
    let root = root(&store).await;
    let (work, id) = propose(&store, &root, "read-1").await;
    let baseline = store.snapshot(&root).await.unwrap().messages.len();
    for bad in ["", " ", "bad\0id", &"x".repeat(129)] {
        assert!(store.close_interrupted_native(bad, "note").await.is_err());
    }
    for bad in ["", " ", "note\0private", &"x".repeat(2049)] {
        assert!(store.close_interrupted_native(&id, bad).await.is_err());
    }
    assert!(
        store
            .close_interrupted_native(&format!("provider:{}", work.run_id), "note")
            .await
            .is_err()
    );
    assert!(
        store
            .close_interrupted_native("native:no-such-run", "note")
            .await
            .is_err()
    );
    assert!(store.close_interrupted_native(&id, "note").await.is_err());
    let dispatch = store.start_native(&id).await.unwrap().unwrap();
    assert!(store.close_interrupted_native(&id, "note").await.is_err());
    assert_eq!(
        store.snapshot(&root).await.unwrap().messages.len(),
        baseline
    );
    assert!(
        store
            .finish_native(&dispatch, NativeToolResult::Output("{}".into()))
            .await
            .unwrap()
    );
    assert!(store.close_interrupted_native(&id, "note").await.is_err());
    assert_eq!(
        native(&store, &root, &id).await.state,
        InvocationState::Succeeded
    );

    let (other_work, other_id) = propose(&store, &root, "read-2").await;
    assert!(store.interrupt(&other_work, "interrupted").await.unwrap());
    store
        .close_interrupted_native(&other_id, "first note")
        .await
        .unwrap();
    assert!(
        store
            .close_interrupted_native(&other_id, "different note")
            .await
            .is_err()
    );
    let messages = store.snapshot(&root).await.unwrap().messages;
    assert_eq!(
        messages.iter().filter(|m| m.role == "tool_result").count(),
        2
    );
    assert_eq!(
        native(&store, &root, &other_id)
            .await
            .native_call
            .unwrap()
            .recovery_evidence
            .as_deref(),
        Some("first note")
    );
}

#[tokio::test]
async fn closure_does_not_revise_the_child_task_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("child.sqlite");
    let store = Store::open(&path).await.unwrap();
    let parent = root(&store).await;
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: parent,
                name: "child".into(),
                prompt: "read".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&child, Some("child-scope"))
        .await
        .unwrap();
    let (work, id) = propose(&store, &child, "child-call").await;
    let dispatch = store.start_native(&id).await.unwrap().unwrap();
    assert!(store.interrupt(&work, "child interrupted").await.unwrap());
    store
        .close_interrupted_native(&id, "close child pair")
        .await
        .unwrap();
    assert!(
        !store
            .finish_native(&dispatch, NativeToolResult::Output("late".into()))
            .await
            .unwrap()
    );
    drop(store);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let actual = db
        .call(move |db| {
            db.query_row(
                "SELECT status,text,run_id FROM task_results WHERE agent_id=?1
            AND task_epoch=1 AND task_attempt=1",
                [&child],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
        })
        .await
        .unwrap();
    assert_eq!(
        (actual.0.as_str(), actual.1.as_str(), actual.2.as_str()),
        ("error", "", work.run_id.as_str())
    );
}

#[tokio::test]
async fn forged_persisted_identity_and_stale_task_are_rejected_without_pair() {
    for tamper in ["generation", "task_attempt", "proposal"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tampered.sqlite");
        let store = Store::open(&path).await.unwrap();
        let root = root(&store).await;
        let (work, id) = propose(&store, &root, "original-call").await;
        assert!(store.interrupt(&work, "fence").await.unwrap());
        drop(store);
        let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
        let run = work.run_id.clone();
        let changed_id = id.clone();
        let changed_proposal = serde_json::to_string(&proposal("forged-call")).unwrap();
        db.call(move |db| {
            match tamper {
                "generation" => db.execute(
                    "UPDATE invocations SET generation=generation+1 WHERE id=?1",
                    [&changed_id],
                )?,
                "task_attempt" => db.execute(
                    "UPDATE agents SET task_attempt=task_attempt+1 WHERE id=?1",
                    [&root],
                )?,
                "proposal" => db.execute(
                    "UPDATE provider_turns SET response=?2 WHERE invocation_id=?1",
                    tokio_rusqlite::rusqlite::params![format!("provider:{run}"), changed_proposal],
                )?,
                _ => unreachable!(),
            };
            Ok::<_, tokio_rusqlite::rusqlite::Error>(())
        })
        .await
        .unwrap();
        db.close().await.unwrap();
        let store = reopen(&path).await;
        assert!(
            store.close_interrupted_native(&id, "note").await.is_err(),
            "tamper={tamper}"
        );
        assert_eq!(
            native(&store, &work.agent.id, &id)
                .await
                .native_call
                .unwrap()
                .status,
            "pending"
        );
        assert!(
            store
                .snapshot(&work.agent.id)
                .await
                .unwrap()
                .messages
                .iter()
                .all(|m| m.role != "tool_result")
        );
    }
}

#[tokio::test]
async fn reopen_keeps_closed_pair_and_evidence_without_automatic_schedule() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("native.sqlite");
    let store = Store::open(&path).await.unwrap();
    let root = root(&store).await;
    let (work, id) = propose(&store, &root, "stable-call").await;
    let dispatch = store.start_native(&id).await.unwrap().unwrap();
    drop(store);
    let reopened = reopen(&path).await;
    assert_eq!(reopened.recover().await.unwrap(), 1);
    let closed = reopened
        .close_interrupted_native(&id, "checked after reopen")
        .await
        .unwrap();
    assert_eq!(closed.state, InvocationState::Unknown);
    assert_eq!(
        closed.native_call.unwrap().error.as_deref(),
        Some("interrupted")
    );
    assert!(
        !reopened
            .finish_native(&dispatch, NativeToolResult::Output("late".into()))
            .await
            .unwrap()
    );
    assert!(reopened.claim(&root).await.unwrap().is_none());
    assert!(
        reopened
            .pending_native(&work.run_id)
            .await
            .unwrap()
            .is_none()
    );
    drop(reopened);
    let reopened = reopen(&path).await;
    assert_eq!(reopened.recover().await.unwrap(), 0);
    assert_eq!(
        reopened
            .close_interrupted_native(&id, "checked after reopen")
            .await
            .unwrap()
            .native_call
            .unwrap()
            .recovery_evidence
            .as_deref(),
        Some("checked after reopen")
    );
    assert_eq!(
        reopened
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.role == "tool_result")
            .count(),
        1
    );
    assert_eq!(
        reopened.snapshot(&root).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
}
