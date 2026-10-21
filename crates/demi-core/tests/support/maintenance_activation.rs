//! Focused maintenance is admitted work, but never an ordinary user task.
use super::{
    maintenance_compaction::{native, root, settled},
    *,
};
use conversation::{ActivationMode, BranchInput, BranchToken};
use tokio_rusqlite::rusqlite;

pub(super) async fn target(store: &Store, root: &str, worker: bool) -> String {
    if !worker {
        return root.into();
    }
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: root.into(),
                name: "maintenance worker".into(),
                prompt: "completed goal".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let work = store.claim(&child).await.unwrap().unwrap();
    store.finish(&work, "completed", false).await.unwrap();
    seed(store, &child, 100, 8).await;
    child
}
pub(super) async fn open(path: &std::path::Path) -> Store {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Ok(s) => break s,
                Err(e)
                    if e.chain().any(|c| {
                        matches!(
                            c.downcast_ref::<std::fs::TryLockError>(),
                            Some(std::fs::TryLockError::WouldBlock)
                        )
                    }) =>
                {
                    tokio::time::sleep(Duration::from_millis(5)).await
                }
                Err(e) => panic!("{e:#}"),
            }
        }
    })
    .await
    .unwrap()
}
pub(super) async fn entered(provider: &Fake) {
    tokio::time::timeout(
        Duration::from_secs(2),
        provider.gate.as_ref().unwrap().0.acquire(),
    )
    .await
    .expect("accepted maintenance must drain under Wait")
    .unwrap()
    .forget();
}
pub(super) async fn activated(store: &Store, root: &str) -> BranchToken {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let view = store.local_client().conversation(root).await.unwrap();
            if view.pending.is_none() {
                assert!(view.paused);
                break view.token;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("activation must finish after joined maintenance")
}
pub(super) async fn pending(store: &Store, root: &str, old: &BranchToken) {
    settled().await;
    assert_eq!(
        store.progress_conversation_activation().await.unwrap(),
        0,
        "a cancelled state is not a retained-worker join"
    );
    let view = store.local_client().conversation(root).await.unwrap();
    assert_eq!(
        view.token, *old,
        "activation advanced before retained summary joined"
    );
    assert!(view.pending.is_some());
}

#[tokio::test]
async fn focused_stop_activation_waits_for_real_summary_join_for_foreground_and_worker() {
    for worker in [false, true] {
        for lateral in [false, true] {
            let store = Store::memory().await.unwrap();
            let root = root(&store).await;
            seed(&store, &root, 0, 8).await;
            let target = target(&store, &root, worker).await;
            let client = store.local_client();
            let token = client.conversation(&root).await.unwrap().token;
            let originals =
                serde_json::to_value(store.snapshot(&target).await.unwrap().messages).unwrap();
            let destination = if lateral {
                let boundary = store.snapshot(&root).await.unwrap().messages[12].id;
                let fork = client
                    .fork_conversation("fork", &token.branch_id, boundary)
                    .await
                    .unwrap()
                    .agent_id;
                client.snapshot(&fork).await.unwrap().branch_id.unwrap()
            } else {
                token.branch_id.clone()
            };
            client
                .compact_conversation("compact", token.clone(), &target, "retain goals")
                .await
                .unwrap();
            let provider = fake(true, false);
            let (runtime, _) = native(&store, &root, provider.clone()).await;
            entered(&provider).await;
            let summary = store
                .invocations(&target, 0, 100)
                .await
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(summary.state, InvocationState::Started);
            let receipt = client
                .activate_conversation("stop", token.clone(), &destination, ActivationMode::Stop)
                .await
                .unwrap();
            assert_eq!(
                store.snapshot(&target).await.unwrap().agent.state,
                AgentState::Cancelled
            );
            pending(&store, &root, &token).await;
            assert_eq!(
                client
                    .activate_conversation(
                        "stop",
                        token.clone(),
                        &destination,
                        ActivationMode::Stop
                    )
                    .await
                    .unwrap()
                    .event_id,
                receipt.event_id
            );
            assert!(
                client
                    .submit_branch_input(
                        "too-early",
                        token.clone(),
                        BranchInput::Send {
                            target_id: root.clone(),
                            text: "fresh work".into()
                        }
                    )
                    .await
                    .is_err()
            );
            assert!(store.claim(&target).await.unwrap().is_none());
            assert!(provider.requests.lock().unwrap().is_empty());
            assert_no_ordinary(&store, &target).await;
            provider.gate.as_ref().unwrap().1.add_permits(1);
            let next = activated(&store, &root).await;
            assert_eq!(next.activation_epoch, token.activation_epoch + 1);
            assert_eq!(next.branch_id, destination);
            assert!(
                store
                    .selected_context_summary(&target)
                    .await
                    .unwrap()
                    .is_none()
            );
            let summary = store
                .invocations(&target, 0, 100)
                .await
                .unwrap()
                .into_iter()
                .find(|i| i.intent.id == summary.intent.id)
                .unwrap();
            assert_eq!(summary.state, InvocationState::Unknown);
            assert_eq!(
                summary
                    .provider_turn
                    .unwrap()
                    .response
                    .unwrap()
                    .usage
                    .total_tokens,
                Some(120)
            );
            assert_eq!(
                serde_json::to_value(store.snapshot(&target).await.unwrap().messages).unwrap(),
                originals
            );
            assert!(provider.requests.lock().unwrap().is_empty());
            runtime.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn focused_wait_activation_drains_only_accepted_maintenance_before_or_after_claim() {
    for worker in [false, true] {
        for before_claim in [false, true] {
            for fails in [false, true] {
                let store = Store::memory().await.unwrap();
                let root = root(&store).await;
                seed(&store, &root, 0, 8).await;
                let target = target(&store, &root, worker).await;
                let client = store.local_client();
                let token = client.conversation(&root).await.unwrap().token;
                let source =
                    serde_json::to_value(store.snapshot(&target).await.unwrap().messages).unwrap();
                let accepted = client
                    .compact_conversation("compact", token.clone(), &target, "retain goals")
                    .await
                    .unwrap();
                let provider = fake(true, fails);
                let mut running = None;
                if !before_claim {
                    running = Some(native(&store, &root, provider.clone()).await.0);
                    entered(&provider).await;
                }
                client
                    .activate_conversation(
                        "wait",
                        token.clone(),
                        &token.branch_id,
                        ActivationMode::Wait,
                    )
                    .await
                    .unwrap();
                if before_claim {
                    running = Some(native(&store, &root, provider.clone()).await.0);
                    entered(&provider).await;
                }
                pending(&store, &root, &token).await;
                assert_eq!(
                    client
                        .compact_conversation("compact", token.clone(), &target, "retain goals")
                        .await
                        .unwrap()
                        .event_id,
                    accepted.event_id
                );
                assert!(
                    client
                        .compact_conversation("new-compact", token.clone(), &root, "NEW work")
                        .await
                        .is_err()
                );
                assert!(
                    client
                        .submit_branch_input("resume-too-early", token.clone(), BranchInput::Resume)
                        .await
                        .is_err()
                );
                assert!(
                    client
                        .submit_branch_input(
                            "new-input",
                            token.clone(),
                            BranchInput::Send {
                                target_id: root.clone(),
                                text: "NEW user work".into()
                            }
                        )
                        .await
                        .is_err()
                );
                provider.gate.as_ref().unwrap().1.add_permits(1);
                let next = activated(&store, &root).await;
                assert_eq!(next.activation_epoch, token.activation_epoch + 1);
                assert_eq!(
                    store.snapshot(&target).await.unwrap().agent.state,
                    AgentState::Idle
                );
                assert_eq!(
                    serde_json::to_value(store.snapshot(&target).await.unwrap().messages).unwrap(),
                    source
                );
                assert_eq!(provider.summaries.load(Ordering::SeqCst), 1);
                assert!(provider.requests.lock().unwrap().is_empty());
                assert_no_ordinary(&store, &target).await;
                let selected = store.selected_context_summary(&target).await.unwrap();
                if fails {
                    assert!(selected.is_none());
                    assert!(store.context_maintenance_failed(&target).await.unwrap());
                    assert_eq!(
                        store
                            .invocations(&target, 0, 100)
                            .await
                            .unwrap()
                            .pop()
                            .unwrap()
                            .state,
                        InvocationState::Unknown
                    );
                } else {
                    let selected = selected.unwrap();
                    assert_eq!(selected.metadata.model, provider.selection());
                    assert_eq!(selected.metadata.usage.unwrap().total_tokens, Some(120));
                }
                settled().await;
                assert_eq!(store.progress_conversation_activation().await.unwrap(), 0);
                running.unwrap().shutdown().await.unwrap();
            }
        }
    }
}

#[tokio::test]
async fn focused_wait_never_promotes_queued_input_to_an_ordinary_drain_turn() {
    for before_claim in [true, false] {
        for ordinary_activated in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("owned.db");
            let store = Store::open(&path).await.unwrap();
            let root = root(&store).await;
            seed(&store, &root, 0, 8).await;
            let client = store.local_client();
            let token = client.conversation(&root).await.unwrap().token;
            client
                .compact_conversation("compact", token.clone(), &root, "retain goals")
                .await
                .unwrap();
            let provider = fake(true, false);
            let mut running = None;
            let mut policy = None;
            if !before_claim {
                let (runtime, p) = native(&store, &root, provider.clone()).await;
                running = Some(runtime);
                policy = Some(p);
                entered(&provider).await;
            }
            client
                .submit_branch_input(
                    "queued",
                    token.clone(),
                    BranchInput::Send {
                        target_id: root.clone(),
                        text: "preserve this exact input".into(),
                    },
                )
                .await
                .unwrap();
            client
                .activate_conversation(
                    "wait",
                    token.clone(),
                    &token.branch_id,
                    ActivationMode::Wait,
                )
                .await
                .unwrap();
            if before_claim {
                let (runtime, p) = native(&store, &root, provider.clone()).await;
                running = Some(runtime);
                policy = Some(p);
                entered(&provider).await;
            }
            if ordinary_activated {
                policy.as_ref().unwrap().activate();
            }
            pending(&store, &root, &token).await;
            provider.gate.as_ref().unwrap().1.add_permits(1);
            let next = activated(&store, &root).await;
            settled().await;
            assert!(provider.requests.lock().unwrap().is_empty());
            assert_no_ordinary(&store, &root).await;
            let snapshot = store.snapshot(&root).await.unwrap();
            assert_eq!(snapshot.agent.state, AgentState::Ready);
            assert_eq!(snapshot.mailbox.len(), 1);
            assert_eq!(snapshot.mailbox[0].content, "preserve this exact input");
            let db = rusqlite::Connection::open_with_flags(
                &path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let run: String = db.query_row("SELECT json_extract(payload,'$.run_id') FROM events WHERE kind='context_maintenance_claimed'",[],|r|r.get(0)).unwrap();
            assert_eq!(
                db.query_row("SELECT count(*) FROM mail WHERE run_id=?1", [&run], |r| r
                    .get::<_, i64>(
                    0
                ))
                .unwrap(),
                0
            );
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM task_results WHERE run_id=?1",
                    [&run],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            client
                .submit_branch_input("explicit-resume", next, BranchInput::Resume)
                .await
                .unwrap();
            policy.as_ref().unwrap().activate();
            state(&store, &root, AgentState::Idle).await;
            settled().await;
            assert_eq!(provider.requests.lock().unwrap().len(), 1);
            assert!(store.snapshot(&root).await.unwrap().mailbox.is_empty());
            assert_eq!(db.query_row("SELECT count(*) FROM mail_origins o JOIN mail m ON m.id=o.mail_id WHERE m.content='preserve this exact input' AND o.target_epoch=9",[],|r|r.get::<_,i64>(0)).unwrap(),1);
            running.unwrap().shutdown().await.unwrap();
        }
    }
}
