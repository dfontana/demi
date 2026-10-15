use super::*;
use std::{fs, time::Duration};

use demi_core::{ApprovalDecision, Command, EffectKind, InvocationState, Resolution};
use tokio::time::timeout;

#[tokio::test]
async fn dropped_writer_records_commit_result_after_cancel_or_caller_drop() {
    for scenario in ["drop", "cancel", "failure"] {
        let cancel = scenario == "cancel";
        let fail = scenario == "failure";
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("file"), b"before").unwrap();
        let store = Store::open(&temp.path().join("db.sqlite")).await.unwrap();
        let reg = registration::register(&store, &root, vec![]).await.unwrap();
        let agent = store
            .execute(
                "create",
                Command::CreateRoot {
                    name: "writer".into(),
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
                    text: "start".into(),
                },
            )
            .await
            .unwrap();
        let (_, authority) = store.claim_authorized(&agent).await.unwrap().unwrap();
        store
            .set_effect_grant(&agent, EffectKind::Write, Some(&reg.scope))
            .await
            .unwrap();
        let request = preflight(
            &store,
            &reg.scope,
            FileReplacement {
                invocation_id: "dropped-writer".into(),
                path: "file".into(),
                replacement: b"after".to_vec(),
            },
        )
        .await
        .unwrap();
        store
            .prepare_approval(&authority, request.clone())
            .await
            .unwrap();
        store
            .decide_approval(
                &authority,
                &request.invocation_id,
                ApprovalDecision::Approved,
            )
            .await
            .unwrap();
        let receipt = store
            .start_approved_effect(&authority, &request)
            .await
            .unwrap()
            .unwrap();
        // The hook is inside the blocking commit after the final root/target
        // check. It proves the caller is dropped while rename is still pending.
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let writer_store = store.clone();
        let caller = tokio::spawn(async move {
            write_approved_with_hook(&writer_store, receipt, move || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                if fail {
                    anyhow::bail!("injected pre-rename failure");
                }
                Ok(())
            })
            .await
        });
        timeout(Duration::from_secs(5), entered_rx)
            .await
            .unwrap()
            .unwrap();
        if cancel {
            store
                .execute(
                    "cancel",
                    Command::Cancel {
                        target_id: agent.clone(),
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                store
                    .approval(&request.invocation_id)
                    .await
                    .unwrap()
                    .invocation_state,
                InvocationState::Unknown
            );
        }
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        release_tx.send(()).unwrap();
        timeout(Duration::from_secs(5), async {
            loop {
                let entry = store.invocations(&agent, 0, 10).await.unwrap().remove(0);
                if cancel {
                    if entry
                        .evidence
                        .as_deref()
                        .is_some_and(|e| e.starts_with("late successful"))
                    {
                        assert_eq!(entry.state, InvocationState::Unknown);
                        break;
                    }
                } else if (fail && entry.state == InvocationState::Unknown)
                    || (!fail && entry.state == InvocationState::Succeeded)
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            fs::read(root.join("file")).unwrap(),
            if fail {
                b"before".as_slice()
            } else {
                b"after".as_slice()
            }
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        if cancel {
            for resolution in [Resolution::Failed, Resolution::NotStarted] {
                assert!(
                    store
                        .reconcile_invocation(
                            &request.invocation_id,
                            resolution,
                            "contradicts commit"
                        )
                        .await
                        .is_err()
                );
            }
        }
    }
}

// Run this on one executor thread: a blocking destructor after the post-stage
// fence would prevent the independent progress task from running. The OS thread
// releases the injected delay even on regression, so the test fails rather than
// leaving a permanently blocked executor (also bound the test process externally).
#[tokio::test(flavor = "current_thread")]
async fn post_stage_fence_cleanup_does_not_block_executor() {
    for scenario in ["cancel", "revoke"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("file"), b"before").unwrap();
        let store = Store::open(&temp.path().join("db.sqlite")).await.unwrap();
        let reg = registration::register(&store, &root, vec![]).await.unwrap();
        let agent = store
            .execute(
                "create",
                Command::CreateRoot {
                    name: "post-stage".into(),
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
                    text: "start".into(),
                },
            )
            .await
            .unwrap();
        let (_, authority) = store.claim_authorized(&agent).await.unwrap().unwrap();
        store
            .set_effect_grant(&agent, EffectKind::Write, Some(&reg.scope))
            .await
            .unwrap();
        let request = preflight(
            &store,
            &reg.scope,
            FileReplacement {
                invocation_id: format!("post-stage-{scenario}"),
                path: "file".into(),
                replacement: b"after".to_vec(),
            },
        )
        .await
        .unwrap();
        store
            .prepare_approval(&authority, request.clone())
            .await
            .unwrap();
        store
            .decide_approval(
                &authority,
                &request.invocation_id,
                ApprovalDecision::Approved,
            )
            .await
            .unwrap();
        let receipt = store
            .start_approved_effect(&authority, &request)
            .await
            .unwrap()
            .unwrap();

        let (staged_tx, staged_rx) = tokio::sync::oneshot::channel();
        let (stage_release_tx, stage_release_rx) = tokio::sync::oneshot::channel();
        let (cleanup_entered_tx, cleanup_entered_rx) = std::sync::mpsc::channel();
        let (cleanup_release_tx, cleanup_release_rx) = std::sync::mpsc::channel();
        let writer_store = store.clone();
        let writer = tokio::spawn(async move {
            write_approved_with_test_barriers(
                &writer_store,
                receipt,
                || Ok(()),
                async move {
                    staged_tx.send(()).unwrap();
                    stage_release_rx.await.unwrap();
                },
                move || {
                    cleanup_entered_tx.send(()).unwrap();
                    cleanup_release_rx.recv().unwrap();
                },
            )
            .await
        });
        timeout(Duration::from_secs(5), staged_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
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
            _ => unreachable!(),
        }
        assert_eq!(
            store
                .approval(&request.invocation_id)
                .await
                .unwrap()
                .invocation_state,
            InvocationState::Unknown
        );

        let (progress_gate_tx, progress_gate_rx) = tokio::sync::oneshot::channel();
        let (progress_tx, progress_rx) = std::sync::mpsc::channel();
        tokio::spawn(async move {
            progress_gate_rx.await.unwrap();
            let _ = progress_tx.send(());
        });
        let (watchdog_tx, watchdog_rx) = tokio::sync::oneshot::channel();
        let watched_root = root.clone();
        let watchdog = std::thread::spawn(move || {
            let entered = cleanup_entered_rx
                .recv_timeout(Duration::from_secs(5))
                .is_ok();
            // Inspect while cleanup is delayed, before the worker can unlink.
            let unchanged = entered && fs::read(watched_root.join("file")).unwrap() == b"before";
            let stage_present = entered && fs::read_dir(&watched_root).unwrap().count() == 2;
            if entered {
                let _ = progress_gate_tx.send(());
            }
            let progressed = entered && progress_rx.recv_timeout(Duration::from_secs(2)).is_ok();
            let _ = cleanup_release_tx.send(()); // release even on a stalled executor
            let _ = watchdog_tx.send((entered, progressed, unchanged, stage_present));
        });
        stage_release_tx.send(()).unwrap();
        let (entered, progressed, unchanged, stage_present) =
            timeout(Duration::from_secs(10), watchdog_rx)
                .await
                .unwrap()
                .unwrap();
        watchdog.join().unwrap();
        assert!(
            entered,
            "post-stage rejection must clean up the staged file"
        );
        assert!(
            unchanged && stage_present,
            "rename ran during denied cleanup"
        );
        assert!(
            progressed,
            "staged cleanup blocked the current-thread executor"
        );
        assert!(
            timeout(Duration::from_secs(5), writer)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(
            store
                .approval(&request.invocation_id)
                .await
                .unwrap()
                .invocation_state,
            InvocationState::Unknown
        );
    }
}

#[tokio::test]
async fn replaced_staging_name_is_not_unlinked_on_failed_commit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), b"before").unwrap();
    let store = Store::open(&temp.path().join("db.sqlite")).await.unwrap();
    let reg = registration::register(&store, &root, vec![]).await.unwrap();
    let request = preflight(
        &store,
        &reg.scope,
        FileReplacement {
            invocation_id: "stage-swapped".into(),
            path: "file".into(),
            replacement: b"after".to_vec(),
        },
    )
    .await
    .unwrap();
    let params = writer_request(&request).unwrap();
    let staged = stage(reg.clone(), &request, &params).unwrap();
    let staged_name = root.join(&staged.name);
    let moved = temp.path().join("owned-stage");
    fs::rename(&staged_name, &moved).unwrap();
    fs::write(&staged_name, b"unrelated").unwrap();
    assert!(commit_stage(staged, reg, &request, &params, || Ok(()), || Ok(())).is_err());
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    assert_eq!(fs::read(&moved).unwrap(), b"after");
    assert_eq!(fs::read(&staged_name).unwrap(), b"unrelated");
}

