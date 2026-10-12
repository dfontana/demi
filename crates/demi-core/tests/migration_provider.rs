use demi_core::{Command, Store};
use std::{path::Path, time::Duration};
use tokio::time::{sleep, timeout};

async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(path).await {
                Ok(store) => return store,
                Err(_) => sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn v2_to_v4_retains_transcript_and_fts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v2.sqlite");
    let store = Store::open(&path).await.unwrap();
    let id = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "send",
            Command::Send {
                target_id: id.clone(),
                source_id: None,
                text: "migration marker".into(),
            },
        )
        .await
        .unwrap();
    drop(store);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| db.execute_batch("DROP TABLE provider_turns; PRAGMA user_version=2;"))
        .await
        .unwrap();
    db.close().await.unwrap();
    let store = reopen(&path).await;
    assert_eq!(
        store.snapshot(&id).await.unwrap().messages[0].content,
        "migration marker"
    );
    assert_eq!(
        store
            .search(&id, "migration marker", 5)
            .await
            .unwrap()
            .len(),
        1
    );
    drop(store);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let version: i64 = db
        .call(|db| db.pragma_query_value(None, "user_version", |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(version, 4);
}

#[tokio::test]
async fn failed_v2_to_v3_rolls_back_version_and_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("conflict.sqlite");
    let store = Store::open(&path).await.unwrap();
    let id = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "intact".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    drop(store);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| db.execute_batch("DROP TABLE provider_turns; CREATE TABLE provider_turns(x TEXT); PRAGMA user_version=2;"))
        .await.unwrap();
    db.close().await.unwrap();
    let error = timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(&path).await {
                Err(e) if format!("{e:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                result => break result,
            }
        }
    })
    .await
    .unwrap();
    assert!(error.is_err());
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let lookup_id = id.clone();
    db.call(move |db| {
        let v: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        assert_eq!(v, 2);
        let name: String =
            db.query_row("SELECT name FROM agents WHERE id=?1", [&lookup_id], |r| {
                r.get(0)
            })?;
        assert_eq!(name, "intact");
        db.execute_batch("DROP TABLE provider_turns")
    })
    .await
    .unwrap();
    db.close().await.unwrap();
    let store = reopen(&path).await;
    assert_eq!(store.snapshot(&id).await.unwrap().agent.name, "intact");
}
