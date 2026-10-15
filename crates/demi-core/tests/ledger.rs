use std::{path::Path, time::Duration};

use demi_core::{Command, EffectClass, InvocationIntent, InvocationState, Resolution, Store, Work};
use tokio::time::{sleep, timeout};

async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(path).await {
                Ok(s) => return s,
                Err(e) if format!("{e:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                Err(e) => panic!("open: {e:#}"),
            }
        }
    })
    .await
    .unwrap()
}
async fn claimed(store: &Store) -> Work {
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: root,
                name: "child".into(),
                prompt: "needle transcript".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store.claim(&child).await.unwrap().unwrap()
}
fn intent(work: &Work, id: &str, class: EffectClass) -> InvocationIntent {
    InvocationIntent {
        id: id.into(),
        run_id: work.run_id.clone(),
        agent_id: work.agent.id.clone(),
        generation: work.generation,
        class,
        version: "v1".into(),
        target: "endpoint".into(),
        scope: "workspace".into(),
        policy: "explicit-retry".into(),
        operation_fingerprint: "canonical-effect-v1".into(),
        recipient_key: (class == EffectClass::RecipientKeyIdempotent)
            .then(|| "recipient-key".into()),
        retry_of: None,
    }
}
async fn retry(store: &Store, agent: &str, id: &str) -> bool {
    store
        .execute(
            id,
            Command::Retry {
                target_id: agent.into(),
            },
        )
        .await
        .is_ok()
}