#[tokio::test]
async fn fifo_replacing_staging_name_is_rejected_without_opening_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), b"before").unwrap();
    let store = Store::open(&temp.path().join("db.sqlite")).await.unwrap();
    let reg = registration::register(&store, &root, vec![]).await.unwrap();
    let request = preflight(
        &store,
        &reg.scope,
        FileReplacement {
            invocation_id: "stage-fifo".into(),
            path: "file".into(),
            replacement: b"after".to_vec(),
        },
    )
    .await
    .unwrap();
    let params = writer_request(&request).unwrap();
    let staged = stage(reg.clone(), &request, &params).unwrap();
    let staged_name = root.join(&staged.name);
    fs::rename(&staged_name, root.join("owned-stage")).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &staged_name,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        tx.send(commit_stage(
            staged,
            reg,
            &request,
            &params,
            || Ok(()),
            || Ok(()),
        ))
        .unwrap();
    });
    let result = rx.recv_timeout(Duration::from_secs(5));
    if result.is_err() {
        // Release the buggy reader so a regression fails without hanging the suite.
        let _ = rustix::fs::openat(
            rustix::fs::CWD,
            &staged_name,
            rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        );
    }
    worker.join().unwrap();
    assert!(result.expect("validation must not open the FIFO").is_err());
    use std::os::unix::fs::FileTypeExt;
    assert!(
        fs::symlink_metadata(&staged_name)
            .unwrap()
            .file_type()
            .is_fifo()
    );
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    assert_eq!(fs::read(root.join("owned-stage")).unwrap(), b"after");
}

