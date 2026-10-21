use super::{
    maintenance_activation::{activated, entered, open, pending, target},
    maintenance_compaction::{native, root, settled},
    *,
};
use conversation::{ActivationMode, BranchInput};

#[tokio::test]
async fn focused_shutdown_and_drop_join_gated_summary_even_when_durable_fencing_fails() {
    for dropped in [false, true] {
        for failed_fence in [false, true] {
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
            let (runtime, _) = native(&store, &root, provider.clone()).await;
            entered(&provider).await;
            let fault = tokio_rusqlite::Connection::open(&path).await.unwrap();
            if failed_fence {
                fault.call(|db|db.execute_batch("CREATE TRIGGER deny_fence BEFORE INSERT ON events WHEN new.kind='interrupted' BEGIN SELECT RAISE(ABORT,'injected context fence failure'); END;")).await.unwrap();
            }
            let shutdown = if dropped {
                drop(runtime);
                None
            } else {
                Some(tokio::spawn(runtime.shutdown()))
            };
            settled().await;
            if let Some(shutdown) = &shutdown {
                assert!(!shutdown.is_finished());
            }
            // The lease and actual preparation remain retained; Store stays responsive.
            assert!(
                Runtime::start(store.clone(), fake(false, false), RuntimeConfig::default())
                    .await
                    .is_err()
            );
            assert!(provider.requests.lock().unwrap().is_empty());
            client
                .activate_conversation(
                    "stop",
                    token.clone(),
                    &token.branch_id,
                    ActivationMode::Stop,
                )
                .await
                .unwrap();
            pending(&store, &root, &token).await;
            provider.gate.as_ref().unwrap().1.add_permits(1);
            if let Some(shutdown) = shutdown {
                let result = tokio::time::timeout(Duration::from_secs(5), shutdown)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(result.is_err(), failed_fence);
            }
            if failed_fence {
                fault
                    .call(|db| db.execute_batch("DROP TRIGGER deny_fence"))
                    .await
                    .unwrap();
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if store.progress_conversation_activation().await.unwrap() == 1 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            assert!(
                store
                    .selected_context_summary(&root)
                    .await
                    .unwrap()
                    .is_none()
            );
            let summary = store
                .invocations(&root, 0, 100)
                .await
                .unwrap()
                .pop()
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
            assert_no_ordinary(&store, &root).await;
            let runtime =
                Runtime::start(store.clone(), fake(false, false), RuntimeConfig::default())
                    .await
                    .unwrap();
            runtime.shutdown().await.unwrap();
        }
    }
}

// A separate gate for each real preparation lets the supervisor fail publication
// for one joined worker while retaining another, rather than faking a worker task.
struct Split {
    root: String,
    foreground: Arc<Fake>,
    worker: Arc<Fake>,
    panic: bool,
}
#[async_trait]
impl Provider for Split {
    fn selection(&self) -> Option<ProviderSelection> {
        self.foreground.selection()
    }
    fn context_budget_bytes(&self, s: &ProviderSelection) -> usize {
        self.foreground.context_budget_bytes(s)
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        panic!("no ordinary turn")
    }
    async fn summarize(
        &self,
        w: Work,
        r: ProviderRequest,
        p: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<ProviderResponse, ProviderFailure> {
        let foreground = w.agent.id == self.root;
        let result = if foreground {
            self.foreground.summarize(w, r, p).await
        } else {
            self.worker.summarize(w, r, p).await
        };
        if foreground && self.panic {
            panic!("fixture summary panic after gate");
        }
        result
    }
}

#[tokio::test]
async fn focused_join_releases_own_hold_on_panic_or_failed_publication_before_other_summary_joins()
{
    for panic in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("owned.db");
        let store = Store::open(&path).await.unwrap();
        let root = root(&store).await;
        seed(&store, &root, 0, 8).await;
        let worker = target(&store, &root, true).await;
        let client = store.local_client();
        let token = client.conversation(&root).await.unwrap().token;
        client
            .compact_conversation("root-compact", token.clone(), &root, "retain root")
            .await
            .unwrap();
        client
            .compact_conversation("worker-compact", token.clone(), &worker, "retain worker")
            .await
            .unwrap();
        let foreground = fake(true, false);
        let child = fake(true, false);
        let provider = Arc::new(Split {
            root: root.clone(),
            foreground: foreground.clone(),
            worker: child.clone(),
            panic,
        });
        let (runtime, _) = native(&store, &root, provider).await;
        entered(&foreground).await;
        entered(&child).await;
        let fault = tokio_rusqlite::Connection::open(&path).await.unwrap();
        if !panic {
            let root = root.clone();
            fault.call(move |db|db.execute_batch(&format!("CREATE TRIGGER deny_finalization BEFORE INSERT ON events WHEN new.agent_id='{root}' AND new.kind IN ('context_maintenance_completed','interrupted') BEGIN SELECT RAISE(ABORT,'injected context publication failure'); END;"))).await.unwrap();
        }
        foreground.gate.as_ref().unwrap().1.add_permits(1);
        if panic {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if store.context_maintenance_failed(&root).await.unwrap() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        } else {
            // The other real preparation is interrupted only AFTER handle_join
            // reports failed publication/fallback. This is not a sleep-based guess
            // that the first worker has joined. Keep both root writes denied.
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if store.snapshot(&worker).await.unwrap().agent.state
                        == AgentState::NeedsAttention
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            store
                .execute(
                    "cancel-root",
                    Command::Cancel {
                        target_id: root.clone(),
                    },
                )
                .await
                .unwrap();
        }
        let peer = store
            .execute(
                "peer",
                Command::CreateRoot {
                    name: "independent root".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        store
            .execute(
                "peer-input",
                Command::Send {
                    target_id: peer.clone(),
                    source_id: None,
                    text: "fresh task".into(),
                },
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if store.claim(&peer).await.unwrap().is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("joined context hold leaked while another real summary is gated");
        if !panic {
            fault
                .call(|db| db.execute_batch("DROP TRIGGER deny_finalization"))
                .await
                .unwrap();
        }
        let shutdown = tokio::spawn(runtime.shutdown());
        settled().await;
        assert!(!shutdown.is_finished());
        child.gate.as_ref().unwrap().1.add_permits(1);
        let result = tokio::time::timeout(Duration::from_secs(5), shutdown)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.is_err(), !panic);
        assert_no_ordinary(&store, &root).await;
        assert_no_ordinary(&store, &worker).await;
        let db = tokio_rusqlite::rusqlite::Connection::open_with_flags(
            &path,
            tokio_rusqlite::rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM native_run_contexts", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn focused_accepted_worker_maintenance_does_not_require_blocked_native_execution_authority() {
    use managed_workspace::{
        DirectoryIdentity, ManagedRepository, WorkspaceAction, WorkspaceOperation,
    };
    use native_policy::{NativeRole, NativeTaskContext};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("owned.db");
    let store = Store::open(&path).await.unwrap();
    let root = root(&store).await;
    seed(&store, &root, 0, 8).await;
    let worker = target(&store, &root, true).await;
    let client = store.local_client();
    let token = client.conversation(&root).await.unwrap().token;
    // Private same-version historical Unknown fixture, matching the existing
    // recovery fixtures. No jj/OS work, native authority, reset or fake worker.
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let (id, branch) = (root.clone(), token.branch_id.clone());
    let old=db.call(move|db|->tokio_rusqlite::rusqlite::Result<String>{
        let run:String=db.query_row("SELECT id FROM runs WHERE agent_id=?1 ORDER BY rowid DESC LIMIT 1",[&id],|r|r.get(0))?;
        let repository=ManagedRepository{root:"/fake/cwd".into(),store:"/fake/cwd/.jj/repo".into(),identity:DirectoryIdentity{device:1,inode:2}};
        let intent=InvocationIntent{id:"old-managed-unknown".into(),run_id:run.clone(),agent_id:id.clone(),generation:0,class:EffectClass::Unsafe,version:"ordinary-native-v1".into(),target:"jj_workspace".into(),scope:id.clone(),policy:"fixture".into(),operation_fingerprint:"old-managed-unknown".into(),recipient_key:None,retry_of:None};
        db.execute("INSERT INTO invocations(id,run_id,agent_id,generation,intent,state) VALUES('old-managed-unknown',?1,?2,0,?3,'unknown')",tokio_rusqlite::rusqlite::params![run,id,serde_json::to_string(&intent).unwrap()])?;
        let op=WorkspaceOperation{invocation_id:"old-managed-unknown".into(),origin:NativeTaskContext{root_id:id.clone(),branch_id:branch,activation_epoch:0,agent_id:id,run_id:run,generation:0,task_epoch:8,task_attempt:1,role:NativeRole::Worker,execution:tasks::TaskExecution{cwd:"/fake/cwd".into()}},repository:repository.clone(),action:WorkspaceAction::Collect{workspace_id:"old-workspace".into(),validation:"retained fixture evidence".into()},state:"unknown".into(),observations:vec![]};
        let old=serde_json::to_string(&op).unwrap();
        db.execute("INSERT INTO managed_jj_repositories VALUES('owned-repo',?1,'old-managed-unknown')",[serde_json::to_string(&repository).unwrap()])?;
        db.execute("INSERT INTO managed_jj_operations VALUES('old-managed-unknown','owned-repo',?1)",[&old])?;
        Ok(old)
    }).await.unwrap();
    // Pin the worker under that blocked repository before explicit maintenance.
    let (id, old_execution) = (
        worker.clone(),
        serde_json::to_string(&tasks::TaskExecution {
            cwd: "/fake/cwd".into(),
        })
        .unwrap(),
    );
    db.call(move|db|db.execute("INSERT OR REPLACE INTO task_executions SELECT id,task_epoch,?2 FROM agents WHERE id=?1",tokio_rusqlite::rusqlite::params![id,old_execution])).await.unwrap();
    client
        .compact_conversation("compact", token.clone(), &worker, "retain goals")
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
    let provider = fake(true, false);
    let (runtime, _) = native(&store, &root, provider.clone()).await;
    entered(&provider).await;
    pending(&store, &root, &token).await;
    provider.gate.as_ref().unwrap().1.add_permits(1);
    let next = activated(&store, &root).await;
    assert_no_ordinary(&store, &worker).await;
    assert!(provider.requests.lock().unwrap().is_empty());
    let retained=db.call(|db|db.query_row("SELECT record FROM managed_jj_operations WHERE invocation_id='old-managed-unknown'",[],|r|r.get::<_,String>(0))).await.unwrap();
    assert_eq!(retained, old);
    assert_eq!(
        store
            .invocations(&root, 0, 100)
            .await
            .unwrap()
            .pop()
            .unwrap()
            .state,
        InvocationState::Unknown
    );
    // Draining maintenance must NOT authorize native work in the blocked cwd.
    client
        .submit_branch_input(
            "new-worker-input",
            next,
            BranchInput::Send {
                target_id: worker.clone(),
                text: "ordinary work remains blocked by the old lease".into(),
            },
        )
        .await
        .unwrap();
    assert!(store.claim(&worker).await.unwrap().is_none());
    let lease = db
        .call(|db| {
            db.query_row(
                "SELECT lease FROM managed_jj_repositories WHERE repository='owned-repo'",
                [],
                |r| r.get::<_, String>(0),
            )
        })
        .await
        .unwrap();
    assert_eq!(lease, "old-managed-unknown");
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn focused_capacity_delayed_accepted_worker_drains_under_wait_without_new_work() {
    let store = Store::memory().await.unwrap();
    let root = root(&store).await;
    seed(&store, &root, 0, 8).await;
    let first = target(&store, &root, true).await;
    let second = store
        .execute(
            "second",
            Command::Spawn {
                parent_id: root.clone(),
                name: "second".into(),
                prompt: "completed".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let w = store.claim(&second).await.unwrap().unwrap();
    store.finish(&w, "done", false).await.unwrap();
    seed(&store, &second, 200, 8).await;
    let client = store.local_client();
    let token = client.conversation(&root).await.unwrap().token;
    client
        .compact_conversation("first", token.clone(), &first, "retain first")
        .await
        .unwrap();
    let provider = fake(true, false);
    let policy = store
        .native_policy(
            &root,
            native_tools(),
            tasks::TaskExecution {
                cwd: "/fake/cwd".into(),
            },
        )
        .await
        .unwrap();
    store
        .configure_worker_limits(
            &policy,
            tasks::WorkerLimits {
                concurrent: 1,
                fanout: 4,
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider.clone(),
        RuntimeConfig {
            poll_interval: Duration::from_millis(5),
            ..Default::default()
        },
        policy,
        Arc::new(NoTools),
    )
    .await
    .unwrap();
    entered(&provider).await;
    client
        .compact_conversation("second", token.clone(), &second, "retain second")
        .await
        .unwrap();
    settled().await;
    assert_eq!(
        store.snapshot(&second).await.unwrap().agent.state,
        AgentState::Ready
    );
    client
        .activate_conversation(
            "wait",
            token.clone(),
            &token.branch_id,
            ActivationMode::Wait,
        )
        .await
        .unwrap();
    pending(&store, &root, &token).await;
    provider.gate.as_ref().unwrap().1.add_permits(1);
    entered(&provider).await;
    pending(&store, &root, &token).await;
    assert_eq!(
        store.snapshot(&first).await.unwrap().agent.state,
        AgentState::Idle
    );
    assert!(
        client
            .compact_conversation("new", token.clone(), &first, "not accepted before Wait")
            .await
            .is_err()
    );
    provider.gate.as_ref().unwrap().1.add_permits(1);
    activated(&store, &root).await;
    assert_eq!(provider.summaries.load(Ordering::SeqCst), 2);
    assert!(provider.requests.lock().unwrap().is_empty());
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn focused_fenced_preparation_keeps_store_admission_until_join_not_cancelled_state() {
    for worker in [false, true] {
        let store = Store::memory().await.unwrap();
        let root = root(&store).await;
        seed(&store, &root, 0, 8).await;
        let target = target(&store, &root, worker).await;
        let peer = if worker {
            store
                .execute(
                    "peer",
                    Command::Spawn {
                        parent_id: root.clone(),
                        name: "waiting peer".into(),
                        prompt: "accepted peer task".into(),
                    },
                )
                .await
                .unwrap()
                .agent_id
        } else {
            let peer = store
                .execute(
                    "peer",
                    Command::CreateRoot {
                        name: "independent root".into(),
                    },
                )
                .await
                .unwrap()
                .agent_id;
            store
                .execute(
                    "peer-input",
                    Command::Send {
                        target_id: peer.clone(),
                        source_id: None,
                        text: "accepted peer task".into(),
                    },
                )
                .await
                .unwrap();
            peer
        };
        let client = store.local_client();
        let token = client.conversation(&root).await.unwrap().token;
        client
            .compact_conversation("compact", token.clone(), &target, "retain goals")
            .await
            .unwrap();
        let provider = fake(true, false);
        let policy = store
            .native_policy(
                &root,
                native_tools(),
                tasks::TaskExecution {
                    cwd: "/fake/cwd".into(),
                },
            )
            .await
            .unwrap();
        store
            .configure_worker_limits(
                &policy,
                tasks::WorkerLimits {
                    concurrent: 1,
                    fanout: 4,
                },
            )
            .await
            .unwrap();
        let runtime = Runtime::start_with_native_policy(
            store.clone(),
            provider.clone(),
            RuntimeConfig {
                poll_interval: Duration::from_millis(5),
                ..Default::default()
            },
            policy.clone(),
            Arc::new(NoTools),
        )
        .await
        .unwrap();
        entered(&provider).await;
        store
            .execute(
                "cancel",
                Command::Cancel {
                    target_id: target.clone(),
                },
            )
            .await
            .unwrap();
        settled().await;
        assert!(
            store.claim(&peer).await.unwrap().is_none(),
            "fenced preparation freed a Store slot before its real join"
        );
        if !worker {
            assert!(
                client
                    .submit_branch_input(
                        "too-early",
                        token.clone(),
                        BranchInput::Send {
                            target_id: root.clone(),
                            text: "fresh input".into()
                        }
                    )
                    .await
                    .is_err()
            );
        }
        provider.gate.as_ref().unwrap().1.add_permits(1);
        let work = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(work) = store.claim(&peer).await.unwrap() {
                    break work;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        store
            .finish(&work, "independent peer completed", false)
            .await
            .unwrap();
        assert!(
            store
                .selected_context_summary(&target)
                .await
                .unwrap()
                .is_none()
        );
        assert_no_ordinary(&store, &target).await;
        if !worker {
            client
                .submit_branch_input(
                    "fresh",
                    token,
                    BranchInput::Send {
                        target_id: root.clone(),
                        text: "fresh explicit input after join".into(),
                    },
                )
                .await
                .unwrap();
            policy.activate();
            state(&store, &root, AgentState::Idle).await;
            settled().await;
            assert_eq!(provider.requests.lock().unwrap().len(), 1);
            assert_eq!(provider.summaries.load(Ordering::SeqCst), 1);
        }
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn focused_stop_before_claim_never_dispatches_and_explicit_continuation_is_fresh() {
    let store = Store::memory().await.unwrap();
    let root = root(&store).await;
    seed(&store, &root, 0, 8).await;
    let client = store.local_client();
    let token = client.conversation(&root).await.unwrap().token;
    client
        .compact_conversation("compact", token.clone(), &root, "retain goals")
        .await
        .unwrap();
    client
        .activate_conversation(
            "stop",
            token.clone(),
            &token.branch_id,
            ActivationMode::Stop,
        )
        .await
        .unwrap();
    let provider = fake(false, false);
    let (runtime, policy) = native(&store, &root, provider.clone()).await;
    let token = activated(&store, &root).await;
    settled().await;
    assert_eq!(provider.summaries.load(Ordering::SeqCst), 0);
    assert!(provider.requests.lock().unwrap().is_empty());
    client
        .submit_branch_input(
            "fresh-input",
            token,
            BranchInput::Send {
                target_id: root.clone(),
                text: "fresh explicit continuation".into(),
            },
        )
        .await
        .unwrap();
    policy.activate();
    state(&store, &root, AgentState::Idle).await;
    settled().await;
    assert_eq!(provider.summaries.load(Ordering::SeqCst), 0);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn focused_interruption_never_attributes_queued_user_task_results_to_maintenance_run() {
    for before_claim in [true, false] {
        for stopped in [false, true] {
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
            if before_claim {
                client
                    .submit_branch_input(
                        "queued",
                        token.clone(),
                        BranchInput::Send {
                            target_id: root.clone(),
                            text: "queued goal never run".into(),
                        },
                    )
                    .await
                    .unwrap();
            }
            let provider = fake(true, false);
            let (runtime, _) = native(&store, &root, provider.clone()).await;
            entered(&provider).await;
            if !before_claim {
                client
                    .submit_branch_input(
                        "queued",
                        token.clone(),
                        BranchInput::Send {
                            target_id: root.clone(),
                            text: "queued goal never run".into(),
                        },
                    )
                    .await
                    .unwrap();
            }
            if stopped {
                client
                    .activate_conversation(
                        "stop",
                        token.clone(),
                        &token.branch_id,
                        ActivationMode::Stop,
                    )
                    .await
                    .unwrap();
                pending(&store, &root, &token).await;
            }
            let shutdown = tokio::spawn(runtime.shutdown());
            settled().await;
            assert!(!shutdown.is_finished());
            provider.gate.as_ref().unwrap().1.add_permits(1);
            tokio::time::timeout(Duration::from_secs(5), shutdown)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let db = tokio_rusqlite::rusqlite::Connection::open_with_flags(
                &path,
                tokio_rusqlite::rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let run:String=db.query_row("SELECT json_extract(payload,'$.run_id') FROM events WHERE kind='context_maintenance_claimed'",[],|r|r.get(0)).unwrap();
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM task_results WHERE run_id=?1",
                    [&run],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0,
                "maintenance interrupted a different queued user task under its own run identity"
            );
            assert_eq!(db.query_row("SELECT count(*) FROM task_results WHERE task_epoch=9 AND run_id IS NULL AND status='cancelled'",[],|r|r.get::<_,i64>(0)).unwrap(),i64::from(stopped),"only explicit Stop cancels the unstarted queued user task, with no invented executing run");
            if !stopped {
                assert_eq!(
                    db.query_row(
                        "SELECT count(*) FROM task_results WHERE task_epoch=9",
                        [],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                    0
                );
            }
            assert_eq!(db.query_row("SELECT count(*) FROM mail m JOIN mail_origins o ON o.mail_id=m.id WHERE m.content='queued goal never run' AND m.status='pending' AND m.run_id IS NULL AND o.target_epoch=9",[],|r|r.get::<_,i64>(0)).unwrap(),1);
            assert_no_ordinary(&store, &root).await;
            assert!(provider.requests.lock().unwrap().is_empty());
        }
    }
}

#[test]
#[ignore = "owned crash helper; invoked only by focused_maintenance_crash_reopens_paused"]
fn focused_maintenance_crash_helper() {
    let path = std::path::PathBuf::from(std::env::var_os("DEMI_MAINTENANCE_CRASH_DB").unwrap());
    let mode = std::env::var("DEMI_MAINTENANCE_CRASH_MODE").unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let store = Store::open(&path).await.unwrap();
            let root = root(&store).await;
            seed(&store, &root, 0, 8).await;
            let client = store.local_client();
            let token = client.conversation(&root).await.unwrap().token;
            client
                .compact_conversation("compact", token.clone(), &root, "retain goals")
                .await
                .unwrap();
            if std::env::var("DEMI_MAINTENANCE_CRASH_QUEUED").as_deref() == Ok("true") {
                client
                    .submit_branch_input(
                        "queued",
                        token.clone(),
                        BranchInput::Send {
                            target_id: root.clone(),
                            text: "queued before maintenance claim and crash".into(),
                        },
                    )
                    .await
                    .unwrap();
            }
            let provider = fake(true, false);
            let mut runtime = None;
            if mode == "active" || mode == "active-pending" {
                runtime = Some(native(&store, &root, provider.clone()).await.0);
                entered(&provider).await;
            }
            if mode.ends_with("pending") {
                client
                    .activate_conversation(
                        "wait",
                        token.clone(),
                        &token.branch_id,
                        ActivationMode::Wait,
                    )
                    .await
                    .unwrap();
            }
            std::fs::write(path.with_extension("ready"), &root).unwrap();
            // Keep the real Runtime and Store alive until the parent SIGKILLs this
            // fixture process. No product agent subprocess or detached fake worker.
            std::future::pending::<()>().await;
            drop(runtime);
        });
}

#[tokio::test]
async fn focused_maintenance_crash_reopens_paused_without_receipt_inferred_liveness_or_drain() {
    for queued in [false, true] {
        for mode in ["unclaimed", "unclaimed-pending", "active", "active-pending"] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("owned.db");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "maintenance_retention::focused_maintenance_crash_helper",
                    "--ignored",
                ])
                .env_clear()
                .env("DEMI_MAINTENANCE_CRASH_DB", &path)
                .env("DEMI_MAINTENANCE_CRASH_MODE", mode)
                .env("DEMI_MAINTENANCE_CRASH_QUEUED", queued.to_string())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let ready = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    assert!(
                        child.try_wait().unwrap().is_none(),
                        "crash helper exited before ready"
                    );
                    if let Ok(root) = std::fs::read_to_string(path.with_extension("ready")) {
                        break root;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            child.kill().unwrap();
            child.wait().unwrap();
            let root = ready.unwrap();
            let store = open(&path).await;
            let before =
                serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap();
            let client = store.local_client();
            let view = client.conversation(&root).await.unwrap();
            let provider = fake(false, false);
            let (runtime, policy) = native(&store, &root, provider.clone()).await;
            settled().await;
            assert_eq!(provider.summaries.load(Ordering::SeqCst), 0);
            assert!(provider.requests.lock().unwrap().is_empty());
            assert_eq!(store.progress_conversation_activation().await.unwrap(), 0);
            assert_eq!(client.conversation(&root).await.unwrap().token, view.token);
            assert_eq!(
                client.conversation(&root).await.unwrap().pending.is_some(),
                mode.ends_with("pending")
            );
            assert!(
                store
                    .selected_context_summary(&root)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
                before
            );
            assert_no_ordinary(&store, &root).await;
            let db = tokio_rusqlite::rusqlite::Connection::open_with_flags(
                &path,
                tokio_rusqlite::rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM task_results WHERE task_epoch=9",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0,
                "crash recovery completed an unstarted user task under maintenance identity"
            );
            assert_eq!(
                store.snapshot(&root).await.unwrap().mailbox.len(),
                usize::from(queued)
            );
            if queued {
                assert_eq!(db.query_row("SELECT count(*) FROM mail m JOIN mail_origins o ON o.mail_id=m.id WHERE m.content='queued before maintenance claim and crash' AND m.status='pending' AND m.run_id IS NULL AND o.target_epoch=9",[],|r|r.get::<_,i64>(0)).unwrap(),1);
            }
            if mode.starts_with("active") {
                let summary = store
                    .invocations(&root, 0, 100)
                    .await
                    .unwrap()
                    .pop()
                    .unwrap();
                assert_eq!(summary.state, InvocationState::Unknown);
                assert_eq!(
                    store.snapshot(&root).await.unwrap().agent.state,
                    AgentState::NeedsAttention
                );
            } else {
                assert!(store.invocations(&root, 0, 100).await.unwrap().is_empty());
                assert!(
                    store.claim(&root).await.unwrap().is_none(),
                    "a durable receipt alone bypassed paused reopen"
                );
            }
            if view.pending.is_some() {
                client
                    .activate_conversation(
                        "cancel",
                        view.token.clone(),
                        &view.token.branch_id,
                        ActivationMode::Cancel,
                    )
                    .await
                    .unwrap();
            }
            if mode.starts_with("unclaimed") {
                client
                    .submit_branch_input("explicit-resume", view.token, BranchInput::Resume)
                    .await
                    .unwrap();
                policy.activate();
                state(&store, &root, AgentState::Idle).await;
                assert_eq!(provider.summaries.load(Ordering::SeqCst), 1);
                assert_eq!(provider.requests.lock().unwrap().len(), usize::from(queued));
            }
            runtime.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn focused_failed_shutdown_never_selects_late_summary_even_without_successful_store_fence() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("owned.db");
    let store = Store::open(&path).await.unwrap();
    let root = root(&store).await;
    seed(&store, &root, 0, 8).await;
    let client = store.local_client();
    let token = client.conversation(&root).await.unwrap().token;
    client
        .compact_conversation("compact", token, &root, "retain goals")
        .await
        .unwrap();
    let provider = fake(true, false);
    let (runtime, _) = native(&store, &root, provider.clone()).await;
    entered(&provider).await;
    let fault = tokio_rusqlite::Connection::open(&path).await.unwrap();
    fault.call(|db|db.execute_batch("CREATE TRIGGER deny_fence BEFORE INSERT ON events WHEN new.kind='interrupted' BEGIN SELECT RAISE(ABORT,'injected shutdown fence denial'); END;")).await.unwrap();
    let shutdown = tokio::spawn(runtime.shutdown());
    settled().await;
    assert!(!shutdown.is_finished());
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::Running
    );
    provider.gate.as_ref().unwrap().1.add_permits(1);
    let error = tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(format!("{error:#}").contains("injected shutdown fence denial"));
    assert!(
        store
            .selected_context_summary(&root)
            .await
            .unwrap()
            .is_none()
    );
    let summary = store
        .invocations(&root, 0, 100)
        .await
        .unwrap()
        .pop()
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
    assert_no_ordinary(&store, &root).await;
    fault
        .call(|db| db.execute_batch("DROP TRIGGER deny_fence"))
        .await
        .unwrap();
    let token = client.conversation(&root).await.unwrap().token;
    client
        .activate_conversation(
            "stop",
            token.clone(),
            &token.branch_id,
            ActivationMode::Stop,
        )
        .await
        .unwrap();
    assert_eq!(
        store.progress_conversation_activation().await.unwrap(),
        1,
        "joined worker hold leaked after failed shutdown fencing"
    );
}

#[tokio::test]
async fn focused_wait_reservation_requires_exact_recorded_epoch_and_attempt() {
    for column in ["task_epoch", "task_attempt"] {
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
        client
            .activate_conversation(
                "wait",
                token.clone(),
                &token.branch_id,
                ActivationMode::Wait,
            )
            .await
            .unwrap();
        let fault = tokio_rusqlite::Connection::open(&path).await.unwrap();
        let sql = format!("UPDATE branch_drain SET {column}={column}+1");
        fault.call(move |db| db.execute_batch(&sql)).await.unwrap();
        let provider = fake(true, false);
        let (runtime, _) = native(&store, &root, provider.clone()).await;
        settled().await;
        assert_eq!(provider.summaries.load(Ordering::SeqCst), 0);
        assert!(store.claim(&root).await.unwrap().is_none());
        pending(&store, &root, &token).await;
        let sql = format!("UPDATE branch_drain SET {column}={column}-1");
        fault.call(move |db| db.execute_batch(&sql)).await.unwrap();
        entered(&provider).await;
        provider.gate.as_ref().unwrap().1.add_permits(1);
        activated(&store, &root).await;
        assert_no_ordinary(&store, &root).await;
        runtime.shutdown().await.unwrap();
    }
}
