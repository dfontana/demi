use std::{path::Path, time::Duration};

use demi_core::{AgentState, Command, Store};
use tokio::time::{sleep, timeout};

async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(path).await {
                Ok(store) => return store,
                Err(error) if format!("{error:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("reopen failed: {error:#}"),
            }
        }
    })
    .await
    .expect("database close never released the lock")
}

async fn root(store: &Store, key: &str) -> String {
    store
        .execute(
            key,
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id
}
async fn child(store: &Store, parent: &str, key: &str) -> String {
    store
        .execute(
            key,
            Command::Spawn {
                parent_id: parent.into(),
                name: "child".into(),
                prompt: "initial prompt".into(),
            },
        )
        .await
        .unwrap()
        .agent_id
}

#[tokio::test]
async fn concurrent_claims_have_one_winner() {
    let store = Store::memory().await.unwrap();
    let parent = root(&store, "root").await;
    let id = child(&store, &parent, "child").await;
    let (a, b) = tokio::join!(store.claim(&id), store.claim(&id));
    assert_eq!(
        usize::from(a.unwrap().is_some()) + usize::from(b.unwrap().is_some()),
        1
    );
    assert_eq!(
        store
            .events(0, 100)
            .await
            .unwrap()
            .iter()
            .filter(|e| e.kind == "claimed")
            .count(),
        1
    );
}

#[tokio::test]
async fn future_schema_is_rejected_without_downgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("future.sqlite");
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| db.pragma_update(None, "user_version", 7))
        .await
        .unwrap();
    db.close().await.unwrap();
    let error = Store::open(&path)
        .await
        .err()
        .expect("future schema accepted");
    assert!(
        error
            .to_string()
            .contains("unsupported database schema version 7")
    );
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let version: i64 = db
        .call(|db| db.pragma_query_value(None, "user_version", |row| row.get(0)))
        .await
        .unwrap();
    assert_eq!(version, 7);
    db.close().await.unwrap();
}

