//! Real adapter barriers; hooks exist only in this crate's test build.
use super::writer_tests::parked_wait_fixture;
use super::*;
use demi_core::{
    AgentState, Command, EffectClass, InvocationIntent, InvocationState, ProposedToolCall,
    ProviderResponse, ProviderUsage, Resolution, Runtime, RuntimeConfig,
};
use std::{fs, sync::Arc, time::Duration};
use tokio::time::{sleep, timeout};

fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(2),
    }
}
fn provider() -> Arc<dyn demi_core::Provider> {
    Arc::new(demi_core::ScriptedProvider::new(Duration::from_millis(1)))
}
fn host(hooks: WriteHooks) -> Arc<ApprovedFileWriteHost> {
    Arc::new(ApprovedFileWriteHost {
        hooks: std::sync::Mutex::new(Some(hooks)),
    })
}
async fn until_unknown(store: &Store, id: &str) {
    timeout(Duration::from_secs(5), async {
        while store.approval(id).await.unwrap().invocation_state != InvocationState::Unknown {
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
async fn next_runtime(store: &Store) -> Runtime {
    timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(runtime) = Runtime::start(store.clone(), provider(), config()).await {
                return runtime;
            }
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap()
}
// A second real proposal in the same Store proves supervisor root capacity remains
// occupied even after the first run's durable database admission has been fenced.
pub(super) async fn second_wait(store: &Store, original: &ApprovalRequest) -> ApprovalRequest {
    let agent = store
        .execute(
            "create-second",
            Command::CreateRoot {
                name: "second".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "send-second",
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "work".into(),
            },
        )
        .await
        .unwrap();
    store
        .set_effect_grant(&agent, EffectKind::Write, Some(&original.scope))
        .await
        .unwrap();
    let (work, auth) = store.claim_authorized(&agent).await.unwrap().unwrap();
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: "provider second".into(),
                run_id: work.run_id,
                agent_id: agent,
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "fixture".into(),
                target: "offline".into(),
                scope: "provider".into(),
                policy: "explicit".into(),
                operation_fingerprint: "provider second".into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(demi_core::ProviderSelection {
                provider: "fixture".into(),
                model: "offline".into(),
            }),
        )
        .await
        .unwrap();
    assert!(store.start_invocation("provider second").await.unwrap());
    let parked = model::park_proposal(
        store,
        &auth,
        "provider second",
        ProviderResponse {
            text: "proposal".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![ProposedToolCall {
                id: "second call".into(),
                name: OPERATION.into(),
                arguments_json: r#"{"path":"file","replacement":"after"}"#.into(),
            }],
        },
        &original.scope,
        "second effect",
    )
    .await
    .unwrap();
    store
        .approve_parked_approval(&parked.approval.request)
        .await
        .unwrap();
    parked.approval.request
}

#[tokio::test(flavor = "current_thread")]
async fn real_runtime_fences_keep_capacity_and_lease_through_off_executor_cleanup() {
    for scenario in ["cancel", "revoke", "shutdown", "drop"] {
        let (_dir, root, store, agent, request) = parked_wait_fixture().await;
        let second = second_wait(&store, &request).await;
        let (staged_tx, staged_rx) = tokio::sync::oneshot::channel();
        let (stage_release_tx, stage_release_rx) = tokio::sync::oneshot::channel();
        let (cleanup_tx, cleanup_rx) = std::sync::mpsc::channel();
        let (cleanup_release_tx, cleanup_release_rx) = std::sync::mpsc::channel();
        let h = host(WriteHooks {
            after_stage: Some(Box::pin(async move {
                staged_tx.send(()).unwrap();
                stage_release_rx.await.unwrap();
            })),
            on_cleanup: Some(Box::new(move || {
                let _ = cleanup_tx.send(());
                let _ = cleanup_release_rx.recv();
            })),
            ..WriteHooks::default()
        });
        let mut runtime = Some(
            Runtime::start_with_approved_writes(store.clone(), provider(), config(), h)
                .await
                .unwrap(),
        );
        assert!(
            runtime
                .as_ref()
                .unwrap()
                .dispatch_approved_write(request.clone())
                .await
                .unwrap()
        );
        timeout(Duration::from_secs(5), staged_rx)
            .await
            .unwrap()
            .unwrap();
        let mut shutdown = None;
        match scenario {
            "cancel" => {
                store
                    .execute(
                        "cancel",
                        Command::Cancel {
                            target_id: agent.clone(),
                        },
                    )
                    .await
                    .unwrap();
            }
            "revoke" => {
                store
                    .set_effect_grant(&agent, EffectKind::Write, None)
                    .await
                    .unwrap();
            }
            "shutdown" => {
                shutdown = Some(tokio::spawn(runtime.take().unwrap().shutdown()));
            }
            "drop" => {
                drop(runtime.take());
            }
            _ => unreachable!(),
        }
        until_unknown(&store, &request.invocation_id).await;
        if let Some(runtime) = &runtime {
            assert!(
                !runtime
                    .dispatch_approved_write(second.clone())
                    .await
                    .unwrap()
            );
        }
        assert!(
            Runtime::start(store.clone(), provider(), config())
                .await
                .is_err()
        );
        // A watchdog releases even a regressed executor-blocking destructor. Its
        // gated task can progress only after cleanup has actually begun.
        let (progress_gate_tx, progress_gate_rx) = tokio::sync::oneshot::channel();
        let (progress_tx, progress_rx) = std::sync::mpsc::channel();
        tokio::spawn(async move {
            progress_gate_rx.await.unwrap();
            progress_tx.send(()).unwrap();
        });
        let (observed_tx, observed_rx) = tokio::sync::oneshot::channel();
        let (release_watch_tx, release_watch_rx) = std::sync::mpsc::channel();
        let watched_root = root.clone();
        let watchdog = std::thread::spawn(move || {
            let entered = cleanup_rx.recv_timeout(Duration::from_secs(5)).is_ok();
            let unchanged = fs::read(watched_root.join("file")).unwrap() == b"before";
            let staged = fs::read_dir(&watched_root).unwrap().count() == 2;
            let _ = progress_gate_tx.send(());
            let progressed = progress_rx.recv_timeout(Duration::from_secs(2)).is_ok();
            let _ = observed_tx.send((entered, unchanged, staged, progressed));
            let _ = release_watch_rx.recv_timeout(Duration::from_secs(5));
            let _ = cleanup_release_tx.send(());
        });
        stage_release_tx.send(()).unwrap();
        let observed = timeout(Duration::from_secs(10), observed_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(observed, (true, true, true, true), "{scenario}");
        assert!(
            Runtime::start(store.clone(), provider(), config())
                .await
                .is_err()
        );
        if let Some(runtime) = &runtime {
            assert!(!runtime.dispatch_approved_write(second).await.unwrap());
        }
        if let Some(shutdown) = &shutdown {
            assert!(!shutdown.is_finished());
        }
        release_watch_tx.send(()).unwrap();
        watchdog.join().unwrap();
        if let Some(runtime) = runtime {
            runtime.shutdown().await.unwrap();
        }
        if let Some(shutdown) = shutdown {
            timeout(Duration::from_secs(5), shutdown)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
        next_runtime(&store).await.shutdown().await.unwrap();
        assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert!(
            store
                .parked_approval(&request.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
        assert_eq!(
            store
                .approval("second effect")
                .await
                .unwrap()
                .invocation_state,
            InvocationState::Intent
        );
    }
}

#[tokio::test]
async fn real_runtime_handoff_errors_join_delayed_cleanup_before_finalization() {
    for panic in [false, true] {
        let (_dir, root, store, _agent, request) = parked_wait_fixture().await;
        let second = second_wait(&store, &request).await;
        let (cleanup_tx, cleanup_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let runtime = Runtime::start_with_approved_writes(
            store.clone(),
            provider(),
            config(),
            host(WriteHooks {
                before_handoff: Some(Box::new(move || {
                    assert!(!panic, "injected stage panic");
                    anyhow::bail!("injected handoff failure")
                })),
                on_cleanup: Some(Box::new(move || {
                    // This destructor can run during the injected panic. Do not
                    // double-panic if the test itself fails and drops its sender.
                    let _ = cleanup_tx.send(());
                    let _ = release_rx.recv();
                })),
                ..WriteHooks::default()
            }),
        )
        .await
        .unwrap();
        assert!(
            runtime
                .dispatch_approved_write(request.clone())
                .await
                .unwrap()
        );
        timeout(Duration::from_secs(5), cleanup_rx)
            .await
            .unwrap()
            .unwrap();
        // Force supervisor commands/ticks while the stage-ready receiver is closed.
        assert!(!runtime.dispatch_approved_write(second).await.unwrap());
        assert_eq!(
            store
                .approval(&request.invocation_id)
                .await
                .unwrap()
                .invocation_state,
            InvocationState::Started
        );
        let shutdown = tokio::spawn(runtime.shutdown());
        until_unknown(&store, &request.invocation_id).await;
        assert!(!shutdown.is_finished());
        assert!(
            Runtime::start(store.clone(), provider(), config())
                .await
                .is_err()
        );
        release_tx.send(()).unwrap();
        timeout(Duration::from_secs(5), shutdown)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert!(
            store
                .parked_approval(&request.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
    }
}

#[tokio::test]
async fn dropping_dispatch_caller_does_not_drop_runtime_owned_real_write() {
    let (_dir, root, store, agent, request) = parked_wait_fixture().await;
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let runtime = Arc::new(
        Runtime::start_with_approved_writes(
            store.clone(),
            provider(),
            config(),
            host(WriteHooks {
                before_rename: Some(Box::new(move || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })),
                ..WriteHooks::default()
            }),
        )
        .await
        .unwrap(),
    );
    let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
    let caller = tokio::spawn({
        let runtime = runtime.clone();
        let request = request.clone();
        async move {
            assert!(runtime.dispatch_approved_write(request).await.unwrap());
            accepted_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        }
    });
    timeout(Duration::from_secs(5), entered_rx)
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(5), accepted_rx)
        .await
        .unwrap()
        .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    // The last Runtime handle remains live here, unlike the Runtime-drop case.
    assert_eq!(
        store
            .approval(&request.invocation_id)
            .await
            .unwrap()
            .invocation_state,
        InvocationState::Started
    );
    release_tx.send(()).unwrap();
    timeout(Duration::from_secs(5), async {
        while store.snapshot(&agent).await.unwrap().agent.state != AgentState::Idle {
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fs::read(root.join("file")).unwrap(), b"after");
    assert_eq!(
        store
            .parked_approval(&request.invocation_id)
            .await
            .unwrap()
            .result
            .as_deref(),
        Some(r#"{"ok":true}"#)
    );
    Arc::try_unwrap(runtime)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}

#[tokio::test]
async fn real_runtime_late_rename_and_post_effect_fence_preserve_success_evidence_only() {
    for after_effect in [false, true] {
        let (_dir, root, store, agent, request) = parked_wait_fixture().await;
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let hooks = if after_effect {
            WriteHooks {
                after_effect: Some(Box::pin(async move {
                    entered_tx.send(()).unwrap();
                    tokio::task::spawn_blocking(move || release_rx.recv().unwrap())
                        .await
                        .unwrap();
                })),
                ..WriteHooks::default()
            }
        } else {
            WriteHooks {
                before_rename: Some(Box::new(move || {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })),
                ..WriteHooks::default()
            }
        };
        let runtime =
            Runtime::start_with_approved_writes(store.clone(), provider(), config(), host(hooks))
                .await
                .unwrap();
        assert!(
            runtime
                .dispatch_approved_write(request.clone())
                .await
                .unwrap()
        );
        timeout(Duration::from_secs(5), entered_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            fs::read(root.join("file")).unwrap(),
            if after_effect {
                b"after".as_slice()
            } else {
                b"before".as_slice()
            }
        );
        store
            .execute(
                "cancel",
                Command::Cancel {
                    target_id: agent.clone(),
                },
            )
            .await
            .unwrap();
        // The durable fence must not suppress a later observed real success.
        let entries = store.invocations(&agent, 0, 100).await.unwrap();
        assert!(
            entries.iter().any(
                |e| e.intent.id == request.invocation_id && e.state == InvocationState::Unknown
            )
        );
        let shutdown = tokio::spawn(runtime.shutdown());
        assert!(
            Runtime::start(store.clone(), provider(), config())
                .await
                .is_err()
        );
        release_tx.send(()).unwrap();
        timeout(Duration::from_secs(5), shutdown)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(root.join("file")).unwrap(), b"after");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        let row = store
            .invocations(&agent, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.intent.id == request.invocation_id)
            .unwrap();
        assert_eq!(row.state, InvocationState::Unknown);
        assert!(
            row.evidence
                .as_deref()
                .is_some_and(|e| e.starts_with("late successful"))
        );
        assert!(
            store
                .parked_approval(&request.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
        assert_eq!(
            store.snapshot(&agent).await.unwrap().agent.state,
            AgentState::Cancelled
        );
        for resolution in [Resolution::Failed, Resolution::NotStarted] {
            assert!(
                store
                    .reconcile_invocation(&request.invocation_id, resolution, "contradicts rename")
                    .await
                    .is_err()
            );
        }
    }
}
