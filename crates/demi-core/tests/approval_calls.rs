use demi_core::{
    AgentState, ApprovalDecision, ApprovalRequest, Command, EffectClass, EffectKind,
    InvocationIntent, InvocationState, ProposedToolCall, ProviderResponse, ProviderSelection,
    ProviderUsage, Resolution, RootPolicy, RunAuthority, Store,
};
use std::{path::Path, time::Duration};
use tokio::time::{sleep, timeout};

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
async fn root(s: &Store) -> String {
    let id = s
        .execute(
            "root",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    s.execute(
        "send",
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
async fn provider(s: &Store, id: &str, invocation: &str) -> RunAuthority {
    let (work, auth) = s.claim_authorized(id).await.unwrap().unwrap();
    let intent = InvocationIntent {
        id: invocation.into(),
        run_id: work.run_id,
        agent_id: id.into(),
        generation: work.generation,
        class: EffectClass::ProviderBillable,
        version: "provider-v1".into(),
        target: "model".into(),
        scope: "provider".into(),
        policy: "selected".into(),
        operation_fingerprint: invocation.into(),
        recipient_key: None,
        retry_of: None,
    };
    s.prepare_provider_invocation(
        intent,
        Some(ProviderSelection {
            provider: "test".into(),
            model: "fixture".into(),
        }),
    )
    .await
    .unwrap();
    assert!(s.start_invocation(invocation).await.unwrap());
    auth
}
fn request(id: &str) -> ApprovalRequest {
    ApprovalRequest {
        invocation_id: id.into(),
        kind: EffectKind::Write,
        operation: "replace_file".into(),
        target: "file".into(),
        parameters: b"private-owner-diff-key".to_vec(),
        version: "v1".into(),
        scope: "scope".into(),
    }
}
fn response(id: &str) -> ProviderResponse {
    ProviderResponse {
        text: "request review".into(),
        response_id: Some("response".into()),
        usage: ProviderUsage {
            input_tokens: Some(1),
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: id.into(),
            name: "replace_file".into(),
            arguments_json: r#"{"path":"file"}"#.into(),
        }],
    }
}
async fn grant(s: &Store, id: &str) {
    s.set_effect_grant(id, EffectKind::Write, Some("scope"))
        .await
        .unwrap();
}

#[tokio::test]
async fn arbitrary_ids_retry_privacy_and_ordered_denial_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("park.db");
    let s = Store::open(&path).await.unwrap();
    let id = root(&s).await;
    grant(&s, &id).await;
    let a = provider(&s, &id, "custom-provider-🍰").await;
    let r = request(&"x".repeat(128));
    let call = "odd/call @!?";
    let parked = s
        .park_approval_proposal(&a, "custom-provider-🍰", response(call), r.clone())
        .await
        .unwrap();
    assert_eq!(parked.provider_invocation_id, "custom-provider-🍰");
    assert_eq!(parked.call_id, call);
    assert_eq!(
        s.park_approval_proposal(&a, "custom-provider-🍰", response(call), r.clone())
            .await
            .unwrap(),
        parked
    );
    let mut changed = response(call);
    changed.response_id = Some("changed".into());
    assert!(
        s.park_approval_proposal(&a, "custom-provider-🍰", changed, r.clone())
            .await
            .is_err()
    );
    let mut changed = r.clone();
    changed.parameters.push(b'!');
    assert!(
        s.park_approval_proposal(&a, "custom-provider-🍰", response(call), changed)
            .await
            .is_err()
    );
    assert!(
        s.decide_approval(&a, &r.invocation_id, ApprovalDecision::Approved)
            .await
            .is_err()
    );
    assert!(
        s.decide_approval(&a, &r.invocation_id, ApprovalDecision::Denied)
            .await
            .is_err()
    );
    assert!(s.start_approved_effect(&a, &r).await.is_err());
    assert!(s.start_invocation(&r.invocation_id).await.is_err());
    assert!(s.claim(&id).await.unwrap().is_none());
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    s.execute(
        "queued",
        Command::Steer {
            target_id: id.clone(),
            text: "queued after pair".into(),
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
    let child_work = s.claim(&child).await.unwrap().unwrap();
    assert!(s.finish(&child_work, "done", false).await.unwrap());
    assert_eq!(s.snapshot(&id).await.unwrap().messages.len(), 2);
    let events = s.events(0, 100).await.unwrap();
    assert!(
        !events
            .iter()
            .any(|v| v.payload.to_string().contains("private-owner-diff-key"))
    );
    assert!(
        s.search(&id, "private-owner-diff-key", 10)
            .await
            .unwrap()
            .is_empty()
    );
    drop(a);
    drop(s);
    let s = reopen(&path).await;
    assert_eq!(s.recover().await.unwrap(), 0);
    assert_eq!(s.parked_approval(&r.invocation_id).await.unwrap(), parked);
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    let closed = s.deny_parked_approval(&r.invocation_id).await.unwrap();
    assert_eq!(
        closed.approval.invocation_state,
        InvocationState::NotStarted
    );
    assert_eq!(closed.result.as_deref(), Some(r#"{"error":"denied"}"#));
    assert_eq!(
        s.deny_parked_approval(&r.invocation_id).await.unwrap(),
        closed
    );
    assert!(
        s.close_interrupted_approval(&r.invocation_id, "evidence")
            .await
            .is_err()
    );
    let snap = s.snapshot(&id).await.unwrap();
    assert_eq!(snap.agent.state, AgentState::Ready);
    let messages = snap.messages;
    assert_eq!(
        messages.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
        ["user", "assistant_calls", "tool_result", "user", "user"]
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&messages[2].content).unwrap()["call_id"],
        call
    );
    assert_eq!(messages[3].content, "queued after pair");
    assert!(messages[4].content.contains("Child") && messages[4].content.contains("completed"));
    assert_eq!(
        s.search(&id, "private-owner-diff-key", 10)
            .await
            .unwrap()
            .len(),
        0
    );
    let work = s.claim(&id).await.unwrap().unwrap();
    let projected = demi_core::provider::project(
        &work,
        ProviderSelection {
            provider: "test".into(),
            model: "fixture".into(),
        },
    )
    .unwrap();
    assert!(demi_core::provider::valid_context(&projected.context));
    assert!(
        !serde_json::to_string(&projected)
            .unwrap()
            .contains("private-owner-diff-key")
    );
    let pair = projected
        .context
        .iter()
        .position(|m| m.role == demi_core::ContextRole::ToolResult)
        .unwrap();
    let result: demi_core::ToolResult =
        serde_json::from_str(&projected.context[pair].text).unwrap();
    assert_eq!(result.call_id, call);
    assert_eq!(result.text, r#"{"error":"denied"}"#);
}

#[tokio::test]
async fn rejects_invalid_proposals_grant_and_outstanding_without_partial_writes() {
    let s = Store::memory().await.unwrap();
    let id = root(&s).await;
    let a = provider(&s, &id, "provider-id").await;
    let req = request("unsafe-id");
    assert!(
        s.park_approval_proposal(&a, "provider-id", response("call"), req.clone())
            .await
            .is_err()
    );
    assert_eq!(s.invocations(&id, 0, 10).await.unwrap().len(), 1);
    grant(&s, &id).await;
    let other = Store::memory().await.unwrap();
    assert!(
        other
            .park_approval_proposal(&a, "provider-id", response("call"), req.clone())
            .await
            .is_err()
    );
    let mut bad = req.clone();
    bad.kind = EffectKind::Process;
    assert!(
        s.park_approval_proposal(&a, "provider-id", response("call"), bad)
            .await
            .is_err()
    );
    let mut bad = req.clone();
    bad.scope = "wrong".into();
    assert!(
        s.park_approval_proposal(&a, "provider-id", response("call"), bad)
            .await
            .is_err()
    );
    let mut bad = response("call");
    bad.tool_calls.push(response("b").tool_calls[0].clone());
    assert!(
        s.park_approval_proposal(&a, "provider-id", bad, req.clone())
            .await
            .is_err()
    );
    let mut bad = response("call");
    bad.tool_calls[0].name = "different".into();
    assert!(
        s.park_approval_proposal(&a, "provider-id", bad, req.clone())
            .await
            .is_err()
    );
    for args in ["[]".to_owned(), "{".to_owned(), "x".repeat(2049)] {
        let mut bad = response("call");
        bad.tool_calls[0].arguments_json = args;
        assert!(
            s.park_approval_proposal(&a, "provider-id", bad, req.clone())
                .await
                .is_err()
        );
    }
    let mut bad = response("call");
    bad.text = "x".repeat(5000);
    assert!(
        s.park_approval_proposal(&a, "provider-id", bad, req.clone())
            .await
            .is_err()
    );
    let mut bad = response("call");
    bad.tool_calls[0].id = "x".repeat(129);
    assert!(
        s.park_approval_proposal(&a, "provider-id", bad, req.clone())
            .await
            .is_err()
    );
    let work = s.invocations(&id, 0, 10).await.unwrap()[0].intent.clone();
    let mut intent = work;
    intent.id = "outstanding".into();
    intent.class = EffectClass::Unsafe;
    s.prepare_invocation(intent).await.unwrap();
    assert!(
        s.park_approval_proposal(&a, "provider-id", response("call"), req.clone())
            .await
            .is_err()
    );
    assert_eq!(s.invocations(&id, 0, 10).await.unwrap().len(), 2);
    assert!(
        s.snapshot(&id)
            .await
            .unwrap()
            .messages
            .iter()
            .all(|m| m.role != "assistant_calls")
    );
}

#[tokio::test]
async fn cancellation_and_grant_changes_fence_and_closure_does_not_reschedule() {
    for mode in 0..3 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fence.db");
        let s = Store::open(&path).await.unwrap();
        let id = root(&s).await;
        grant(&s, &id).await;
        let a = provider(&s, &id, "provider").await;
        let req = request("approval");
        s.park_approval_proposal(&a, "provider", response("call"), req.clone())
            .await
            .unwrap();
        s.execute(
            "queued",
            Command::Send {
                target_id: id.clone(),
                source_id: None,
                text: "later mail".into(),
            },
        )
        .await
        .unwrap();
        match mode {
            0 => {
                s.execute(
                    "cancel",
                    Command::Cancel {
                        target_id: id.clone(),
                    },
                )
                .await
                .unwrap();
            }
            1 => {
                s.set_effect_grant(&id, EffectKind::Write, Some("scope"))
                    .await
                    .unwrap();
            }
            _ => {
                s.set_effect_grant(&id, EffectKind::Write, None)
                    .await
                    .unwrap();
            }
        }
        let state = if mode == 0 {
            AgentState::Cancelled
        } else {
            AgentState::NeedsAttention
        };
        assert_eq!(s.snapshot(&id).await.unwrap().agent.state, state);
        assert_eq!(
            s.approval(&req.invocation_id)
                .await
                .unwrap()
                .invocation_state,
            if mode == 0 {
                InvocationState::Cancelled
            } else {
                InvocationState::NotStarted
            }
        );
        assert!(s.deny_parked_approval(&req.invocation_id).await.is_err());
        assert!(
            s.close_interrupted_approval(&req.invocation_id, "")
                .await
                .is_err()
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
        drop(a);
        drop(s);
        let s = reopen(&path).await;
        assert_eq!(s.recover().await.unwrap(), 0);
        let pair = s
            .close_interrupted_approval(&req.invocation_id, "inspected, no dispatch")
            .await
            .unwrap();
        assert_eq!(pair.result.as_deref(), Some(r#"{"error":"interrupted"}"#));
        assert_eq!(
            pair.recovery_evidence.as_deref(),
            Some("inspected, no dispatch")
        );
        assert!(
            s.search(&id, "inspected, no dispatch", 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            !s.events(0, 100)
                .await
                .unwrap()
                .iter()
                .any(|e| e.payload.to_string().contains("inspected, no dispatch"))
        );
        let snap = s.snapshot(&id).await.unwrap();
        assert_eq!(snap.agent.state, state);
        assert_eq!(
            snap.messages
                .iter()
                .map(|m| m.role.as_str())
                .collect::<Vec<_>>(),
            ["user", "assistant_calls", "tool_result", "user"]
        );
        assert_eq!(
            s.close_interrupted_approval(&req.invocation_id, "inspected, no dispatch")
                .await
                .unwrap(),
            pair
        );
        assert!(
            s.close_interrupted_approval(&req.invocation_id, "changed")
                .await
                .is_err()
        );
        assert!(s.deny_parked_approval(&req.invocation_id).await.is_err());
        if mode != 0 {
            s.execute(
                "retry",
                Command::Retry {
                    target_id: id.clone(),
                },
            )
            .await
            .unwrap();
            assert_eq!(
                s.snapshot(&id).await.unwrap().agent.state,
                AgentState::Ready
            );
            assert_eq!(
                s.close_interrupted_approval(&req.invocation_id, "inspected, no dispatch")
                    .await
                    .unwrap(),
                pair
            );
            assert!(s.claim(&id).await.unwrap().is_some());
        }
    }
}

#[tokio::test]
async fn parked_root_survives_runtime_start_shutdown_without_holding_root_slot() {
    let s = Store::memory().await.unwrap();
    let id = root(&s).await;
    grant(&s, &id).await;
    let authority = provider(&s, &id, "parked-provider").await;
    let parked = s
        .park_approval_proposal(
            &authority,
            "parked-provider",
            response("parked-call"),
            request("parked-edit"),
        )
        .await
        .unwrap();
    assert!(
        s.close_interrupted_approval("parked-edit", "not fenced")
            .await
            .is_err()
    );
    let peer = s
        .execute(
            "peer",
            Command::CreateRoot {
                name: "peer".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    s.execute(
        "peer-send",
        Command::Send {
            target_id: peer.clone(),
            source_id: None,
            text: "progress".into(),
        },
    )
    .await
    .unwrap();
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
        loop {
            if s.snapshot(&peer).await.unwrap().agent.state == AgentState::Idle {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    runtime.shutdown().await.unwrap();
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert_eq!(s.parked_approval("parked-edit").await.unwrap(), parked);
    assert_eq!(s.invocations(&id, 0, 10).await.unwrap().len(), 2);
    assert!(s.claim(&id).await.unwrap().is_none());
}

#[tokio::test]
async fn same_version_reopen_keeps_approval_and_unsupported_format_preserves_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("migration.db");
    let s = Store::open(&path).await.unwrap();
    let id = root(&s).await;
    grant(&s, &id).await;
    let a = provider(&s, &id, "provider").await;
    let req = request("old-approval");
    s.prepare_approval(&a, req.clone()).await.unwrap();
    drop(a);
    drop(s);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| db.execute_batch("SELECT 1;")).await.unwrap();
    db.close().await.unwrap();
    let s = reopen(&path).await;
    assert_eq!(s.approval("old-approval").await.unwrap().request, req);
    assert_eq!(s.search(&id, "begin", 10).await.unwrap().len(), 1);
    drop(s);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db|db.execute_batch("DROP TABLE approval_calls; CREATE TABLE approval_calls(approval_id TEXT); PRAGMA user_version=8;")).await.unwrap();
    db.close().await.unwrap();
    let error = timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(&path).await {
                Err(e) if format!("{e:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                result => return result,
            }
        }
    })
    .await
    .unwrap()
    .err()
    .expect("malformed schema unexpectedly accepted");
    assert!(
        format!("{error:#}").contains("unsupported flat conversation storage"),
        "{error:#}"
    );
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let saved = id.clone();
    db.call(move |db| {
        let v: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let n: String =
            db.query_row("SELECT name FROM agents WHERE id=?1", [saved], |r| r.get(0))?;
        assert_eq!((v, n.as_str()), (8, "fixture"));
        db.execute_batch("DROP TABLE approval_calls")
    })
    .await
    .unwrap();
    let saved: Vec<u8> = db
        .call(|db| {
            db.query_row(
                "SELECT request FROM approvals WHERE id='old-approval'",
                [],
                |r| r.get(0),
            )
        })
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<demi_core::ApprovalRequest>(&saved).unwrap(),
        req
    );
    db.close().await.unwrap();
}

#[tokio::test]
async fn independent_ids_and_cross_family_call_collisions() {
    let s = Store::memory().await.unwrap();
    let id = root(&s).await;
    grant(&s, &id).await;
    let a = provider(&s, &id, "provider").await;
    // Approval ID is independently chosen, not derived from the provider or call ID.
    let r = request("independent-id");
    s.park_approval_proposal(&a, "provider", response("control:unusual"), r.clone())
        .await
        .unwrap();
    assert_eq!(
        s.parked_approval("independent-id").await.unwrap().call_id,
        "control:unusual"
    );
    s.deny_parked_approval("independent-id").await.unwrap();
    // A fresh proposal in the next run must not reuse the old approval call ID.
    let a2 = provider(&s, &id, "other-provider").await;
    assert!(
        s.park_approval_proposal(
            &a2,
            "other-provider",
            response("control:unusual"),
            request("second-id")
        )
        .await
        .is_err()
    );
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::Running
    );
    // A caller cannot turn the old request into a success by reconciling its known denial.
    assert!(
        s.reconcile_invocation(&r.invocation_id, Resolution::Succeeded, "false")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn control_and_native_cannot_reuse_approval_call_id_in_later_rounds() {
    for native in [false, true] {
        let s = Store::memory().await.unwrap();
        let id = root(&s).await;
        grant(&s, &id).await;
        let a = provider(&s, &id, "first-provider").await;
        s.park_approval_proposal(
            &a,
            "first-provider",
            response("the-call-id"),
            request("first-approval"),
        )
        .await
        .unwrap();
        s.deny_parked_approval("first-approval").await.unwrap();
        let b = provider(&s, &id, "second-provider").await;
        let mut r = response("the-call-id");
        if native {
            s.set_workspace_grant(&id, Some("registered-read"))
                .await
                .unwrap();
            r.tool_calls[0].name = "read_file".into();
            r.tool_calls[0].arguments_json = r#"{"path":"a","max_bytes":1}"#.into();
            assert!(
                s.finish_authorized_native_provider_invocation(
                    &b,
                    "second-provider",
                    "request review",
                    false,
                    Some(r)
                )
                .await
                .unwrap()
            );
        } else {
            r.tool_calls[0].name = "request_input".into();
            r.tool_calls[0].arguments_json = r#"{"question":"why"}"#.into();
            assert!(
                s.finish_authorized_provider_invocation(
                    &b,
                    "second-provider",
                    "request review",
                    false,
                    Some(r)
                )
                .await
                .unwrap()
            );
        }
        assert_eq!(
            s.snapshot(&id).await.unwrap().agent.state,
            AgentState::NeedsAttention
        );
        assert!(
            s.snapshot(&id)
                .await
                .unwrap()
                .messages
                .iter()
                .filter(|m| m.role == "assistant_calls")
                .count()
                == 1
        );
    }
}

#[tokio::test]
async fn prior_native_call_and_wrong_run_authority_cannot_bind_a_park() {
    let s = Store::memory().await.unwrap();
    let id = root(&s).await;
    grant(&s, &id).await;
    let first = provider(&s, &id, "first").await;
    let mut read = response("native-call");
    read.tool_calls[0].name = "read_file".into();
    read.tool_calls[0].arguments_json = r#"{"path":"file","max_bytes":1}"#.into();
    // Missing read grant closes this proposal with denial, without a host effect.
    assert!(
        s.finish_authorized_native_provider_invocation(
            &first,
            "first",
            "request review",
            false,
            Some(read),
        )
        .await
        .unwrap()
    );
    let current = provider(&s, &id, "second").await;
    assert!(
        s.park_approval_proposal(
            &first,
            "second",
            response("fresh-call"),
            request("wrong-run"),
        )
        .await
        .is_err()
    );
    assert!(
        s.park_approval_proposal(
            &current,
            "first",
            response("fresh-call"),
            request("wrong-provider"),
        )
        .await
        .is_err()
    );
    assert!(
        s.park_approval_proposal(
            &current,
            "second",
            response("native-call"),
            request("collision"),
        )
        .await
        .is_err()
    );
    assert_eq!(s.approvals(&id, 0, 100).await.unwrap().len(), 0);
    s.park_approval_proposal(&current, "second", response("fresh-call"), request("valid"))
        .await
        .unwrap();
}

#[tokio::test]
async fn finite_round_budget_and_existing_control_id_block_park() {
    let s = Store::memory().await.unwrap();
    let id = root(&s).await;
    grant(&s, &id).await;
    s.set_root_policy(
        &id,
        RootPolicy {
            max_agents: 64,
            max_depth: 4,
            max_pending_mail: 128,
            max_children: 8,
            max_child_turns: 4,
            max_parent_turns: 2,
            max_tool_rounds: 1,
        },
    )
    .await
    .unwrap();
    let a = provider(&s, &id, "first").await;
    let mut control = response("already-used");
    control.tool_calls[0].name = "message_agent".into();
    control.tool_calls[0].arguments_json = r#"{"target_id":"missing","text":"hello"}"#.into();
    assert!(
        s.finish_authorized_provider_invocation(
            &a,
            "first",
            "request review",
            false,
            Some(control)
        )
        .await
        .unwrap()
    );
    let a = provider(&s, &id, "second").await;
    assert!(
        s.park_approval_proposal(&a, "second", response("already-used"), request("no-reuse"))
            .await
            .is_err()
    );
    assert!(
        s.park_approval_proposal(&a, "second", response("new-call"), request("no-budget"))
            .await
            .is_err()
    );
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::Running
    );
    assert_eq!(s.invocations(&id, 0, 10).await.unwrap().len(), 2);
}
