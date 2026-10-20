//! Host-neutral durability/coordination faults: no process or filesystem host.
use super::*;
use crate::{managed_workspace::DirectoryIdentity, native::NativeToolResult, native_policy::*, *};

fn tools() -> Vec<NativeTool> {
    ["jj_workspace", "shell"]
        .into_iter()
        .map(|name| NativeTool {
            definition: ToolDefinition {
                name: name.into(),
                description: "fixture".into(),
                parameters_json: r#"{"type":"object"}"#.into(),
            },
            access: NativeAccess::Work,
        })
        .collect()
}
async fn root(s: &Store) -> (String, NativePolicy) {
    let root = s
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let p = s
        .native_policy(
            &root,
            tools(),
            crate::tasks::TaskExecution {
                cwd: "/fixture/outside".into(),
            },
        )
        .await
        .unwrap();
    (root, p)
}
async fn child(s: &Store, r: &str, key: &str, cwd: &str) -> String {
    let id = s
        .execute(
            key,
            Command::Spawn {
                parent_id: r.into(),
                name: key.into(),
                prompt: "work".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let agent = id.clone();
    let execution = crate::tasks::TaskExecution { cwd: cwd.into() };
    s.db.call_raw(move |db| {
        db.execute(
            "INSERT INTO task_executions VALUES (?1,1,?2)",
            params![agent, serde_json::to_string(&execution).unwrap()],
        )
    })
    .await
    .unwrap()
    .unwrap();
    id
}
async fn dispatch(s: &Store, p: &NativePolicy, id: &str, name: &str) -> NativeToolDispatch {
    let (w, a) = s.claim_authorized(id).await.unwrap().unwrap();
    let run = s.bind_native_run(p, &a).await.unwrap();
    let pi = format!("provider:{}", w.run_id);
    s.prepare_provider_invocation(
        InvocationIntent {
            id: pi.clone(),
            run_id: w.run_id.clone(),
            agent_id: id.into(),
            generation: w.generation,
            class: EffectClass::ProviderBillable,
            version: "fixture".into(),
            target: "fixture".into(),
            scope: w.agent.root_id,
            policy: "fixture".into(),
            operation_fingerprint: w.run_id,
            recipient_key: None,
            retry_of: None,
        },
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "fixture".into(),
        }),
    )
    .await
    .unwrap();
    s.start_invocation(&pi).await.unwrap();
    s.finish_native_task_provider(
        &run,
        &pi,
        ProviderResponse {
            text: "tool".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![ProposedToolCall {
                id: format!("call-{}", run.context().run_id),
                name: name.into(),
                arguments_json: "{}".into(),
            }],
        },
    )
    .await
    .unwrap();
    s.start_native_tool(&run).await.unwrap().unwrap()
}
fn repo() -> ManagedRepository {
    ManagedRepository {
        root: "/fixture/repo".into(),
        store: "/fixture/repo/.jj/repo".into(),
        identity: DirectoryIdentity {
            device: 1,
            inode: 2,
        },
    }
}
fn create(d: &NativeToolDispatch) -> WorkspaceAction {
    let id = d.context().run_id.clone();
    WorkspaceAction::Create {
        workspace: Box::new(ManagedWorkspace {
            id: id.clone(),
            repository: repo(),
            name: format!("demi-{id}"),
            path: format!("/fixture/owned-{id}/workspace").into(),
            owned_parent: format!("/fixture/owned-{id}").into(),
            identity: None,
            parent_identity: None,
            origin: d.context().clone(),
            base_commit: "a".repeat(40),
            head_commit: None,
            result_commit: None,
            result_origin: None,
            conflicts: None,
            validation: None,
            state: WorkspaceState::Creating,
        }),
    }
}
#[tokio::test]
async fn lifecycle_lease_single_winner_blocks_new_cwd_admission_and_never_expires() {
    let s = Store::memory().await.unwrap();
    let (r, p) = root(&s).await;
    let a = child(&s, &r, "a", "/fixture/outside").await;
    let b = child(&s, &r, "b", "/fixture/outside").await;
    let da = dispatch(&s, &p, &a, "jj_workspace").await;
    let db = dispatch(&s, &p, &b, "jj_workspace").await;
    let (a, b) = tokio::join!(
        s.begin_managed_workspace_operation(&da, repo(), create(&da)),
        s.begin_managed_workspace_operation(&db, repo(), create(&db))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let (d, lease) = if let Ok(lease) = a {
        (&da, lease)
    } else {
        (&db, b.unwrap())
    };
    let pending = child(&s, &r, "pending", "/fixture/repo/subdir").await;
    assert!(s.claim(&pending).await.unwrap().is_none());
    assert!(
        s.managed_workspace_operation(&r, d.invocation_id())
            .await
            .unwrap()
            .is_some()
    );
    // No timer or wall-clock policy releases a pending/unknown lease.
    assert!(
        !s.finish_managed_workspace_operation(d, lease, vec![], false, false)
            .await
            .unwrap()
    );
    assert!(s.claim(&pending).await.unwrap().is_none());
    assert_eq!(
        s.managed_workspace_operation(&r, d.invocation_id())
            .await
            .unwrap()
            .unwrap()
            .state,
        "unknown"
    );
    assert!(
        s.finish_native_tool(
            d,
            Some(NativeToolResult::Output("{\"uncertain\":true}".into()))
        )
        .await
        .unwrap()
    );
    assert_eq!(
        s.snapshot(&d.context().agent_id).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert_eq!(
        s.invocations(&d.context().agent_id, 0, 100)
            .await
            .unwrap()
            .last()
            .unwrap()
            .state,
        InvocationState::Unknown
    );
}
#[tokio::test]
async fn active_users_and_stopped_unjoined_native_workers_retain_repository() {
    let s = Store::memory().await.unwrap();
    let (r, p) = root(&s).await;
    let user = child(&s, &r, "user", "/fixture/repo/subdir").await;
    let mechanical = child(&s, &r, "mechanical", "/fixture/outside").await;
    let du = dispatch(&s, &p, &user, "shell").await;
    let d = dispatch(&s, &p, &mechanical, "jj_workspace").await;
    assert!(
        s.begin_managed_workspace_operation(&d, repo(), create(&d))
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("in_use")
    );
    s.execute(
        "stop",
        Command::Cancel {
            target_id: user.clone(),
        },
    )
    .await
    .unwrap();
    let error = s
        .begin_managed_workspace_operation(&d, repo(), create(&d))
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("worker_unjoined"));
    // Cancellation is not join. Only the native joined finalizer releases hold.
    assert!(!s.finish_native_tool(&du, None).await.unwrap());
    let lease = s
        .begin_managed_workspace_operation(&d, repo(), create(&d))
        .await
        .unwrap();
    assert!(
        !s.finish_managed_workspace_operation(&d, lease, vec![], false, true)
            .await
            .unwrap()
    );
    assert_eq!(
        s.managed_workspace_operation(&r, d.invocation_id())
            .await
            .unwrap()
            .unwrap()
            .state,
        "refused"
    );
}
#[tokio::test]
async fn abandoned_intent_reopens_unknown_with_observations_and_no_automatic_work() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.sqlite");
    let s = Store::open(&path).await.unwrap();
    let (r, p) = root(&s).await;
    let id = child(&s, &r, "mechanical", "/fixture/outside").await;
    let d = dispatch(&s, &p, &id, "jj_workspace").await;
    let lease = s
        .begin_managed_workspace_operation(&d, repo(), create(&d))
        .await
        .unwrap();
    s.observe_managed_workspace_operation(&lease,json!({"termination":{"exit_code":0},"note":"An observed subprocess exit does not establish operation completion"})).await.unwrap();
    let operation = d.invocation_id().to_owned();
    let origin = d.context().clone();
    // Simulated process loss: no finalization or lease release, no subprocess exists.
    drop(lease);
    drop(d);
    drop(p);
    drop(s);
    let s = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match Store::open(&path).await {
                Ok(s) => break s,
                Err(e)
                    if e.chain().any(|c| {
                        matches!(
                            c.downcast_ref::<std::fs::TryLockError>(),
                            Some(std::fs::TryLockError::WouldBlock)
                        )
                    }) =>
                {
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await
                }
                Err(e) => panic!("{e:#}"),
            }
        }
    })
    .await
    .unwrap();
    let op = s
        .managed_workspace_operation(&r, &operation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(op.state, "unknown");
    assert_eq!(op.origin, origin);
    assert_eq!(op.observations.len(), 1);
    assert_eq!(
        s.managed_workspace(&r, op.action.workspace_id())
            .await
            .unwrap()
            .state,
        WorkspaceState::Unknown
    );
    let pending = child(&s, &r, "pending", "/fixture/repo").await;
    assert!(s.claim(&pending).await.unwrap().is_none());
    let before = s.events(0, 1000).await.unwrap().len();
    // Core reopen/status has no executable host/provider at all.
    assert_eq!(
        s.managed_workspace_operation(&r, &operation)
            .await
            .unwrap()
            .unwrap()
            .observations,
        op.observations
    );
    assert_eq!(s.events(0, 1000).await.unwrap().len(), before);
}

