use super::*;
use conversation::{ActivationMode, BranchInput, BranchToken};
use tokio_rusqlite::rusqlite;

pub(super) async fn root(store: &Store) -> String {
    store
        .execute(
            "root",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id
}
async fn pause(store: &Store, root: &str) -> BranchToken {
    let client = store.local_client();
    let token = client.conversation(root).await.unwrap().token;
    client
        .activate_conversation(
            "pause",
            token.clone(),
            &token.branch_id,
            ActivationMode::Wait,
        )
        .await
        .unwrap();
    assert_eq!(store.progress_conversation_activation().await.unwrap(), 1);
    let view = client.conversation(root).await.unwrap();
    assert!(view.paused);
    view.token
}
pub(super) async fn native(
    store: &Store,
    root: &str,
    provider: Arc<dyn Provider>,
) -> (Runtime, native_policy::NativePolicy) {
    let policy = store
        .native_policy(
            root,
            native_tools(),
            tasks::TaskExecution {
                cwd: "/fake/cwd".into(),
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider,
        RuntimeConfig {
            poll_interval: Duration::from_millis(5),
            ..Default::default()
        },
        policy.clone(),
        Arc::new(NoTools),
    )
    .await
    .unwrap();
    (runtime, policy)
}
async fn send(store: &Store, target: &str, id: &str, activate: Option<&BranchToken>) -> Receipt {
    if let Some(token) = activate {
        store
            .local_client()
            .submit_branch_input(
                id,
                token.clone(),
                BranchInput::Send {
                    target_id: target.into(),
                    text: id.into(),
                },
            )
            .await
            .unwrap()
    } else {
        store
            .execute(
                id,
                Command::Send {
                    target_id: target.into(),
                    source_id: None,
                    text: id.into(),
                },
            )
            .await
            .unwrap()
    }
}
async fn resume(store: &Store, token: &BranchToken) {
    store
        .local_client()
        .submit_branch_input("resume", token.clone(), BranchInput::Resume)
        .await
        .unwrap();
}
pub(super) async fn settled() {
    tokio::time::sleep(Duration::from_millis(70)).await;
}

#[tokio::test]
async fn ready_accepted_input_rejects_maintenance_without_activating_or_stranding_work() {
    let store = Store::memory().await.unwrap();
    let root = root(&store).await;
    seed(&store, &root, 0, 8).await;
    let token = pause(&store, &root).await;
    send(&store, &root, "accepted-before-compact", None).await;
    let before = serde_json::to_value(store.snapshot(&root).await.unwrap()).unwrap();
    let provider = fake(false, false);
    let (runtime, policy) = native(&store, &root, provider.clone()).await;
    assert!(
        store
            .local_client()
            .compact_conversation("reject", token.clone(), &root, "retain goals")
            .await
            .is_err()
    );
    assert_eq!(
        serde_json::to_value(store.snapshot(&root).await.unwrap()).unwrap(),
        before
    );
    policy.activate();
    settled().await;
    assert!(
        store
            .local_client()
            .conversation(&root)
            .await
            .unwrap()
            .paused
    );
    assert!(provider.requests.lock().unwrap().is_empty());
    assert_no_ordinary(&store, &root).await;
    resume(&store, &token).await;
    state(&store, &root, AgentState::Idle).await;
    settled().await;
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(provider.summaries.load(Ordering::SeqCst), 0);
    assert!(store.snapshot(&root).await.unwrap().mailbox.is_empty());
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn epoch_zero_empty_and_inherited_fork_reject_compaction_and_runtime_stays_usable() {
    let store = Store::memory().await.unwrap();
    let root = root(&store).await;
    let provider = fake(false, false);
    let (runtime, policy) = native(&store, &root, provider.clone()).await;
    let client = store.local_client();
    let token = client.conversation(&root).await.unwrap().token;
    assert!(
        client
            .compact_conversation("empty", token.clone(), &root, "retain goals")
            .await
            .is_err()
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::Idle
    );
    assert_no_ordinary(&store, &root).await;
    send(&store, &root, "fresh-empty-root-input", Some(&token)).await;
    policy.activate();
    state(&store, &root, AgentState::Idle).await;
    // Fill history through actual public Runtime turns; the fork remains inert/epoch zero.
    for n in 0..6 {
        send(&store, &root, &format!("public-history-{n}"), Some(&token)).await;
        state(&store, &root, AgentState::Idle).await;
    }
    let originals = serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap();
    let boundary = store.snapshot(&root).await.unwrap().messages[12].id;
    let fork = client
        .fork_conversation("fork", &token.branch_id, boundary)
        .await
        .unwrap()
        .agent_id;
    let branch = client.snapshot(&fork).await.unwrap().branch_id.unwrap();
    client
        .activate_conversation("activate", token, &branch, ActivationMode::Wait)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if client.conversation(&root).await.unwrap().pending.is_none() {
                break;
            }
            settled().await;
        }
    })
    .await
    .unwrap();
    let token = client.conversation(&root).await.unwrap().token;
    let inherited = serde_json::to_value(store.snapshot(&fork).await.unwrap().messages).unwrap();
    assert!(
        client
            .compact_conversation(
                "fork-compact",
                token.clone(),
                &fork,
                "retain inherited goals"
            )
            .await
            .is_err()
    );
    assert_eq!(
        serde_json::to_value(store.snapshot(&fork).await.unwrap().messages).unwrap(),
        inherited
    );
    assert_no_ordinary(&store, &fork).await;
    assert!(client.conversation(&root).await.unwrap().paused);
    send(&store, &fork, "fresh-fork-input", Some(&token)).await;
    state(&store, &fork, AgentState::Idle).await;
    // The same supervisor must also admit unrelated worker work after both rejections.
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: fork.clone(),
                name: "peer".into(),
                prompt: "unrelated worker".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    state(&store, &child, AgentState::Idle).await;
    assert_eq!(provider.requests.lock().unwrap().len(), 9);
    assert_eq!(provider.summaries.load(Ordering::SeqCst), 0);
    assert_eq!(
        serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
        originals
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn accepted_unstarted_maintenance_reopens_paused_and_needs_explicit_resume() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("owned.db");
    let root;
    {
        let store = Store::open(&path).await.unwrap();
        root = self::root(&store).await;
        seed(&store, &root, 0, 8).await;
        let client = store.local_client();
        let token = client.conversation(&root).await.unwrap().token;
        client
            .compact_conversation("accepted-unstarted", token, &root, "retain goals")
            .await
            .unwrap();
    }
    let store = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(&path).await {
                Ok(store) => break store,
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
    .unwrap();
    let provider = fake(false, false);
    let (runtime, policy) = native(&store, &root, provider.clone()).await;
    settled().await;
    assert_eq!(provider.summaries.load(Ordering::SeqCst), 0);
    assert!(store.invocations(&root, 0, 100).await.unwrap().is_empty());
    let token = store
        .local_client()
        .conversation(&root)
        .await
        .unwrap()
        .token;
    resume(&store, &token).await;
    policy.activate();
    state(&store, &root, AgentState::Idle).await;
    settled().await;
    assert_eq!(provider.summaries.load(Ordering::SeqCst), 1);
    assert!(provider.requests.lock().unwrap().is_empty());
    assert_no_ordinary(&store, &root).await;
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn maintenance_input_ordering_keeps_mail_pending_and_requires_ordinary_activation_exactly_once()
 {
    for fails in [false, true] {
        for paused in [false, true] {
            for arrival in ["before-claim", "during-summary", "after-completion"] {
                for explicit_input in [false, true] {
                    let temp = tempfile::tempdir().unwrap();
                    let path = temp.path().join("owned.db");
                    let store = Store::open(&path).await.unwrap();
                    let root = root(&store).await;
                    seed(&store, &root, 0, 8).await;
                    let token = if paused {
                        pause(&store, &root).await
                    } else {
                        store
                            .local_client()
                            .conversation(&root)
                            .await
                            .unwrap()
                            .token
                    };
                    let original = store.snapshot(&root).await.unwrap().messages;
                    let client = store.local_client();
                    let receipt = client
                        .compact_conversation("focus", token.clone(), &root, "preserve goals")
                        .await
                        .unwrap();
                    let input = format!("accepted-{arrival}-{explicit_input}");
                    if arrival == "before-claim" {
                        send(&store, &root, &input, explicit_input.then_some(&token)).await;
                    }
                    let provider = fake(true, fails);
                    let (runtime, policy) = native(&store, &root, provider.clone()).await;
                    // A maintenance receipt alone must not activate ordinary work,
                    // including when a prior session left its durable paused flag clear.
                    if explicit_input && arrival == "before-claim" {
                        policy.activate();
                    }
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        provider.gate.as_ref().unwrap().0.acquire(),
                    )
                    .await
                    .unwrap()
                    .unwrap()
                    .forget();
                    let db = rusqlite::Connection::open_with_flags(
                        &path,
                        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                    )
                    .unwrap();
                    let maintenance: String = db
                        .query_row("SELECT active_run FROM agents WHERE id=?1", [&root], |r| {
                            r.get(0)
                        })
                        .unwrap();
                    assert_eq!(
                        db.query_row(
                            "SELECT count(*) FROM mail WHERE run_id=?1",
                            [&maintenance],
                            |r| r.get::<_, i64>(0)
                        )
                        .unwrap(),
                        0
                    );
                    assert_eq!(
                        client
                            .compact_conversation("focus", token.clone(), &root, "preserve goals")
                            .await
                            .unwrap()
                            .event_id,
                        receipt.event_id
                    );
                    assert!(
                        client
                            .compact_conversation(
                                "other-focus",
                                token.clone(),
                                &root,
                                "preserve goals"
                            )
                            .await
                            .is_err()
                    );
                    assert!(
                        client
                            .compact_conversation("focus", token.clone(), &root, "changed")
                            .await
                            .is_err()
                    );
                    if arrival == "during-summary" {
                        send(&store, &root, &input, explicit_input.then_some(&token)).await;
                        if explicit_input {
                            policy.activate();
                        }
                    }
                    assert_no_ordinary(&store, &root).await;
                    provider.gate.as_ref().unwrap().1.add_permits(1);
                    tokio::time::timeout(Duration::from_secs(5), async {
                        loop {
                            if store.events(0, 1000).await.unwrap().iter().any(|e| {
                                e.kind
                                    == if fails {
                                        "context_maintenance_failed"
                                    } else {
                                        "context_maintenance_completed"
                                    }
                            }) {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    })
                    .await
                    .unwrap();
                    if arrival == "after-completion" {
                        send(&store, &root, &input, explicit_input.then_some(&token)).await;
                        if explicit_input {
                            policy.activate();
                        }
                    }
                    // Same-key retries cannot schedule another summary after completion.
                    assert_eq!(
                        client
                            .compact_conversation("focus", token.clone(), &root, "preserve goals")
                            .await
                            .unwrap()
                            .event_id,
                        receipt.event_id
                    );
                    if !explicit_input {
                        settled().await;
                        assert_eq!(client.conversation(&root).await.unwrap().paused, paused);
                        assert_eq!(
                            store.snapshot(&root).await.unwrap().agent.state,
                            AgentState::Ready
                        );
                        assert!(provider.requests.lock().unwrap().is_empty());
                        assert_eq!(
                            store
                                .snapshot(&root)
                                .await
                                .unwrap()
                                .mailbox
                                .iter()
                                .filter(|m| m.content == input)
                                .count(),
                            1
                        );
                        assert_no_ordinary(&store, &root).await;
                        resume(&store, &token).await;
                        policy.activate();
                    }
                    state(&store, &root, AgentState::Idle).await;
                    settled().await;
                    runtime.shutdown().await.unwrap();
                    let requests = provider.requests.lock().unwrap().clone();
                    assert_eq!(requests.len(), 1, "{arrival}/{explicit_input}");
                    assert_eq!(
                        requests[0]
                            .context
                            .iter()
                            .filter(|m| m.text.contains(&input))
                            .count(),
                        1
                    );
                    assert_eq!(provider.summaries.load(Ordering::SeqCst), 1);
                    let mail: (String, String, i64) = db.query_row("SELECT status,run_id,triggering FROM mail WHERE target_id=?1 AND content=?2", rusqlite::params![root,input], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
                    assert_eq!(mail.0, "consumed");
                    assert_ne!(mail.1, maintenance);
                    assert_eq!(mail.2, 1);
                    assert_eq!(mail.1, requests[0].run_id);
                    assert_eq!(
                        db.query_row(
                            "SELECT count(*) FROM task_results WHERE run_id=?1",
                            [&maintenance],
                            |r| r.get::<_, i64>(0)
                        )
                        .unwrap(),
                        0
                    );
                    assert_eq!(
                        db.query_row(
                            "SELECT count(*) FROM native_run_contexts WHERE run_id=?1",
                            [&maintenance],
                            |r| r.get::<_, i64>(0)
                        )
                        .unwrap(),
                        0
                    );
                    assert_eq!(
                        serde_json::to_value(
                            &store.snapshot(&root).await.unwrap().messages[..original.len()]
                        )
                        .unwrap(),
                        serde_json::to_value(original).unwrap()
                    );
                    let summary = store.selected_context_summary(&root).await.unwrap();
                    assert_eq!(
                        store.context_maintenance_failed(&root).await.unwrap(),
                        fails
                    );
                    if fails {
                        assert!(summary.is_none());
                        let ledger = store.invocations(&root, 0, 100).await.unwrap();
                        assert!(ledger.iter().any(|i| i.intent.id.starts_with("compact:")
                            && i.state == InvocationState::Unknown
                            && i.provider_turn.as_ref().unwrap().error.is_some()));
                    } else {
                        let summary = summary.unwrap();
                        assert_eq!(summary.metadata.model, provider.selection());
                        assert_eq!(summary.metadata.usage.unwrap().total_tokens, Some(120));
                    }
                    assert_eq!(db.query_row("SELECT count(*) FROM mail_origins o JOIN mail m ON m.id=o.mail_id WHERE m.target_id=?1 AND m.content=?2 AND o.target_epoch=9", rusqlite::params![root,input], |r| r.get::<_, i64>(0)).unwrap(), 1);
                }
            }
        }
    }
}
