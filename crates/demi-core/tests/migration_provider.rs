use demi_core::Store;
#[tokio::test]
async fn unsupported_flat_state_preserves_unknown_provider_and_native_observations() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("flat.db");
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db|db.execute_batch("CREATE TABLE invocations(id TEXT,state TEXT,evidence TEXT); INSERT INTO invocations VALUES ('provider','unknown','billing may have occurred'),('native','unknown','old process may remain'); PRAGMA user_version=10;")).await.unwrap();
    db.close().await.unwrap();
    assert!(Store::open(&path).await.is_err());
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| -> tokio_rusqlite::rusqlite::Result<()> {
        assert_eq!(
            db.query_row::<i64, _, _>(
                "SELECT count(*) FROM invocations WHERE state='unknown' AND evidence IS NOT NULL",
                [],
                |r| r.get(0)
            )?,
            2
        );
        assert!(db.prepare("SELECT * FROM conversation_branches").is_err());
        Ok(())
    })
    .await
    .unwrap();
    db.close().await.unwrap();
}