#[tokio::test]
async fn observed_updates_cannot_repin_owned_identity_or_rewrite_retained_result() {
    let s = Store::memory().await.unwrap();
    let (r, p) = root(&s).await;
    let id = child(&s, &r, "mechanical", "/fixture/outside").await;
    let d = dispatch(&s, &p, &id, "jj_workspace").await;
    let lease = s
        .begin_managed_workspace_operation(&d, repo(), create(&d))
        .await
        .unwrap();
    let foreign = Store::memory().await.unwrap();
    assert!(
        foreign
            .observe_managed_workspace_operation(&lease, json!({}))
            .await
            .is_err()
    );
    let WorkspaceAction::Create { workspace } = lease.operation().action.clone() else {
        unreachable!()
    };
    let mut w = *workspace;
    w.identity = Some(DirectoryIdentity {
        device: 1,
        inode: 3,
    });
    w.parent_identity = Some(DirectoryIdentity {
        device: 1,
        inode: 4,
    });
    w.head_commit = Some("b".repeat(40));
    w.conflicts = Some(false);
    w.state = WorkspaceState::Ready;
    assert!(
        s.finish_managed_workspace_operation(&d, lease, vec![w.clone()], true, false)
            .await
            .unwrap()
    );
    s.finish_native_tool(&d, Some(NativeToolResult::Output("{}".into())))
        .await
        .unwrap();
    let collect = dispatch(&s, &p, &id, "jj_workspace").await;
    let lease = s
        .begin_managed_workspace_operation(
            &collect,
            repo(),
            WorkspaceAction::Collect {
                workspace_id: w.id.clone(),
                validation: "unverified test evidence".into(),
            },
        )
        .await
        .unwrap();
    w.result_commit = w.head_commit.clone();
    w.result_origin = Some(collect.context().clone());
    w.validation = Some("unverified test evidence".into());
    w.state = WorkspaceState::Collected;
    assert!(
        s.finish_managed_workspace_operation(&collect, lease, vec![w.clone()], true, false)
            .await
            .unwrap()
    );
    s.finish_native_tool(&collect, Some(NativeToolResult::Output("{}".into())))
        .await
        .unwrap();
    let cleanup = dispatch(&s, &p, &id, "jj_workspace").await;
    let lease = s
        .begin_managed_workspace_operation(
            &cleanup,
            repo(),
            WorkspaceAction::Cleanup {
                workspace_id: w.id.clone(),
            },
        )
        .await
        .unwrap();
    let mut invalid = w.clone();
    invalid.result_commit = Some("c".repeat(40));
    invalid.identity = Some(DirectoryIdentity {
        device: 1,
        inode: 999,
    });
    invalid.state = WorkspaceState::Forgotten;
    assert!(
        s.finish_managed_workspace_operation(&cleanup, lease, vec![invalid], true, false)
            .await
            .is_err()
    );
    // A publication failure/panic becomes unknown when joined, retaining all old
    // identities/results rather than reinterpreting an exit as completion.
    assert!(!s.finish_native_tool(&cleanup, None).await.unwrap());
    let retained = s.managed_workspace(&r, &w.id).await.unwrap();
    assert_eq!(retained.state, WorkspaceState::Unknown);
    assert_eq!(retained.result_commit, w.result_commit);
    assert_eq!(retained.result_origin, w.result_origin);
    assert_eq!(retained.identity, w.identity);
    assert_eq!(retained.validation, w.validation);
    assert_eq!(
        s.managed_workspace_operation(&r, cleanup.invocation_id())
            .await
            .unwrap()
            .unwrap()
            .state,
        "unknown"
    );
}

