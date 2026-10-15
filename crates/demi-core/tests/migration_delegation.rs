use demi_core::{Command, Store};
use std::time::Duration;

#[tokio::test]
async fn schema_four_malformed_partial_upgrade_rolls_back_fts_and_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schema4.sqlite");
    let store = Store::open(&path).await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "migrate".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "mail",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "fts marker".into(),
            },
        )
        .await
        .unwrap();
    drop(store);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| {
        db.execute_batch("DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; DROP TABLE native_calls; DROP TABLE workspace_grants; DROP TABLE waits; CREATE TABLE waits(x TEXT); PRAGMA user_version=3;")
    })
    .await
    .unwrap();
    db.close().await.unwrap();
    let error = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(&path).await {
                Err(e) if format!("{e:#}").contains("already open") => {
                    tokio::time::sleep(Duration::from_millis(5)).await
                }
                result => break result,
            }
        }
    })
    .await
    .unwrap();
    assert!(error.is_err(), "malformed wait table accepted");
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let version: i64 = db
        .call(|db| db.pragma_query_value(None, "user_version", |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(version, 3);
    db.call(|db| db.execute_batch("DROP TABLE waits"))
        .await
        .unwrap();
    db.close().await.unwrap();
    let reopened = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(db) = Store::open(&path).await {
                break db;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        reopened.search(&root, "fts marker", 3).await.unwrap().len(),
        1
    );
    assert_eq!(reopened.snapshot(&root).await.unwrap().mailbox.len(), 1);
}