#[tokio::test]
async fn reopen_dedupe_lock_and_search_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("agents.db");
    let store = Store::open(&db).await.unwrap();
    let first = store
        .execute(
            "create",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap();
    let repeated = store
        .execute(
            "create",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(first.agent_id, repeated.agent_id);
    assert_eq!(first.event_id, repeated.event_id);
    assert!(
        store
            .execute(
                "create",
                Command::CreateRoot {
                    name: "other".into()
                }
            )
            .await
            .is_err()
    );
    let c = child(&store, &first.agent_id, "spawn").await;
    store
        .execute(
            "send",
            Command::Send {
                target_id: c.clone(),
                source_id: None,
                text: "uniqueword sharedterm".into(),
            },
        )
        .await
        .unwrap();
    let other = root(&store, "other-root").await;
    store
        .execute(
            "send-other",
            Command::Send {
                target_id: other.clone(),
                source_id: None,
                text: "sharedterm".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .search(&first.agent_id, "sharedterm", 50)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store.search(&other, "sharedterm", 50).await.unwrap().len(),
        1
    );
    assert!(
        store
            .execute(
                "cross",
                Command::Send {
                    target_id: c.clone(),
                    source_id: Some(other),
                    text: "forbidden".into()
                }
            )
            .await
            .is_err()
    );
    assert!(
        store
            .execute(
                "invalid",
                Command::Steer {
                    target_id: c.clone(),
                    text: " ".into()
                }
            )
            .await
            .is_err()
    );
    assert!(Store::open(&db).await.is_err());
    let alias = dir.path().join("alias.db");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&db, &alias).unwrap();
        assert!(Store::open(alias).await.is_err());
    }
    let clone = store.clone();
    drop(store);
    assert!(Store::open(&db).await.is_err()); // the clone retains the lock
    drop(clone);
    let reopened = reopen(&db).await;
    assert_eq!(reopened.agents().await.unwrap().len(), 3);
    assert_eq!(
        reopened
            .search(&first.agent_id, "uniqueword", 10)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(reopened.events(0, 100).await.unwrap().len(), 6);
    assert!(
        reopened
            .events(0, 100)
            .await
            .unwrap()
            .iter()
            .any(|e| e.kind == "command_denied" && !e.payload.to_string().contains("uniqueword"))
    );
    assert_eq!(reopened.events(first.event_id, 1).await.unwrap().len(), 1);
}

#[test]
fn lock_probe_process() {
    let Ok(path) = std::env::var("DEMI_LOCK_PROBE_PATH") else {
        return;
    };
    let expected_blocked = std::env::var("DEMI_LOCK_PROBE_BLOCKED").unwrap() == "true";
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let result = runtime.block_on(Store::open(path));
    if expected_blocked {
        let error = result
            .err()
            .expect("second process unexpectedly opened a live DB");
        assert!(format!("{error:#}").contains("already open by another store"));
    } else {
        assert!(result.is_ok(), "database still locked or failed to open");
    }
}

#[tokio::test]
async fn another_process_cannot_open_live_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("process.db");
    let store = Store::open(&db).await.unwrap();
    let check = |blocked: bool| {
        std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("lock_probe_process")
            .env("DEMI_LOCK_PROBE_PATH", &db)
            .env("DEMI_LOCK_PROBE_BLOCKED", blocked.to_string())
            .output()
            .unwrap()
    };
    let blocked = check(true);
    assert!(
        blocked.status.success(),
        "{}",
        String::from_utf8_lossy(&blocked.stderr)
    );
    drop(store);
    let reopened = reopen(&db).await;
    drop(reopened);
    // Wait for the final worker to close, then test the unlocked path in a new process.
    timeout(Duration::from_secs(3), async {
        loop {
            if check(false).status.success() {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn literal_search_and_empty_query_are_safe() {
    let store = Store::memory().await.unwrap();
    let p = root(&store, "search-root").await;
    store
        .execute(
            "unicode",
            Command::Send {
                target_id: p.clone(),
                source_id: None,
                text: "hello \"東京\" OR!".into(),
            },
        )
        .await
        .unwrap();
    for query in ["", "  ", "!", "\"", "hello \"東京\" OR!"] {
        let results = store.search(&p, query, 10).await.unwrap();
        if query == "hello \"東京\" OR!" {
            assert_eq!(results.len(), 1);
        } else if query.trim().is_empty() {
            assert!(results.is_empty());
        }
    }
    assert!(store.search(&p, "hello", 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn frozen_claim_steer_order_and_atomic_child_notification() {
    let store = Store::memory().await.unwrap();
    let p = root(&store, "p").await;
    let c = child(&store, &p, "c").await;
    let work = store.claim(&c).await.unwrap().unwrap();
    assert_eq!(work.mail.len(), 1);
    assert_eq!(work.mail[0].content, "initial prompt");
    assert!(store.claim(&c).await.unwrap().is_none());
    store
        .execute(
            "steer1",
            Command::Steer {
                target_id: c.clone(),
                text: "next one".into(),
            },
        )
        .await
        .unwrap();
    store
        .execute(
            "steer2",
            Command::Steer {
                target_id: c.clone(),
                text: "next two".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.snapshot(&c).await.unwrap().agent.state,
        AgentState::Running
    );
    assert_eq!(work.messages.len(), 1); // the in-flight context cannot see steering
    assert!(store.finish(&work, "first answer", false).await.unwrap());
    assert!(!store.finish(&work, "duplicate", false).await.unwrap());
    let snapshot = store.snapshot(&c).await.unwrap();
    assert_eq!(snapshot.agent.state, AgentState::Ready);
    assert_eq!(
        snapshot
            .mailbox
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        ["next one", "next two"]
    );
    let parent = store.snapshot(&p).await.unwrap();
    assert_eq!(parent.agent.state, AgentState::Idle); // notification is not a trigger
    assert_eq!(parent.mailbox.len(), 1);
    assert_eq!(parent.mailbox[0].kind, "child_completed");
    assert!(parent.messages[0].content.contains("first answer"));
    let next = store.claim(&c).await.unwrap().unwrap();
    assert_eq!(
        next.mail
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        ["next one", "next two"]
    );
    assert!(store.finish(&next, "second answer", false).await.unwrap());
    assert_eq!(store.snapshot(&p).await.unwrap().mailbox.len(), 2);
    store
        .execute(
            "wake-parent",
            Command::Send {
                target_id: p.clone(),
                source_id: None,
                text: "review child".into(),
            },
        )
        .await
        .unwrap();
    let parent_work = store.claim(&p).await.unwrap().unwrap();
    assert_eq!(parent_work.mail.len(), 3);
    assert_eq!(parent_work.mail[0].kind, "child_completed");
}

#[tokio::test]
async fn wait_resume_interrupt_recover_and_fence() {
    let store = Store::memory().await.unwrap();
    let p = root(&store, "p").await;
    store
        .execute(
            "start",
            Command::Send {
                target_id: p.clone(),
                source_id: None,
                text: "ask: what?".into(),
            },
        )
        .await
        .unwrap();
    let w = store.claim(&p).await.unwrap().unwrap();
    assert!(store.finish(&w, "what?", true).await.unwrap());
    assert_eq!(
        store.snapshot(&p).await.unwrap().agent.state,
        AgentState::WaitingInput
    );
    assert!(store.claim(&p).await.unwrap().is_none());
    store
        .execute(
            "resume",
            Command::Send {
                target_id: p.clone(),
                source_id: None,
                text: "yes".into(),
            },
        )
        .await
        .unwrap();
    let w = store.claim(&p).await.unwrap().unwrap();
    assert_eq!(w.mail.len(), 1);
    assert!(store.interrupt(&w, "network lost").await.unwrap());
    assert!(!store.finish(&w, "late output", false).await.unwrap());
    store
        .execute(
            "more",
            Command::Steer {
                target_id: p.clone(),
                text: "more input".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.snapshot(&p).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert!(store.claim(&p).await.unwrap().is_none());
    assert_eq!(store.recover().await.unwrap(), 0);
    store
        .execute(
            "retry",
            Command::Retry {
                target_id: p.clone(),
            },
        )
        .await
        .unwrap();
    assert!(
        store
            .execute(
                "retry2",
                Command::Retry {
                    target_id: p.clone()
                }
            )
            .await
            .is_err()
    );
    let retried = store.claim(&p).await.unwrap().unwrap();
    assert!(retried.generation > w.generation);
    assert_eq!(
        retried
            .mail
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        ["yes", "more input"]
    );
    assert!(!store.interrupt(&w, "stale").await.unwrap());
    assert!(store.finish(&retried, "ok", false).await.unwrap());
    assert!(
        !store
            .snapshot(&p)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.content == "late output")
    );

    store
        .execute(
            "again",
            Command::Steer {
                target_id: p.clone(),
                text: "try".into(),
            },
        )
        .await
        .unwrap();
    let abandoned = store.claim(&p).await.unwrap().unwrap();
    assert_eq!(store.recover().await.unwrap(), 1);
    assert_eq!(store.recover().await.unwrap(), 0);
    assert!(!store.finish(&abandoned, "late", false).await.unwrap());
    assert_eq!(
        store.snapshot(&p).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
}

#[tokio::test]
async fn reopen_recovery_requires_explicit_retry() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("restart.db");
    let store = Store::open(&db).await.unwrap();
    let p = root(&store, "p").await;
    let c = child(&store, &p, "c").await;
    let work = store.claim(&c).await.unwrap().unwrap();
    drop(store);

    let reopened = reopen(&db).await;
    assert_eq!(reopened.recover().await.unwrap(), 1);
    assert!(
        !reopened
            .finish(&work, "orphaned response", false)
            .await
            .unwrap()
    );
    assert_eq!(
        reopened.snapshot(&c).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert!(reopened.claim(&c).await.unwrap().is_none());
    reopened
        .execute(
            "retry",
            Command::Retry {
                target_id: c.clone(),
            },
        )
        .await
        .unwrap();
    let new_work = reopened.claim(&c).await.unwrap().unwrap();
    assert_eq!(new_work.mail.len(), 1);
    assert_eq!(new_work.mail[0].id, work.mail[0].id);
    assert_ne!(new_work.run_id, work.run_id);
    assert!(reopened.finish(&new_work, "done", false).await.unwrap());
    assert_eq!(reopened.snapshot(&p).await.unwrap().mailbox.len(), 1);
}

#[tokio::test]
async fn queued_input_overrides_waiting_input_event() {
    let store = Store::memory().await.unwrap();
    let p = root(&store, "p").await;
    store
        .execute(
            "ask",
            Command::Send {
                target_id: p.clone(),
                source_id: None,
                text: "ask".into(),
            },
        )
        .await
        .unwrap();
    let work = store.claim(&p).await.unwrap().unwrap();
    store
        .execute(
            "steer",
            Command::Steer {
                target_id: p.clone(),
                text: "new instruction".into(),
            },
        )
        .await
        .unwrap();
    store.finish(&work, "question", true).await.unwrap();
    assert_eq!(
        store.snapshot(&p).await.unwrap().agent.state,
        AgentState::Ready
    );
    let events = store.events(0, 100).await.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last.kind, "finished");
    assert_eq!(last.payload["state"], "ready");
    let next = store.claim(&p).await.unwrap().unwrap();
    assert_eq!(next.mail.len(), 1);
    assert_eq!(next.mail[0].content, "new instruction");
}

#[tokio::test]
async fn cancellation_fences_entire_subtree_and_preserves_mail() {
    let store = Store::memory().await.unwrap();
    let p = root(&store, "p").await;
    let c = child(&store, &p, "c").await;
    let grandchild = child(&store, &c, "grandchild").await;
    let w = store.claim(&c).await.unwrap().unwrap();
    store
        .execute(
            "steer",
            Command::Steer {
                target_id: c.clone(),
                text: "while running".into(),
            },
        )
        .await
        .unwrap();
    store
        .execute(
            "cancel",
            Command::Cancel {
                target_id: p.clone(),
            },
        )
        .await
        .unwrap();
    for id in [&p, &c, &grandchild] {
        let snapshot = store.snapshot(id).await.unwrap();
        assert_eq!(snapshot.agent.state, AgentState::Cancelled);
        assert!(store.claim(id).await.unwrap().is_none());
    }
    assert!(!store.finish(&w, "too late", false).await.unwrap());
    assert_eq!(store.snapshot(&c).await.unwrap().mailbox.len(), 2);
    assert!(
        store
            .execute(
                "send",
                Command::Send {
                    target_id: grandchild,
                    source_id: None,
                    text: "no".into()
                }
            )
            .await
            .is_err()
    );
    assert!(
        store
            .execute(
                "retry",
                Command::Retry {
                    target_id: c.clone()
                }
            )
            .await
            .is_err()
    );
    assert_eq!(store.recover().await.unwrap(), 0);
}
