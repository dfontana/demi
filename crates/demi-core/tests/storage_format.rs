use demi_core::{Command, Store};
use tokio_rusqlite::Connection;

#[tokio::test]
async fn nonempty_unversioned_databases_are_rejected_without_initialization_or_journal_changes() {
    for ddl in [
        "CREATE TABLE unrelated(value TEXT); INSERT INTO unrelated VALUES ('sentinel'); CREATE INDEX unrelated_value ON unrelated(value); CREATE TRIGGER retain_sentinel AFTER INSERT ON unrelated BEGIN SELECT 1; END;",
        "CREATE VIEW lone_view AS SELECT 'sentinel' AS value;",
        // '_' is not a wildcard in the sqlite_ internal-object prefix.
        "CREATE TABLE sqliteXsentinel(value TEXT); INSERT INTO sqliteXsentinel VALUES ('sentinel');",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("unversioned.db");
        let db = Connection::open(&path).await.unwrap();
        db.call(move |db| db.execute_batch(ddl)).await.unwrap();
        let schema = db
            .call(|db| {
                db.prepare("SELECT type,name,sql FROM sqlite_schema ORDER BY type,name")?
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    })?
                    .collect::<tokio_rusqlite::rusqlite::Result<Vec<_>>>()
            })
            .await
            .unwrap();
        db.close().await.unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let error = Store::open(&path)
            .await
            .err()
            .expect("unrelated format-0 database accepted");
        assert!(error.to_string().contains("unsupported flat conversation storage; use new disposable state (no files were deleted)"), "{error:#}");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            bytes,
            "unsupported database bytes changed"
        );
        let db = Connection::open(&path).await.unwrap();
        db.call(move |db| -> tokio_rusqlite::rusqlite::Result<()> {
            assert_eq!(
                db.pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0))?,
                0
            );
            assert_eq!(
                db.pragma_query_value::<String, _>(None, "journal_mode", |r| r.get(0))?,
                "delete"
            );
            let actual = db
                .prepare("SELECT type,name,sql FROM sqlite_schema ORDER BY type,name")?
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<tokio_rusqlite::rusqlite::Result<Vec<_>>>()?;
            assert_eq!(actual, schema);
            let query = if ddl.contains("lone_view") {
                "SELECT value FROM lone_view"
            } else if ddl.contains("sqliteXsentinel") {
                "SELECT value FROM sqliteXsentinel"
            } else {
                "SELECT value FROM unrelated"
            };
            assert_eq!(
                db.query_row::<String, _, _>(query, [], |r| r.get(0))?,
                "sentinel"
            );
            assert!(db.prepare("SELECT * FROM agents").is_err());
            Ok(())
        })
        .await
        .unwrap();
        db.close().await.unwrap();
    }
}

#[tokio::test]
async fn empty_file_and_memory_initialize_and_current_format_reopens() {
    let memory = Store::memory().await.unwrap();
    assert!(memory.agents().await.unwrap().is_empty());
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("empty.db");
    std::fs::write(&path, []).unwrap();
    let store = Store::open(&path).await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "current".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    drop(store);
    let store = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match Store::open(&path).await {
                Ok(store) => break store,
                Err(error) if error.to_string().contains("already open") => {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await
                }
                Err(error) => panic!("{error:#}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(store.snapshot(&root).await.unwrap().agent.name, "current");
    let db = Connection::open(&path).await.unwrap();
    assert_eq!(
        db.call(|db| db.pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0)))
            .await
            .unwrap(),
        11
    );
    db.close().await.unwrap();
}
