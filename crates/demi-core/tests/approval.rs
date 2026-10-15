use demi_core::{
    ApprovalDecision as Decision, ApprovalRequest, Command, EffectKind, InvocationState,
    RunAuthority, Store,
};
use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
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
async fn run(s: &Store, command: &str) -> (String, RunAuthority) {
    let id = s
        .execute(
            command,
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    s.execute(
        &format!("send-{command}"),
        Command::Send {
            target_id: id.clone(),
            source_id: None,
            text: "start".into(),
        },
    )
    .await
    .unwrap();
    let (_, a) = s.claim_authorized(&id).await.unwrap().unwrap();
    (id, a)
}
fn req(id: &str, kind: EffectKind) -> ApprovalRequest {
    ApprovalRequest {
        invocation_id: id.into(),
        kind,
        operation: "replace".into(),
        target: "relative/file".into(),
        parameters: b"exact bytes \0 and ; $()".to_vec(),
        version: "adapter-v1".into(),
        scope: "opaque-scope".into(),
    }
}
async fn fixture(s: &Store, a: &RunAuthority, r: &ApprovalRequest, count: &AtomicUsize) -> bool {
    if let Some(dispatch) = s.start_approved_effect(a, r).await.unwrap() {
        assert_eq!(dispatch.request(), r);
        count.fetch_add(1, Ordering::SeqCst);
        s.complete_approved_effect(&dispatch).await.unwrap()
    } else {
        false
    }
}
#[tokio::test]
async fn no_grant_read_grant_denial_and_cross_kind_never_execute() {
    let s = Store::memory().await.unwrap();
    let (id, a) = run(&s, "r").await;
    let n = AtomicUsize::new(0);
    s.set_workspace_grant(&id, Some("opaque-scope"))
        .await
        .unwrap();
    let w = req("arbitrary-123", EffectKind::Write);
    s.prepare_approval(&a, w.clone()).await.unwrap();
    assert!(
        s.decide_approval(&a, &w.invocation_id, Decision::Approved)
            .await
            .is_err()
    );
    assert!(!fixture(&s, &a, &w, &n).await);
    s.decide_approval(&a, &w.invocation_id, Decision::Denied)
        .await
        .unwrap();
    assert!(!fixture(&s, &a, &w, &n).await);
    s.set_effect_grant(&id, EffectKind::Write, Some("opaque-scope"))
        .await
        .unwrap();
    let p = req("process-any-id", EffectKind::Process);
    s.prepare_approval(&a, p.clone()).await.unwrap();
    assert!(
        s.decide_approval(&a, &p.invocation_id, Decision::Approved)
            .await
            .is_err()
    );
    assert_eq!(n.load(Ordering::SeqCst), 0);
    assert_eq!(
        s.effect_grant(&id, EffectKind::Process)
            .await
            .unwrap()
            .epoch,
        0
    );
}
#[tokio::test]
async fn exact_request_decision_and_single_winner_no_generic_bypass() {
    let s = Store::memory().await.unwrap();
    let (id, a) = run(&s, "r").await;
    s.set_effect_grant(&id, EffectKind::Write, Some("opaque-scope"))
        .await
        .unwrap();
    let r = req("not-native-prefix", EffectKind::Write);
    let p = s.prepare_approval(&a, r.clone()).await.unwrap();
    assert_eq!(p.decision, None);
    let untouched = AtomicUsize::new(0);
    assert!(!fixture(&s, &a, &r, &untouched).await);
    assert_eq!(untouched.load(Ordering::SeqCst), 0);
    assert_eq!(s.prepare_approval(&a, r.clone()).await.unwrap(), p);
    let mut changed = r.clone();
    changed.parameters.push(0);
    assert!(s.prepare_approval(&a, changed.clone()).await.is_err());
    s.decide_approval(&a, &r.invocation_id, Decision::Approved)
        .await
        .unwrap();
    assert_eq!(
        s.decide_approval(&a, &r.invocation_id, Decision::Approved)
            .await
            .unwrap()
            .decision,
        Some(Decision::Approved)
    );
    assert!(
        s.decide_approval(&a, &r.invocation_id, Decision::Denied)
            .await
            .is_err()
    );
    changed = r.clone();
    changed.operation.push('!');
    assert!(s.start_approved_effect(&a, &changed).await.is_err());
    changed = r.clone();
    changed.kind = EffectKind::Process;
    assert!(s.start_approved_effect(&a, &changed).await.is_err());
    changed = r.clone();
    changed.target.push('x');
    assert!(s.start_approved_effect(&a, &changed).await.is_err());
    changed = r.clone();
    changed.version.push('x');
    assert!(s.start_approved_effect(&a, &changed).await.is_err());
    changed = r.clone();
    changed.scope.push('x');
    assert!(s.start_approved_effect(&a, &changed).await.is_err());
    changed = r.clone();
    changed.parameters.push(9);
    assert!(s.start_approved_effect(&a, &changed).await.is_err());
    assert!(s.start_invocation(&r.invocation_id).await.is_err());
    assert!(s.complete_invocation(&r.invocation_id).await.is_err());
    let (first, second) = tokio::join!(
        s.start_approved_effect(&a, &r),
        s.start_approved_effect(&a, &r)
    );
    let won = [first.unwrap(), second.unwrap()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    assert_eq!(won.len(), 1);
    let n = AtomicUsize::new(0);
    n.fetch_add(1, Ordering::SeqCst); // inert fixture runs only for the winning receipt
    assert!(s.complete_approved_effect(&won[0]).await.unwrap());
    assert!(!s.complete_approved_effect(&won[0]).await.unwrap());
    assert!(!fixture(&s, &a, &r, &n).await);
    assert_eq!(n.load(Ordering::SeqCst), 1);
    assert!(
        s.finish_invocation(&r.invocation_id, "bypass", false)
            .await
            .is_err()
    );
    assert!(s.complete_invocation(&r.invocation_id).await.is_err());
    assert_eq!(
        s.approval(&r.invocation_id).await.unwrap().invocation_state,
        InvocationState::Succeeded
    );
}
#[tokio::test]
async fn forged_run_store_and_grant_epoch_reject_dispatch() {
    let s = Store::memory().await.unwrap();
    let other = Store::memory().await.unwrap();
    let (id, a) = run(&s, "a").await;
    let (_, wrong) = run(&other, "b").await;
    let r = req("opaque", EffectKind::Write);
    assert!(s.prepare_approval(&wrong, r.clone()).await.is_err());
    let child = s
        .execute(
            "child",
            Command::Spawn {
                parent_id: id.clone(),
                name: "child".into(),
                prompt: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let (_, other_run) = s.claim_authorized(&child).await.unwrap().unwrap();
    s.set_effect_grant(&id, EffectKind::Write, Some("opaque-scope"))
        .await
        .unwrap();
    s.prepare_approval(&a, r.clone()).await.unwrap();
    assert!(
        s.decide_approval(&wrong, &r.invocation_id, Decision::Approved)
            .await
            .is_err()
    );
    assert!(
        s.decide_approval(&other_run, &r.invocation_id, Decision::Approved)
            .await
            .is_err()
    );
    assert!(s.start_approved_effect(&other_run, &r).await.is_err());
    s.decide_approval(&a, &r.invocation_id, Decision::Approved)
        .await
        .unwrap();
    s.set_effect_grant(&id, EffectKind::Write, None)
        .await
        .unwrap();
    s.set_effect_grant(&id, EffectKind::Write, Some("opaque-scope"))
        .await
        .unwrap();
    assert!(
        s.decide_approval(&a, &r.invocation_id, Decision::Approved)
            .await
            .is_err()
    );
    assert!(s.start_approved_effect(&a, &r).await.is_err());
    assert_eq!(
        s.approval(&r.invocation_id).await.unwrap().invocation_state,
        InvocationState::Intent
    );
}
#[tokio::test]
async fn revoke_after_dispatch_and_cancel_fence_late_results() {
    let s = Store::memory().await.unwrap();
    let (id, a) = run(&s, "a").await;
    s.set_effect_grant(&id, EffectKind::Process, Some("opaque-scope"))
        .await
        .unwrap();
    let r = req("dispatched", EffectKind::Process);
    s.prepare_approval(&a, r.clone()).await.unwrap();
    s.decide_approval(&a, &r.invocation_id, Decision::Approved)
        .await
        .unwrap();
    let d = s.start_approved_effect(&a, &r).await.unwrap().unwrap();
    s.set_effect_grant(&id, EffectKind::Process, None)
        .await
        .unwrap();
    s.set_effect_grant(&id, EffectKind::Process, Some("opaque-scope"))
        .await
        .unwrap();
    assert_eq!(
        s.approval(&r.invocation_id).await.unwrap().invocation_state,
        InvocationState::Unknown
    );
    assert!(!s.complete_approved_effect(&d).await.unwrap());
    assert!(!s.complete_approved_effect(&d).await.unwrap());
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        demi_core::AgentState::NeedsAttention
    );
    // A separate run cancelled after dispatch remains ambiguous.
    let s = Store::memory().await.unwrap();
    let (id, a) = run(&s, "b").await;
    s.set_effect_grant(&id, EffectKind::Write, Some("opaque-scope"))
        .await
        .unwrap();
    let r = req("cancel", EffectKind::Write);
    s.prepare_approval(&a, r.clone()).await.unwrap();
    s.decide_approval(&a, &r.invocation_id, Decision::Approved)
        .await
        .unwrap();
    let d = s.start_approved_effect(&a, &r).await.unwrap().unwrap();
    s.execute("cancel", Command::Cancel { target_id: id })
        .await
        .unwrap();
    assert!(!s.complete_approved_effect(&d).await.unwrap());
    assert_eq!(
        s.approval(&r.invocation_id).await.unwrap().invocation_state,
        InvocationState::Unknown
    );
}
#[tokio::test]
async fn cancel_before_dispatch_and_private_bounded_audit() {
    let s = Store::memory().await.unwrap();
    let (id, a) = run(&s, "before").await;
    s.set_effect_grant(&id, EffectKind::Write, Some("opaque-scope"))
        .await
        .unwrap();
    let mut r = req("unusual/id", EffectKind::Write);
    r.parameters = b"private approval bytes".to_vec();
    assert!(
        s.prepare_approval(
            &a,
            ApprovalRequest {
                parameters: vec![1; 16385],
                ..r.clone()
            }
        )
        .await
        .is_err()
    );
    assert!(
        s.prepare_approval(
            &a,
            ApprovalRequest {
                target: "x".repeat(129),
                ..r.clone()
            }
        )
        .await
        .is_err()
    );
    s.prepare_approval(&a, r.clone()).await.unwrap();
    let events = s.events(0, 100).await.unwrap();
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("private approval bytes")
    );
    assert_eq!(
        s.approval(&r.invocation_id)
            .await
            .unwrap()
            .request
            .parameters,
        r.parameters
    );
    let page = s.approvals(&id, 0, 1).await.unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].request, r);
    assert!(
        s.approvals(&id, page[0].sequence, 1)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(s.approvals("unknown", 0, 1).await.is_err());
    s.decide_approval(&a, &r.invocation_id, Decision::Approved)
        .await
        .unwrap();
    s.execute("stop", Command::Cancel { target_id: id })
        .await
        .unwrap();
    assert!(s.start_approved_effect(&a, &r).await.is_err());
    assert_eq!(
        s.approval(&r.invocation_id).await.unwrap().invocation_state,
        InvocationState::Cancelled
    );
}
#[tokio::test]
async fn restart_before_and_after_dispatch_never_replays() {
    for started in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let s = Store::open(&path).await.unwrap();
        let (id, a) = run(&s, "root").await;
        s.set_effect_grant(&id, EffectKind::Write, Some("opaque-scope"))
            .await
            .unwrap();
        let r = req("independent", EffectKind::Write);
        s.prepare_approval(&a, r.clone()).await.unwrap();
        s.decide_approval(&a, &r.invocation_id, Decision::Approved)
            .await
            .unwrap();
        if started {
            s.start_approved_effect(&a, &r).await.unwrap().unwrap();
        }
        drop(s);
        let s = reopen(&path).await;
        assert_eq!(s.recover().await.unwrap(), 1);
        assert_eq!(
            s.approval(&r.invocation_id).await.unwrap().invocation_state,
            if started {
                InvocationState::Unknown
            } else {
                InvocationState::NotStarted
            }
        );
        assert!(s.start_invocation(&r.invocation_id).await.is_err());
        assert_eq!(s.approval(&r.invocation_id).await.unwrap().request, r);
    }
}
#[tokio::test]
async fn approved_failure_remains_unknown_and_late_success_stays_visible() {
    let s = Store::memory().await.unwrap();
    let (id, a) = run(&s, "failure").await;
    s.set_effect_grant(&id, EffectKind::Write, Some("opaque-scope"))
        .await
        .unwrap();
    let r = req("arbitrary-failure-id", EffectKind::Write);
    s.prepare_approval(&a, r.clone()).await.unwrap();
    s.decide_approval(&a, &r.invocation_id, Decision::Approved)
        .await
        .unwrap();
    let receipt = s.start_approved_effect(&a, &r).await.unwrap().unwrap();
    assert!(s.approved_dispatch_live(&receipt).await.unwrap());
    assert!(s.fail_approved_effect(&receipt).await.unwrap());
    assert!(!s.approved_dispatch_live(&receipt).await.unwrap());
    assert_eq!(
        s.invocations(&id, 0, 10).await.unwrap()[0].state,
        InvocationState::Unknown
    );
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        demi_core::AgentState::NeedsAttention
    );
    assert!(!s.fail_approved_effect(&receipt).await.unwrap());
    // A late positive observation is never suppressed by the first error.
    assert!(!s.complete_approved_effect(&receipt).await.unwrap());
    assert!(
        s.invocations(&id, 0, 10).await.unwrap()[0]
            .evidence
            .as_deref()
            .unwrap()
            .starts_with("late successful")
    );
    assert!(
        s.reconcile_invocation(
            &r.invocation_id,
            demi_core::Resolution::NotStarted,
            "incorrect no-effect assertion"
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn late_success_retains_evidence_and_blocks_contradictory_reconciliation() {
    for (fence, error_first) in [
        ("cancel", false),
        ("revoke", false),
        ("recover", false),
        ("cancel", true),
        ("revoke", true),
        ("recover", true),
    ] {
        let s = Store::memory().await.unwrap();
        let (id, a) = run(&s, "root").await;
        s.set_effect_grant(&id, EffectKind::Write, Some("opaque-scope"))
            .await
            .unwrap();
        let r = req("late-success", EffectKind::Write);
        s.prepare_approval(&a, r.clone()).await.unwrap();
        s.decide_approval(&a, &r.invocation_id, Decision::Approved)
            .await
            .unwrap();
        let d = s.start_approved_effect(&a, &r).await.unwrap().unwrap();
        match fence {
            "cancel" => {
                s.execute(
                    "cancel",
                    Command::Cancel {
                        target_id: id.clone(),
                    },
                )
                .await
                .unwrap();
            }
            "revoke" => {
                s.set_effect_grant(&id, EffectKind::Write, None)
                    .await
                    .unwrap();
            }
            _ => {
                s.recover().await.unwrap();
            }
        }
        let earlier = if error_first {
            assert!(
                !s.fail_invocation(&r.invocation_id, "fixture error")
                    .await
                    .unwrap()
            );
            s.invocations(&id, 0, 10).await.unwrap()[0].evidence.clone()
        } else {
            None
        };
        assert!(!s.complete_approved_effect(&d).await.unwrap());
        let entries = s.invocations(&id, 0, 10).await.unwrap();
        assert_eq!(entries[0].state, InvocationState::Unknown);
        if let Some(earlier) = earlier {
            assert!(entries[0].evidence.as_ref().unwrap().contains(&earlier));
        }
        // Repeated success/error notifications cannot erase or grow the evidence.
        assert!(!s.complete_approved_effect(&d).await.unwrap());
        assert!(
            !s.fail_invocation(&r.invocation_id, "later error")
                .await
                .unwrap()
        );
        assert_eq!(
            s.invocations(&id, 0, 10).await.unwrap()[0].evidence,
            entries[0].evidence
        );
        assert!(
            entries[0]
                .evidence
                .as_deref()
                .is_some_and(|e| e.starts_with("late successful"))
        );
        for resolution in [
            demi_core::Resolution::Failed,
            demi_core::Resolution::NotStarted,
        ] {
            assert!(
                s.reconcile_invocation(
                    &r.invocation_id,
                    resolution,
                    "contradictory owner assertion"
                )
                .await
                .is_err()
            );
        }
        assert!(
            s.execute(
                "unsafe-retry",
                Command::Retry {
                    target_id: id.clone()
                }
            )
            .await
            .is_err()
        );
        s.reconcile_invocation(
            &r.invocation_id,
            demi_core::Resolution::Succeeded,
            "owner verified result",
        )
        .await
        .unwrap();
        assert!(!s.complete_approved_effect(&d).await.unwrap());
        let entries = s.invocations(&id, 0, 10).await.unwrap();
        assert_eq!(entries[0].state, InvocationState::Succeeded);
        assert_eq!(
            entries[0].evidence.as_deref(),
            Some("owner verified result")
        );
    }
}

#[tokio::test]
async fn malformed_requests_grant_isolation_and_maximum_bytes() {
    let s = Store::memory().await.unwrap();
    let other = Store::memory().await.unwrap();
    let (id, a) = run(&s, "root").await;
    s.set_effect_grant(&id, EffectKind::Write, Some("opaque-scope"))
        .await
        .unwrap();
    let child = s
        .execute(
            "child",
            Command::Spawn {
                parent_id: id.clone(),
                name: "child".into(),
                prompt: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    assert_eq!(
        s.effect_grant(&child, EffectKind::Write)
            .await
            .unwrap()
            .scope,
        None
    );
    assert_eq!(
        s.effect_grant(&id, EffectKind::Process)
            .await
            .unwrap()
            .scope,
        None
    );
    assert!(
        s.set_effect_grant("unknown", EffectKind::Write, Some("scope"))
            .await
            .is_err()
    );
    assert!(
        s.set_effect_grant(&id, EffectKind::Write, Some("bad\n"))
            .await
            .is_err()
    );
    assert!(s.approval("").await.is_err());
    assert!(s.approvals(&id, -1, 1).await.is_err());
    let r = req("validation", EffectKind::Write);
    for invalid in [
        ApprovalRequest {
            invocation_id: "".into(),
            ..r.clone()
        },
        ApprovalRequest {
            operation: "bad\0".into(),
            ..r.clone()
        },
        ApprovalRequest {
            target: "bad\n".into(),
            ..r.clone()
        },
        ApprovalRequest {
            version: "".into(),
            ..r.clone()
        },
        ApprovalRequest {
            scope: "".into(),
            ..r.clone()
        },
        ApprovalRequest {
            parameters: vec![],
            ..r.clone()
        },
    ] {
        assert!(s.prepare_approval(&a, invalid).await.is_err());
    }
    assert!(s.approvals(&id, 0, 100).await.unwrap().is_empty());
    let wrong_scope = ApprovalRequest {
        scope: "ungranted".into(),
        ..r.clone()
    };
    s.prepare_approval(&a, wrong_scope.clone()).await.unwrap();
    assert!(
        s.decide_approval(&a, &wrong_scope.invocation_id, Decision::Approved)
            .await
            .is_err()
    );
    s.decide_approval(&a, &wrong_scope.invocation_id, Decision::Denied)
        .await
        .unwrap();
    assert_eq!(
        s.decide_approval(&a, &wrong_scope.invocation_id, Decision::Denied)
            .await
            .unwrap()
            .decision,
        Some(Decision::Denied)
    );
    assert!(
        s.decide_approval(&a, &wrong_scope.invocation_id, Decision::Approved)
            .await
            .is_err()
    );
    let maximum = ApprovalRequest {
        invocation_id: "max".into(),
        target: "x".repeat(128),
        parameters: vec![255; 16384],
        ..r
    };
    s.prepare_approval(&a, maximum.clone()).await.unwrap();
    s.decide_approval(&a, &maximum.invocation_id, Decision::Approved)
        .await
        .unwrap();
    let dispatch = s
        .start_approved_effect(&a, &maximum)
        .await
        .unwrap()
        .unwrap();
    assert!(other.complete_approved_effect(&dispatch).await.is_err());
    assert!(s.complete_approved_effect(&dispatch).await.unwrap());
}

#[tokio::test]
async fn genuine_v7_upgrade_and_failure_rollback_preserve_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let s = Store::open(&path).await.unwrap();
    let (id, _) = run(&s, "root").await;
    s.set_workspace_grant(&id, Some("read")).await.unwrap();
    drop(s);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| {
        db.execute_batch("DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; PRAGMA user_version=7;")
    })
    .await
    .unwrap();
    db.close().await.unwrap();
    let s = reopen(&path).await;
    assert_eq!(
        s.workspace_grant(&id).await.unwrap().scope.as_deref(),
        Some("read")
    );
    assert_eq!(s.search(&id, "start", 10).await.unwrap().len(), 1);
    assert_eq!(
        s.effect_grant(&id, EffectKind::Write).await.unwrap().epoch,
        0
    );
    drop(s);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| db.execute_batch("DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; CREATE TABLE approvals(x TEXT); PRAGMA user_version=7;")).await.unwrap();
    db.close().await.unwrap();
    let error = timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(&path).await {
                Ok(_) => panic!("malformed migration unexpectedly succeeded"),
                Err(e) if format!("{e:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                Err(e) => break e,
            }
        }
    })
    .await
    .unwrap();
    assert!(
        format!("{error:#}").contains("approvals already exists"),
        "{error:#}"
    );
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let id2 = id.clone();
    db.call(move |db| {
        let v: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let grant: String = db.query_row(
            "SELECT scope FROM workspace_grants WHERE agent_id=?1",
            [id2],
            |r| r.get(0),
        )?;
        let tables: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='effect_grants'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!((v, grant.as_str(), tables), (7, "read", 0));
        Ok::<_, tokio_rusqlite::rusqlite::Error>(())
    })
    .await
    .unwrap();
}
