//! Public API fixtures: no file writer, process, credential or network access.
use demi_core::{
    AgentState, ApprovalDecision, ApprovalRequest, Command, EffectClass, EffectKind,
    InvocationIntent, InvocationState, ProposedToolCall, ProviderResponse, ProviderSelection,
    ProviderUsage, Resolution, Store,
};
use std::path::Path;
use tokio::time::{Duration, sleep, timeout};

async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Ok(s) => return s,
                Err(e) if format!("{e:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                Err(e) => panic!("reopen: {e:#}"),
            }
        }
    })
    .await
    .unwrap()
}
async fn root(s: &Store, name: &str) -> String {
    let id = s
        .execute(
            &format!("create-{name}"),
            Command::CreateRoot { name: name.into() },
        )
        .await
        .unwrap()
        .agent_id;
    s.execute(
        &format!("send-{name}"),
        Command::Send {
            target_id: id.clone(),
            source_id: None,
            text: "begin".into(),
        },
    )
    .await
    .unwrap();
    id
}
fn req(id: &str) -> ApprovalRequest {
    ApprovalRequest {
        invocation_id: id.into(),
        kind: EffectKind::Write,
        operation: "replace_file".into(),
        target: "file".into(),
        parameters: b"private-review-before-and-after".to_vec(),
        version: "v1".into(),
        scope: "scope".into(),
    }
}
fn proposal(call: &str) -> ProviderResponse {
    ProviderResponse {
        text: "review".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: call.into(),
            name: "replace_file".into(),
            arguments_json: r#"{"path":"file"}"#.into(),
        }],
    }
}
async fn park(
    s: &Store,
    agent: &str,
    provider_id: &str,
    request: &ApprovalRequest,
    call: &str,
) -> (demi_core::Work, demi_core::RunAuthority) {
    s.set_effect_grant(agent, EffectKind::Write, Some("scope"))
        .await
        .unwrap();
    let (work, auth) = s.claim_authorized(agent).await.unwrap().unwrap();
    s.prepare_provider_invocation(
        InvocationIntent {
            id: provider_id.into(),
            run_id: work.run_id.clone(),
            agent_id: agent.into(),
            generation: work.generation,
            class: EffectClass::ProviderBillable,
            version: "provider-v1".into(),
            target: "model".into(),
            scope: "provider".into(),
            policy: "selected".into(),
            operation_fingerprint: provider_id.into(),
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
    assert!(s.start_invocation(provider_id).await.unwrap());
    s.park_approval_proposal(&auth, provider_id, proposal(call), request.clone())
        .await
        .unwrap();
    (work, auth)
}
async fn ledger_state(s: &Store, agent: &str, effect: &str) -> InvocationState {
    s.invocations(agent, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.intent.id == effect)
        .unwrap()
        .state
}

async fn child(s: &Store, parent: &str, name: &str) -> String {
    s.execute(
        &format!("spawn-{name}"),
        Command::Spawn {
            parent_id: parent.into(),
            name: name.into(),
            prompt: "work".into(),
        },
    )
    .await
    .unwrap()
    .agent_id
}

#[tokio::test]
async fn resumed_child_uses_same_global_and_parent_admission_as_claim() {
    for global_limit in [false, true] {
        let s = Store::memory().await.unwrap();
        let parent = root(&s, "parent").await;
        s.set_root_policy(
            &parent,
            demi_core::RootPolicy {
                max_agents: 64,
                max_depth: 4,
                max_pending_mail: 128,
                max_children: 8,
                max_child_turns: if global_limit { 1 } else { 4 },
                max_parent_turns: if global_limit { 2 } else { 1 },
                max_tool_rounds: 8,
            },
        )
        .await
        .unwrap();
        let id = child(&s, &parent, "parked").await;
        let r = req("child-effect");
        park(&s, &id, "child-provider", &r, "child-call").await;
        s.approve_parked_approval(&r).await.unwrap();
        let busy_parent = if global_limit {
            root(&s, "other").await
        } else {
            parent.clone()
        };
        let busy = child(&s, &busy_parent, "busy").await;
        let busy_work = s.claim(&busy).await.unwrap().unwrap();
        assert!(s.start_parked_effect(&r).await.unwrap().is_none());
        assert_eq!(
            ledger_state(&s, &id, &r.invocation_id).await,
            InvocationState::Intent
        );
        assert!(s.finish(&busy_work, "done", false).await.unwrap());
        let dispatch = s.start_parked_effect(&r).await.unwrap().unwrap();
        let waiting = child(&s, &busy_parent, "waiting").await;
        assert!(s.claim(&waiting).await.unwrap().is_none());
        // Roots have their own slot even when a child effect has resumed.
        let parent_work = s.claim(&parent).await.unwrap().unwrap();
        assert!(s.complete_parked_effect(&dispatch).await.unwrap());
        assert!(s.claim(&waiting).await.unwrap().is_some());
        assert!(s.finish(&parent_work, "done", false).await.unwrap());
    }
}

#[tokio::test]
async fn approved_wait_is_not_dispatched_by_runtime_start_or_shutdown() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "parked").await;
    let r = req("approved-wait");
    park(&s, &id, "provider-wait", &r, "call-wait").await;
    let approved = s.approve_parked_approval(&r).await.unwrap();
    let peer = root(&s, "peer").await;
    let runtime = demi_core::Runtime::start(
        s.clone(),
        std::sync::Arc::new(demi_core::ScriptedProvider::new(Duration::from_millis(1))),
        demi_core::RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(1),
        },
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(5), async {
        while s.snapshot(&peer).await.unwrap().agent.state != AgentState::Idle {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    runtime.shutdown().await.unwrap();
    assert_eq!(s.parked_approval(&r.invocation_id).await.unwrap(), approved);
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert!(s.claim(&id).await.unwrap().is_none());
    assert_eq!(s.invocations(&id, 0, 100).await.unwrap().len(), 2);
}

#[tokio::test]
async fn reconciliation_before_closure_never_publishes_success_or_replays() {
    for resolution in [
        Resolution::Succeeded,
        Resolution::Failed,
        Resolution::NotStarted,
    ] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "one").await;
        let r = req("resolved-effect");
        park(&s, &id, "provider-resolve", &r, "call-resolve").await;
        s.approve_parked_approval(&r).await.unwrap();
        let dispatch = s.start_parked_effect(&r).await.unwrap().unwrap();
        assert!(s.fail_parked_effect(&dispatch).await.unwrap());
        s.reconcile_invocation(&r.invocation_id, resolution, "owner observation")
            .await
            .unwrap();
        assert!(
            s.execute(
                "retry-too-soon",
                Command::Retry {
                    target_id: id.clone()
                }
            )
            .await
            .is_err()
        );
        let closed = s
            .close_interrupted_approval(&r.invocation_id, "private closure note")
            .await
            .unwrap();
        assert_eq!(closed.result.as_deref(), Some(r#"{"error":"interrupted"}"#));
        assert!(!s.complete_parked_effect(&dispatch).await.unwrap());
        assert!(!s.fail_parked_effect(&dispatch).await.unwrap());
        assert_eq!(s.parked_approval(&r.invocation_id).await.unwrap(), closed);
        s.execute(
            "retry-explicit",
            Command::Retry {
                target_id: id.clone(),
            },
        )
        .await
        .unwrap();
        assert!(s.claim(&id).await.unwrap().is_some());
        assert!(!matches!(s.start_parked_effect(&r).await, Ok(Some(_))));
        assert_eq!(
            s.close_interrupted_approval(&r.invocation_id, "private closure note")
                .await
                .unwrap(),
            closed
        );
        assert!(
            s.search(&id, "private closure note", 10)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn restart_approve_wait_then_single_winner_and_exact_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wait.db");
    let s = Store::open(&path).await.unwrap();
    let id = root(&s, "one").await;
    let r = req("unrelated-effect-ID");
    park(&s, &id, "provider/independent", &r, "other::call").await;
    drop(s);
    let s = reopen(&path).await;
    assert_eq!(s.recover().await.unwrap(), 0);
    let mut changed = r.clone();
    changed.parameters.push(b'!');
    assert!(s.approve_parked_approval(&changed).await.is_err());
    assert!(s.start_parked_effect(&r).await.is_err());
    assert_eq!(
        s.approve_parked_approval(&r)
            .await
            .unwrap()
            .approval
            .decision,
        Some(ApprovalDecision::Approved)
    );
    assert!(s.deny_parked_approval(&r.invocation_id).await.is_err());
    assert_eq!(
        s.approve_parked_approval(&r)
            .await
            .unwrap()
            .approval
            .decision,
        Some(ApprovalDecision::Approved)
    );
    drop(s);
    let s = reopen(&path).await;
    assert_eq!(s.recover().await.unwrap(), 0);
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert!(s.start_parked_effect(&changed).await.is_err());
    s.execute(
        "queued",
        Command::Steer {
            target_id: id.clone(),
            text: "owner after".into(),
        },
    )
    .await
    .unwrap();
    let child = s
        .execute(
            "spawn",
            Command::Spawn {
                parent_id: id.clone(),
                name: "child".into(),
                prompt: "work".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let work = s.claim(&child).await.unwrap().unwrap();
    assert!(s.finish(&work, "done", false).await.unwrap());
    assert_eq!(s.snapshot(&id).await.unwrap().messages.len(), 2);
    let dispatch = s.start_parked_effect(&r).await.unwrap().unwrap();
    assert_eq!(dispatch.request(), &r);
    assert!(s.parked_dispatch_live(&dispatch).await.unwrap());
    assert!(s.start_parked_effect(&r).await.unwrap().is_none());
    assert!(s.start_invocation(&r.invocation_id).await.is_err());
    assert!(s.complete_invocation(&r.invocation_id).await.is_err());
    assert!(s.fail_invocation(&r.invocation_id, "bypass").await.is_err());
    assert!(s.approve_parked_approval(&r).await.is_err());
    assert!(s.complete_parked_effect(&dispatch).await.unwrap());
    assert!(!s.complete_parked_effect(&dispatch).await.unwrap());
    assert!(!s.fail_parked_effect(&dispatch).await.unwrap());
    assert!(s.start_parked_effect(&r).await.unwrap().is_none());
    assert!(!s.parked_dispatch_live(&dispatch).await.unwrap());
    assert_eq!(
        ledger_state(&s, &id, &r.invocation_id).await,
        InvocationState::Succeeded
    );
    let snap = s.snapshot(&id).await.unwrap();
    assert_eq!(snap.agent.state, AgentState::Ready);
    assert_eq!(
        snap.messages
            .iter()
            .map(|v| v.role.as_str())
            .collect::<Vec<_>>(),
        ["user", "assistant_calls", "tool_result", "user", "user"]
    );
    let pair: serde_json::Value = serde_json::from_str(&snap.messages[2].content).unwrap();
    assert_eq!(pair["call_id"], "other::call");
    assert_eq!(pair["text"], r#"{"ok":true}"#);
    assert!(!format!("{snap:?}").contains("private-review-before-and-after"));
    assert!(
        s.search(&id, "private-review-before-and-after", 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !format!("{:?}", s.events(0, 100).await.unwrap())
            .contains("private-review-before-and-after")
    );
    drop(dispatch);
    drop(s);
    let s = reopen(&path).await;
    assert_eq!(s.recover().await.unwrap(), 0);
    assert!(s.start_parked_effect(&r).await.unwrap().is_none());
    assert_eq!(
        s.parked_approval(&r.invocation_id)
            .await
            .unwrap()
            .result
            .as_deref(),
        Some(r#"{"ok":true}"#)
    );
    let follow_up = s.claim(&id).await.unwrap().unwrap(); // provider turn, not effect replay
    let projection = demi_core::provider::project(
        &follow_up,
        ProviderSelection {
            provider: "test".into(),
            model: "fixture".into(),
        },
    )
    .unwrap();
    assert!(demi_core::provider::valid_context(&projection.context));
    assert!(
        !serde_json::to_string(&projection)
            .unwrap()
            .contains("private-review-before-and-after")
    );
    let pair = projection
        .context
        .iter()
        .find(|m| m.role == demi_core::ContextRole::ToolResult)
        .unwrap();
    let result: demi_core::ToolResult = serde_json::from_str(&pair.text).unwrap();
    assert_eq!(result.call_id, "other::call");
    assert_eq!(result.text, r#"{"ok":true}"#);
}

#[tokio::test]
async fn concurrent_dispatch_root_slot_and_cross_store_receipt() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "one").await;
    let r = req("park-1");
    park(&s, &id, "provider-1", &r, "call-A").await;
    s.approve_parked_approval(&r).await.unwrap();
    let busy = root(&s, "other").await;
    let work = s.claim(&busy).await.unwrap().unwrap();
    assert!(s.start_parked_effect(&r).await.unwrap().is_none());
    assert_eq!(
        ledger_state(&s, &id, &r.invocation_id).await,
        InvocationState::Intent
    );
    assert!(s.finish(&work, "done", false).await.unwrap());
    let (a, b) = tokio::join!(s.start_parked_effect(&r), s.start_parked_effect(&r));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert!(a.is_some() ^ b.is_some());
    let dispatch = a.or(b).unwrap();
    let other = Store::memory().await.unwrap();
    assert!(other.parked_dispatch_live(&dispatch).await.is_err());
    assert!(other.complete_parked_effect(&dispatch).await.is_err());
    assert!(other.fail_parked_effect(&dispatch).await.is_err());
    assert!(s.complete_parked_effect(&dispatch).await.unwrap());
}

#[tokio::test]
async fn reject_mutated_and_malformed_requests_and_conflicting_decisions() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "one").await;
    let r = req("approval-not-call-or-provider");
    let (work, auth) = park(&s, &id, "provider-independent", &r, "call-independent").await;
    for changed in [
        ApprovalRequest {
            invocation_id: "call-independent".into(),
            ..r.clone()
        },
        ApprovalRequest {
            kind: EffectKind::Process,
            ..r.clone()
        },
        ApprovalRequest {
            scope: "other".into(),
            ..r.clone()
        },
        ApprovalRequest {
            operation: "other".into(),
            ..r.clone()
        },
        ApprovalRequest {
            target: "other".into(),
            ..r.clone()
        },
        ApprovalRequest {
            version: "other".into(),
            ..r.clone()
        },
        ApprovalRequest {
            parameters: b"changed".to_vec(),
            ..r.clone()
        },
        ApprovalRequest {
            parameters: vec![],
            ..r.clone()
        },
    ] {
        assert!(s.approve_parked_approval(&changed).await.is_err());
        assert!(s.start_parked_effect(&changed).await.is_err());
    }
    assert_eq!(
        ledger_state(&s, &id, &r.invocation_id).await,
        InvocationState::Intent
    );
    assert!(s.start_parked_effect(&r).await.is_err());
    s.approve_parked_approval(&r).await.unwrap();
    assert!(s.deny_parked_approval(&r.invocation_id).await.is_err());
    assert_eq!(
        ledger_state(&s, &id, &r.invocation_id).await,
        InvocationState::Intent
    );
    let dispatch = s.start_parked_effect(&r).await.unwrap().unwrap();
    assert!(s.approve_parked_approval(&r).await.is_err()); // already started, never a fresh consent
    // The original host authority is still held by a public API caller. It must
    // not create a second effect that would be stranded when this pair completes.
    assert!(
        s.prepare_approval(&auth, req("second-effect"))
            .await
            .is_err()
    );
    assert!(
        s.prepare_provider_invocation(
            InvocationIntent {
                id: "second-provider".into(),
                run_id: work.run_id.clone(),
                agent_id: id.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "v1".into(),
                target: "model".into(),
                scope: "provider".into(),
                policy: "selected".into(),
                operation_fingerprint: "another".into(),
                recipient_key: None,
                retry_of: None,
            },
            None
        )
        .await
        .is_err()
    );
    assert!(s.finish(&work, "bypass", false).await.is_err());
    assert!(s.complete_parked_effect(&dispatch).await.unwrap());
    assert!(s.deny_parked_approval(&r.invocation_id).await.is_err());
    assert!(
        s.close_interrupted_approval(&r.invocation_id, "not interrupted")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn restart_after_start_is_unknown_never_dispatched_twice() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("started.db");
    let s = Store::open(&path).await.unwrap();
    let id = root(&s, "one").await;
    let r = req("park-start");
    park(&s, &id, "provider-unique", &r, "call-unique").await;
    s.approve_parked_approval(&r).await.unwrap();
    let receipt = s.start_parked_effect(&r).await.unwrap().unwrap();
    drop(receipt);
    drop(s);
    let s = reopen(&path).await;
    assert_eq!(s.recover().await.unwrap(), 1);
    assert_eq!(
        ledger_state(&s, &id, &r.invocation_id).await,
        InvocationState::Unknown
    );
    assert!(s.start_parked_effect(&r).await.unwrap().is_none());
    assert!(s.approve_parked_approval(&r).await.is_err());
    assert!(
        s.execute(
            "retry-early",
            Command::Retry {
                target_id: id.clone()
            }
        )
        .await
        .is_err()
    );
    let closed = s
        .close_interrupted_approval(&r.invocation_id, "owner inspected")
        .await
        .unwrap();
    assert_eq!(closed.result.as_deref(), Some(r#"{"error":"interrupted"}"#));
    assert_eq!(
        s.close_interrupted_approval(&r.invocation_id, "owner inspected")
            .await
            .unwrap(),
        closed
    );
    assert!(
        s.close_interrupted_approval(&r.invocation_id, "different")
            .await
            .is_err()
    );
    assert!(
        s.execute(
            "retry-unknown",
            Command::Retry {
                target_id: id.clone()
            }
        )
        .await
        .is_err()
    );
    s.reconcile_invocation(&r.invocation_id, Resolution::Failed, "owner checked")
        .await
        .unwrap();
    s.execute(
        "retry-explicit",
        Command::Retry {
            target_id: id.clone(),
        },
    )
    .await
    .unwrap();
    assert!(s.claim(&id).await.unwrap().is_some());
    assert_eq!(
        s.parked_approval(&r.invocation_id)
            .await
            .unwrap()
            .result
            .as_deref(),
        Some(r#"{"error":"interrupted"}"#)
    );
}

#[tokio::test]
async fn cancellation_and_regrant_fence_before_and_after_dispatch() {
    for cancel in [false, true] {
        for started in [false, true] {
            let s = Store::memory().await.unwrap();
            let id = root(&s, "one").await;
            let r = req("park-fence");
            park(&s, &id, "provider-fence", &r, "call-fence").await;
            s.approve_parked_approval(&r).await.unwrap();
            let dispatch = if started {
                Some(s.start_parked_effect(&r).await.unwrap().unwrap())
            } else {
                None
            };
            if cancel {
                s.execute(
                    "cancel",
                    Command::Cancel {
                        target_id: id.clone(),
                    },
                )
                .await
                .unwrap();
            } else {
                s.set_effect_grant(&id, EffectKind::Write, Some("scope"))
                    .await
                    .unwrap();
            }
            if started {
                assert!(s.start_parked_effect(&r).await.unwrap().is_none());
            } else {
                assert!(s.start_parked_effect(&r).await.is_err());
            }
            assert!(s.approve_parked_approval(&r).await.is_err());
            assert_eq!(
                ledger_state(&s, &id, &r.invocation_id).await,
                if started {
                    InvocationState::Unknown
                } else if cancel {
                    InvocationState::Cancelled
                } else {
                    InvocationState::NotStarted
                }
            );
            if let Some(dispatch) = dispatch {
                assert!(!s.parked_dispatch_live(&dispatch).await.unwrap());
                assert!(!s.fail_parked_effect(&dispatch).await.unwrap());
                assert!(!s.complete_parked_effect(&dispatch).await.unwrap());
                assert_eq!(
                    ledger_state(&s, &id, &r.invocation_id).await,
                    InvocationState::Unknown
                );
            }
            s.close_interrupted_approval(&r.invocation_id, "fenced")
                .await
                .unwrap();
            assert!(s.search(&id, "fenced", 10).await.unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn revocation_and_regrant_never_revive_a_parked_decision_or_dispatch() {
    for approved in [false, true] {
        for started in [false, true] {
            if started && !approved {
                continue;
            }
            let s = Store::memory().await.unwrap();
            let id = root(&s, "one").await;
            let r = req("effect-not-a-call-prefix");
            park(&s, &id, "provider-independent", &r, "other-call").await;
            if approved {
                s.approve_parked_approval(&r).await.unwrap();
            }
            let dispatch = if started {
                s.start_parked_effect(&r).await.unwrap()
            } else {
                None
            };
            s.set_effect_grant(&id, EffectKind::Write, None)
                .await
                .unwrap();
            s.set_effect_grant(&id, EffectKind::Write, Some("scope"))
                .await
                .unwrap();
            assert!(s.approve_parked_approval(&r).await.is_err());
            if started {
                assert!(s.start_parked_effect(&r).await.unwrap().is_none());
                let receipt = dispatch.unwrap();
                assert!(!s.parked_dispatch_live(&receipt).await.unwrap());
                assert!(!s.complete_parked_effect(&receipt).await.unwrap());
                assert_eq!(
                    ledger_state(&s, &id, &r.invocation_id).await,
                    InvocationState::Unknown
                );
            } else {
                assert!(s.start_parked_effect(&r).await.is_err());
                assert_eq!(
                    ledger_state(&s, &id, &r.invocation_id).await,
                    InvocationState::NotStarted
                );
            }
            assert_eq!(
                s.snapshot(&id).await.unwrap().agent.state,
                AgentState::NeedsAttention
            );
            s.close_interrupted_approval(&r.invocation_id, "separately inspected")
                .await
                .unwrap();
            if started {
                assert!(s.start_parked_effect(&r).await.unwrap().is_none());
            } else {
                assert!(s.start_parked_effect(&r).await.is_err());
            }
        }
    }
}

#[tokio::test]
async fn late_error_success_both_orders_keep_monotonic_evidence_and_separate_closure() {
    for success_first in [false, true] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "one").await;
        let r = req("park-late");
        park(&s, &id, "provider-late", &r, "call-late").await;
        s.approve_parked_approval(&r).await.unwrap();
        let dispatch = s.start_parked_effect(&r).await.unwrap().unwrap();
        s.execute(
            "cancel",
            Command::Cancel {
                target_id: id.clone(),
            },
        )
        .await
        .unwrap();
        if success_first {
            assert!(!s.complete_parked_effect(&dispatch).await.unwrap());
            assert!(!s.fail_parked_effect(&dispatch).await.unwrap());
        } else {
            assert!(!s.fail_parked_effect(&dispatch).await.unwrap());
            assert!(!s.complete_parked_effect(&dispatch).await.unwrap());
        }
        assert!(!s.complete_parked_effect(&dispatch).await.unwrap());
        let entry = s
            .invocations(&id, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|v| v.intent.id == r.invocation_id)
            .unwrap();
        assert_eq!(entry.state, InvocationState::Unknown);
        assert!(entry.evidence.unwrap().starts_with("late successful"));
        assert!(
            s.reconcile_invocation(&r.invocation_id, Resolution::NotStarted, "not started")
                .await
                .is_err()
        );
        assert!(
            s.reconcile_invocation(&r.invocation_id, Resolution::Failed, "failed")
                .await
                .is_err()
        );
        if success_first {
            s.close_interrupted_approval(&r.invocation_id, "inspected")
                .await
                .unwrap();
            assert!(!s.complete_parked_effect(&dispatch).await.unwrap());
            assert!(!s.fail_parked_effect(&dispatch).await.unwrap());
        } else {
            s.close_interrupted_approval(&r.invocation_id, "inspected")
                .await
                .unwrap();
        }
        s.reconcile_invocation(&r.invocation_id, Resolution::Succeeded, "owner confirms")
            .await
            .unwrap();
        assert_eq!(
            s.parked_approval(&r.invocation_id)
                .await
                .unwrap()
                .result
                .as_deref(),
            Some(r#"{"error":"interrupted"}"#)
        );
        assert_eq!(
            s.snapshot(&id).await.unwrap().agent.state,
            AgentState::Cancelled
        );
    }
}

#[tokio::test]
async fn failure_is_unknown_until_owner_closes_and_reconciles() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "one").await;
    let r = req("park-error");
    park(&s, &id, "provider-error", &r, "call-error").await;
    s.approve_parked_approval(&r).await.unwrap();
    let dispatch = s.start_parked_effect(&r).await.unwrap().unwrap();
    assert!(s.fail_parked_effect(&dispatch).await.unwrap());
    assert!(!s.fail_parked_effect(&dispatch).await.unwrap());
    assert_eq!(
        ledger_state(&s, &id, &r.invocation_id).await,
        InvocationState::Unknown
    );
    assert!(
        s.execute(
            "retry-before",
            Command::Retry {
                target_id: id.clone()
            }
        )
        .await
        .is_err()
    );
    assert!(
        s.close_interrupted_approval(&r.invocation_id, "owner")
            .await
            .is_ok()
    );
    assert!(
        s.execute(
            "retry-after-pair",
            Command::Retry {
                target_id: id.clone()
            }
        )
        .await
        .is_err()
    );
    assert!(!s.complete_parked_effect(&dispatch).await.unwrap());
    assert!(
        s.reconcile_invocation(&r.invocation_id, Resolution::Failed, "owner")
            .await
            .is_err()
    );
    s.reconcile_invocation(&r.invocation_id, Resolution::Succeeded, "owner")
        .await
        .unwrap();
    s.execute(
        "retry-after-reconcile",
        Command::Retry {
            target_id: id.clone(),
        },
    )
    .await
    .unwrap();
}