#[tokio::test]
async fn lost_temporary_holds_do_not_erase_an_unjoined_interrupted_repository_user() {
    let s = Store::memory().await.unwrap();
    let (r, p) = root(&s).await;
    let user = child(&s, &r, "old-shell", "/fixture/repo/subdir").await;
    let old = dispatch(&s, &p, &user, "shell").await;
    // Precise crash fault: TEMP capacity disappears without a joined finalizer.
    s.db.call_raw(|db| db.execute("DELETE FROM temp.effect_worker_holds", []))
        .await
        .unwrap()
        .unwrap();
    s.recover().await.unwrap();
    assert_eq!(
        s.invocations(&user, 0, 100)
            .await
            .unwrap()
            .last()
            .unwrap()
            .state,
        InvocationState::Unknown
    );
    let mechanical = child(&s, &r, "new-mechanical", "/fixture/outside").await;
    let d = dispatch(&s, &p, &mechanical, "jj_workspace").await;
    let error = s
        .begin_managed_workspace_operation(&d, repo(), create(&d))
        .await
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "managed_repository_interrupted_user");
    // There is no automatic host work, replay, clock expiry, or invented join.
    assert!(
        s.managed_workspace_operation(&r, d.invocation_id())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        s.managed_workspace_operation(&r, old.invocation_id())
            .await
            .unwrap()
            .is_none()
    );
}