#[tokio::test]
async fn staged_cleanup_final_validation_and_external_final_gap_limit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), b"before").unwrap();
    let store = Store::open(&temp.path().join("db.sqlite")).await.unwrap();
    let reg = registration::register(&store, &root, vec![]).await.unwrap();
    let request = preflight(
        &store,
        &reg.scope,
        FileReplacement {
            invocation_id: "probe".into(),
            path: "file".into(),
            replacement: b"after".to_vec(),
        },
    )
    .await
    .unwrap();
    let params = writer_request(&request).unwrap();
    let count = || fs::read_dir(&root).unwrap().count();
    let staged = stage(reg.clone(), &request, &params).unwrap();
    assert_eq!(count(), 2);
    drop(staged);
    assert_eq!(count(), 1); // dropped / aborted blocking stage removes temp

    let staged = stage(reg.clone(), &request, &params).unwrap();
    fs::write(root.join("file"), b"changed").unwrap();
    assert!(commit_stage(staged, reg.clone(), &request, &params, || Ok(()), || Ok(())).is_err());
    assert_eq!(fs::read(root.join("file")).unwrap(), b"changed");
    assert_eq!(count(), 1);

    fs::write(root.join("file"), b"before").unwrap();
    let fresh = preflight(
        &store,
        &reg.scope,
        FileReplacement {
            invocation_id: "policy-race".into(),
            path: "file".into(),
            replacement: b"after".to_vec(),
        },
    )
    .await
    .unwrap();
    let fresh_params = writer_request(&fresh).unwrap();
    let staged = stage(reg.clone(), &fresh, &fresh_params).unwrap();
    fs::write(root.join(".gitignore"), b"file\n").unwrap();
    assert!(
        commit_stage(
            staged,
            reg.clone(),
            &fresh,
            &fresh_params,
            || Ok(()),
            || Ok(())
        )
        .is_err()
    );
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    assert!(!fs::read_dir(&root).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".demi-write-")
    }));
    fs::remove_file(root.join(".gitignore")).unwrap();

    let staged = stage(reg.clone(), &fresh, &fresh_params).unwrap();
    let moved = temp.path().join("moved-root");
    fs::rename(&root, &moved).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), b"before").unwrap();
    assert!(
        commit_stage(
            staged,
            reg.clone(),
            &fresh,
            &fresh_params,
            || Ok(()),
            || Ok(())
        )
        .is_err()
    );
    assert_eq!(fs::read(moved.join("file")).unwrap(), b"before");
    assert!(!fs::read_dir(&moved).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".demi-write-")
    }));
    fs::remove_dir_all(&root).unwrap();
    fs::rename(&moved, &root).unwrap();

    fs::write(root.join("file"), b"before").unwrap();
    let request = preflight(
        &store,
        &reg.scope,
        FileReplacement {
            invocation_id: "gap".into(),
            path: "file".into(),
            replacement: b"after".to_vec(),
        },
    )
    .await
    .unwrap();
    let params = writer_request(&request).unwrap();
    let staged = stage(reg.clone(), &request, &params).unwrap();
    assert!(
        commit_stage(
            staged,
            reg.clone(),
            &request,
            &params,
            || anyhow::bail!("injected pre-rename failure"),
            || Ok(())
        )
        .is_err()
    );
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    assert_eq!(count(), 1);
    let staged = stage(reg.clone(), &request, &params).unwrap();
    // Deliberate LIMIT: another writer after final observation, before rename,
    // is overwritten. This API makes no strict filesystem CAS claim.
    commit_stage(
        staged,
        reg.clone(),
        &request,
        &params,
        || {
            fs::write(root.join("file"), b"external")?;
            Ok(())
        },
        || Ok(()),
    )
    .unwrap();
    assert_eq!(fs::read(root.join("file")).unwrap(), b"after");
    assert_eq!(count(), 1);

    let request = preflight(
        &store,
        &reg.scope,
        FileReplacement {
            invocation_id: "post-rename".into(),
            path: "file".into(),
            replacement: b"next".to_vec(),
        },
    )
    .await
    .unwrap();
    let params = writer_request(&request).unwrap();
    let staged = stage(reg.clone(), &request, &params).unwrap();
    let reused_name = root.join(&staged.name);
    // Inject failure before directory fsync: rename already happened; no rollback.
    assert!(
        commit_stage(
            staged,
            reg,
            &request,
            &params,
            || Ok(()),
            || {
                fs::write(&reused_name, b"unrelated new file")?;
                anyhow::bail!("injected post-rename failure")
            }
        )
        .is_err()
    );
    assert_eq!(fs::read(root.join("file")).unwrap(), b"next");
    assert_eq!(fs::read(&reused_name).unwrap(), b"unrelated new file");
    assert_eq!(count(), 2);
}