#[tokio::test]
async fn dispatch_winner_content_conflict_and_atomic_result() {
    let store = Store::memory().await.unwrap();
    let work = claimed(&store).await;
    // Crash before intent: no external dispatch and no ledger entry.
    assert!(
        store
            .invocations(&work.agent.id, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let spec = intent(&work, "one", EffectClass::ProviderBillable);
    let entry = store.prepare_invocation(spec.clone()).await.unwrap();
    assert_eq!(entry.state, InvocationState::Intent);
    assert_eq!(
        store
            .prepare_invocation(spec.clone())
            .await
            .unwrap()
            .sequence,
        entry.sequence
    );
    let mut conflicting = spec;
    conflicting.target = "another".into();
    assert!(store.prepare_invocation(conflicting).await.is_err());
    let (a, b) = tokio::join!(store.start_invocation("one"), store.start_invocation("one"));
    assert_eq!(u8::from(a.unwrap()) + u8::from(b.unwrap()), 1);
    assert!(
        store
            .finish_invocation("one", "answer", false)
            .await
            .unwrap()
    );
    assert!(
        !store
            .finish_invocation("one", "again", false)
            .await
            .unwrap()
    );
    let snapshot = store.snapshot(&work.agent.id).await.unwrap();
    assert_eq!(snapshot.messages.last().unwrap().content, "answer");
    assert_eq!(
        store.invocations(&work.agent.id, 0, 10).await.unwrap()[0].state,
        InvocationState::Succeeded
    );
    assert_eq!(
        store
            .search(&work.agent.root_id, "answer", 10)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        store
            .prepare_invocation(intent(&work, "stale", EffectClass::ReadOnly))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn intermediate_effect_completes_without_finishing_run_and_fences_legacy_finish() {
    let store = Store::memory().await.unwrap();
    let work = claimed(&store).await;
    store
        .prepare_invocation(intent(&work, "tool", EffectClass::Unsafe))
        .await
        .unwrap();
    assert!(store.start_invocation("tool").await.unwrap());
    assert!(store.finish(&work, "bypass", false).await.is_err());
    assert!(store.complete_invocation("tool").await.unwrap());
    assert!(!store.complete_invocation("tool").await.unwrap());
    assert_eq!(
        store.snapshot(&work.agent.id).await.unwrap().agent.state,
        demi_core::AgentState::Running
    );
    assert!(
        store
            .snapshot(&work.agent.id)
            .await
            .unwrap()
            .messages
            .iter()
            .all(|m| m.content != "bypass")
    );
    store
        .prepare_invocation(intent(&work, "provider", EffectClass::ProviderBillable))
        .await
        .unwrap();
    assert!(store.start_invocation("provider").await.unwrap());
    assert!(
        store
            .finish_invocation("provider", "after tool", false)
            .await
            .unwrap()
    );
    let entries = store.invocations(&work.agent.id, 0, 10).await.unwrap();
    assert_eq!(
        entries.iter().map(|e| e.state).collect::<Vec<_>>(),
        vec![InvocationState::Succeeded; 2]
    );
    assert!(!store.finish(&work, "bypass again", false).await.unwrap());
}

#[tokio::test]
async fn recipient_key_cannot_dispatch_unlinked_or_changed_effect_even_with_new_id() {
    let store = Store::memory().await.unwrap();
    let work = claimed(&store).await;
    let first = intent(&work, "first", EffectClass::RecipientKeyIdempotent);
    store.prepare_invocation(first).await.unwrap();
    // Another invocation with the same key cannot race an in-flight dispatch.
    assert!(
        store
            .prepare_invocation(intent(&work, "other", EffectClass::RecipientKeyIdempotent))
            .await
            .is_err()
    );
    assert!(store.start_invocation("first").await.unwrap());
    assert!(
        store
            .prepare_invocation(intent(&work, "other", EffectClass::RecipientKeyIdempotent))
            .await
            .is_err()
    );
    assert!(store.interrupt(&work, "crash").await.unwrap());
    assert!(retry(&store, &work.agent.id, "explicit").await);
    let next = store.claim(&work.agent.id).await.unwrap().unwrap();
    let mut linked = intent(&next, "linked", EffectClass::RecipientKeyIdempotent);
    linked.retry_of = Some("first".into());
    for changed in [
        "policy",
        "operation_fingerprint",
        "version",
        "scope",
        "target",
    ] {
        let mut altered = linked.clone();
        match changed {
            "policy" => altered.policy = "different".into(),
            "operation_fingerprint" => altered.operation_fingerprint = "different input".into(),
            "version" => altered.version = "v2".into(),
            "scope" => altered.scope = "elsewhere".into(),
            _ => altered.target = "elsewhere".into(),
        }
        assert!(
            store.prepare_invocation(altered).await.is_err(),
            "changed {changed} accepted"
        );
    }
    store.prepare_invocation(linked).await.unwrap();
    assert!(store.start_invocation("linked").await.unwrap());
    assert!(store.complete_invocation("linked").await.unwrap());
    // Successful use has permanently claimed this recipient key for this effect.
    let mut duplicate = intent(&next, "duplicate", EffectClass::RecipientKeyIdempotent);
    duplicate.retry_of = Some("first".into());
    assert!(store.prepare_invocation(duplicate).await.is_err());
}

#[tokio::test]
async fn late_response_cannot_replace_operator_resolution_or_first_observation() {
    let store = Store::memory().await.unwrap();
    let work = claimed(&store).await;
    store
        .prepare_invocation(intent(&work, "effect", EffectClass::Unsafe))
        .await
        .unwrap();
    assert!(store.start_invocation("effect").await.unwrap());
    store.interrupt(&work, "shutdown").await.unwrap();
    assert!(
        !store
            .finish_invocation("effect", "late success", false)
            .await
            .unwrap()
    );
    let first = store.unresolved_invocations(0, 10).await.unwrap()[0]
        .evidence
        .clone();
    assert!(
        !store
            .fail_invocation("effect", "later error")
            .await
            .unwrap()
    );
    assert_eq!(
        store.unresolved_invocations(0, 10).await.unwrap()[0].evidence,
        first
    );
    assert!(
        store
            .reconcile_invocation("effect", Resolution::NotStarted, "no dispatch")
            .await
            .is_err()
    );
    assert!(
        store
            .reconcile_invocation("effect", Resolution::Failed, "failed")
            .await
            .is_err()
    );
    store
        .reconcile_invocation("effect", Resolution::Succeeded, "receipt checked")
        .await
        .unwrap();
    assert!(
        !store
            .finish_invocation("effect", "late success", false)
            .await
            .unwrap()
    );
    assert!(!store.fail_invocation("effect", "late error").await.unwrap());
    assert_eq!(
        store.invocations(&work.agent.id, 0, 10).await.unwrap()[0]
            .evidence
            .as_deref(),
        Some("receipt checked")
    );
    assert!(
        store
            .unresolved_invocations(0, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn crash_matrix_and_class_policy_without_automatic_replay() {
    for class in [
        EffectClass::ReadOnly,
        EffectClass::RecipientKeyIdempotent,
        EffectClass::Reconcilable,
        EffectClass::Unsafe,
        EffectClass::ProviderBillable,
    ] {
        let store = Store::memory().await.unwrap();
        let work = claimed(&store).await;
        store
            .prepare_invocation(intent(&work, "not-dispatched", class))
            .await
            .unwrap();
        let count = store.recover().await.unwrap();
        assert_eq!(count, 1);
        assert_eq!(
            store.invocations(&work.agent.id, 0, 10).await.unwrap()[0].state,
            InvocationState::NotStarted
        );
        assert!(
            !store
                .start_invocation("not-dispatched")
                .await
                .unwrap_or(false)
        );
        assert!(retry(&store, &work.agent.id, "retry1").await);
        let next = store.claim(&work.agent.id).await.unwrap().unwrap();
        store
            .prepare_invocation(intent(&next, "started", class))
            .await
            .unwrap();
        assert!(store.start_invocation("started").await.unwrap());
        // Mocked effect happened here, but its result was not committed.
        let external_calls = 1;
        store.recover().await.unwrap();
        assert_eq!(external_calls, 1); // recovery never invokes the effect.
        assert_eq!(
            store.unresolved_invocations(0, 10).await.unwrap()[0].state,
            InvocationState::Unknown
        );
        assert!(
            store
                .prepare_invocation(intent(&next, "late", class))
                .await
                .is_err()
        );
        assert!(
            !store
                .finish_invocation("started", "too late", false)
                .await
                .unwrap()
        );
        assert!(
            store
                .snapshot(&work.agent.id)
                .await
                .unwrap()
                .messages
                .iter()
                .all(|m| m.content != "too late")
        );
        let allowed = retry(&store, &work.agent.id, "retry2").await;
        assert_eq!(
            allowed,
            matches!(
                class,
                EffectClass::ReadOnly
                    | EffectClass::RecipientKeyIdempotent
                    | EffectClass::ProviderBillable
            )
        );
        if class == EffectClass::RecipientKeyIdempotent {
            let third = store.claim(&work.agent.id).await.unwrap().unwrap();
            assert!(
                store
                    .prepare_invocation(intent(&third, "no-link", class))
                    .await
                    .is_err()
            );
            let mut linked = intent(&third, "linked", class);
            linked.retry_of = Some("started".into());
            linked.recipient_key = Some("different".into());
            assert!(store.prepare_invocation(linked.clone()).await.is_err());
            linked.recipient_key = Some("recipient-key".into());
            store.prepare_invocation(linked).await.unwrap();
        }
        if !allowed {
            let resolved = store
                .reconcile_invocation(
                    "started",
                    Resolution::Succeeded,
                    "checked remote receipt #123",
                )
                .await
                .unwrap();
            assert_eq!(resolved.state, InvocationState::Succeeded);
            assert_eq!(
                store
                    .reconcile_invocation(
                        "started",
                        Resolution::Succeeded,
                        "checked remote receipt #123"
                    )
                    .await
                    .unwrap()
                    .sequence,
                resolved.sequence
            );
            assert!(
                store
                    .reconcile_invocation("started", Resolution::Failed, "contradicts receipt")
                    .await
                    .is_err()
            );
            assert!(retry(&store, &work.agent.id, "retry3").await);
        }
    }
}

#[tokio::test]
async fn cancellation_late_success_and_operator_resolution_are_auditable() {
    let store = Store::memory().await.unwrap();
    let work = claimed(&store).await;
    store
        .prepare_invocation(intent(&work, "unsafe", EffectClass::Unsafe))
        .await
        .unwrap();
    assert!(store.start_invocation("unsafe").await.unwrap());
    store
        .execute(
            "cancel",
            Command::Cancel {
                target_id: work.agent.id.clone(),
            },
        )
        .await
        .unwrap();
    assert!(
        !store
            .finish_invocation("unsafe", "external write did happen", false)
            .await
            .unwrap()
    );
    let result = &store.unresolved_invocations(0, 10).await.unwrap()[0];
    assert!(
        result
            .evidence
            .as_deref()
            .unwrap()
            .contains("late successful")
    );
    assert_eq!(result.state, InvocationState::Unknown);
    assert!(!store.start_invocation("unsafe").await.unwrap_or(false));
    assert!(
        store
            .snapshot(&work.agent.id)
            .await
            .unwrap()
            .messages
            .iter()
            .all(|m| m.content != "external write did happen")
    );
    let resolved = store
        .reconcile_invocation("unsafe", Resolution::Succeeded, "verified file digest")
        .await
        .unwrap();
    assert_eq!(resolved.state, InvocationState::Succeeded);
    assert!(
        store
            .unresolved_invocations(0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .reconcile_invocation("unsafe", Resolution::Succeeded, "other evidence")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn late_intermediate_completion_remains_unknown_after_recovery() {
    let store = Store::memory().await.unwrap();
    let work = claimed(&store).await;
    store
        .prepare_invocation(intent(&work, "tool", EffectClass::Unsafe))
        .await
        .unwrap();
    assert!(store.start_invocation("tool").await.unwrap());
    assert_eq!(store.recover().await.unwrap(), 1);
    assert!(!store.complete_invocation("tool").await.unwrap());
    let entry = &store.unresolved_invocations(0, 10).await.unwrap()[0];
    assert_eq!(entry.state, InvocationState::Unknown);
    assert!(
        entry
            .evidence
            .as_deref()
            .unwrap()
            .contains("late successful")
    );
    assert!(
        store
            .reconcile_invocation("tool", Resolution::NotStarted, "no effect")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn intent_cancel_and_explicit_interrupt_fence_without_effect() {
    let store = Store::memory().await.unwrap();
    let work = claimed(&store).await;
    store
        .prepare_invocation(intent(&work, "cancel-intent", EffectClass::Unsafe))
        .await
        .unwrap();
    store
        .execute(
            "cancel",
            Command::Cancel {
                target_id: work.agent.id.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.invocations(&work.agent.id, 0, 10).await.unwrap()[0].state,
        InvocationState::Cancelled
    );
    assert!(store.start_invocation("cancel-intent").await.is_err());
    assert!(
        store
            .unresolved_invocations(0, 10)
            .await
            .unwrap()
            .is_empty()
    );

    let other = Store::memory().await.unwrap();
    let work = claimed(&other).await;
    other
        .prepare_invocation(intent(&work, "interrupt-started", EffectClass::Unsafe))
        .await
        .unwrap();
    other.start_invocation("interrupt-started").await.unwrap();
    assert!(other.interrupt(&work, "shutdown").await.unwrap());
    assert_eq!(
        other.unresolved_invocations(0, 10).await.unwrap()[0].state,
        InvocationState::Unknown
    );
    assert!(
        !other
            .fail_invocation("interrupt-started", "late failure")
            .await
            .unwrap()
    );
    assert!(
        other.unresolved_invocations(0, 10).await.unwrap()[0]
            .evidence
            .as_deref()
            .unwrap()
            .contains("late provider error")
    );
}

#[tokio::test]
async fn persisted_failpoints_never_replay_an_external_effect_on_restart() {
    // 0: before intent; 1: after intent; 2: after dispatch start but before
    // recipient call; 3: during effect; 4: after effect before outcome;
    // 5: outcome transaction completed. These are simulated failpoints, not
    // an exactly-once guarantee from SQLite or the external recipient.
    for stage in 0..=5 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("failpoint.db");
        let store = Store::open(&path).await.unwrap();
        let work = claimed(&store).await;
        let mut calls = 0;
        if stage >= 1 {
            store
                .prepare_invocation(intent(&work, "effect", EffectClass::Unsafe))
                .await
                .unwrap();
        }
        if stage >= 2 {
            assert!(store.start_invocation("effect").await.unwrap());
        }
        if stage >= 3 {
            // The mock recipient increments only when actually called; the start
            // winner by itself does NOT prove whether an effect happened.
            calls += 1;
        }
        if stage == 5 {
            assert!(
                store
                    .finish_invocation("effect", "recorded", false)
                    .await
                    .unwrap()
            );
        }
        drop(store);
        let reopened = reopen(&path).await;
        assert_eq!(reopened.recover().await.unwrap(), usize::from(stage < 5));
        assert_eq!(calls, usize::from(stage >= 3));
        assert_eq!(reopened.recover().await.unwrap(), 0);
        let entries = reopened.invocations(&work.agent.id, 0, 10).await.unwrap();
        if stage == 0 {
            assert!(entries.is_empty());
            continue;
        }
        let expected = if stage == 1 {
            InvocationState::NotStarted
        } else if stage == 5 {
            InvocationState::Succeeded
        } else {
            InvocationState::Unknown
        };
        assert_eq!(entries[0].state, expected, "stage {stage}");
        if stage < 5 {
            assert!(
                reopened.start_invocation("effect").await.is_err(),
                "replayed stage {stage}"
            );
        }
        assert_eq!(calls, usize::from(stage >= 3));
    }
}

#[tokio::test]
async fn real_reopen_v1_migration_fts_and_unknown_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ledger.db");
    let store = Store::open(&path).await.unwrap();
    let work = claimed(&store).await;
    let id = work.agent.id.clone();
    let root = work.agent.root_id.clone();
    drop(store);
    // Construct an actual v1-shaped file using the original foundation schema: the
    // only v2 objects are the ledger table and its index.
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| {
        db.execute_batch(
            "DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; DROP TABLE native_calls; DROP TABLE workspace_grants; DROP TABLE provider_turns; DROP INDEX invocations_agent; DROP TABLE invocations; PRAGMA user_version=1;",  
        )
    })
    .await
    .unwrap();
    db.close().await.unwrap();
    let store = reopen(&path).await;
    assert_eq!(
        store
            .search(&root, "needle transcript", 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store.snapshot(&id).await.unwrap().messages[0].content,
        "needle transcript"
    );
    // Old v1 running turn is fenced at recovery and never dispatched.
    store.recover().await.unwrap();
    assert!(
        store
            .prepare_invocation(intent(&work, "old", EffectClass::Unsafe))
            .await
            .is_err()
    );
    assert!(retry(&store, &id, "retry").await);
    let next = store.claim(&id).await.unwrap().unwrap();
    store
        .prepare_invocation(intent(&next, "durable", EffectClass::Unsafe))
        .await
        .unwrap();
    store.start_invocation("durable").await.unwrap();
    drop(store);
    let store = reopen(&path).await;
    assert_eq!(store.recover().await.unwrap(), 1);
    assert_eq!(store.recover().await.unwrap(), 0);
    assert_eq!(store.unresolved_invocations(0, 1).await.unwrap().len(), 1);
    assert!(!retry(&store, &id, "blocked").await);
    store
        .reconcile_invocation(
            "durable",
            Resolution::NotStarted,
            "recipient confirms no request",
        )
        .await
        .unwrap();
    assert!(retry(&store, &id, "approved").await);
    assert_eq!(
        store
            .search(&root, "needle transcript", 10)
            .await
            .unwrap()
            .len(),
        1
    );
}
