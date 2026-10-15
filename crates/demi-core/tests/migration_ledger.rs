use std::{path::Path, time::Duration};

use demi_core::{Command, Store};
use tokio::time::{sleep, timeout};

async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(path).await {
                Ok(store) => return store,
                Err(error) if format!("{error:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("open failed: {error:#}"),
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn negative_schema_version_is_rejected_without_initialization() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("negative.db");
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| db.pragma_update(None, "user_version", -1))
        .await
        .unwrap();
    db.close().await.unwrap();
    let error = match Store::open(&path).await {
        Ok(_) => panic!("negative version accepted"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("unsupported database schema version -1"));
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let version: i64 = db
        .call(|db| db.pragma_query_value(None, "user_version", |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(version, -1);
    db.close().await.unwrap();
}

#[tokio::test]
async fn failed_v1_to_v2_migration_rolls_back_schema_and_version_without_losing_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("migrate.db");
    let store = Store::open(&path).await.unwrap();
    let root = store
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
    db.call(|db| {
        db.execute_batch(
            "DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; DROP TABLE native_calls; DROP TABLE workspace_grants; DROP TABLE provider_turns; DROP INDEX invocations_agent; DROP TABLE invocations;
        PRAGMA user_version=1; CREATE INDEX invocations_agent ON agents(id);",
        )
    })
    .await
    .unwrap();
    db.close().await.unwrap();

    let error = timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(&path).await {
                Ok(_) => panic!("migration should fail on conflicting index"),
                Err(error) if format!("{error:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await;
                }
                Err(error) => break error,
            }
        }
    })
    .await
    .unwrap();
    assert!(format!("{error:#}").contains("invocations_agent"));
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| {
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let ledger_tables: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='invocations'",
            [],
            |r| r.get(0),
        )?;
        let roots: i64 =
            db.query_row("SELECT count(*) FROM agents WHERE name='intact'", [], |r| {
                r.get(0)
            })?;
        assert_eq!((version, ledger_tables, roots), (1, 0, 1));
        db.execute_batch("DROP INDEX invocations_agent")
    })
    .await
    .unwrap();
    db.close().await.unwrap();
    let store = reopen(&path).await;
    assert_eq!(store.snapshot(&root).await.unwrap().agent.name, "intact");
    assert!(store.invocations(&root, 0, 10).await.unwrap().is_empty());
}
