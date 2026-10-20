use demi_core::Store;
#[tokio::test]
async fn unsupported_flat_state_never_promotes_saved_delegation_grants() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("flat.db");
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db|db.execute_batch("CREATE TABLE agent_grants(agent_id TEXT,can_spawn INTEGER); INSERT INTO agent_grants VALUES ('old',1); PRAGMA user_version=10;")).await.unwrap();
    db.close().await.unwrap();
    assert!(Store::open(&path).await.is_err());
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| -> tokio_rusqlite::rusqlite::Result<()> {
        assert_eq!(
            db.query_row::<i64, _, _>("SELECT can_spawn FROM agent_grants", [], |r| r.get(0))?,
            1
        );
        assert!(db.prepare("SELECT * FROM conversation_branches").is_err());
        Ok(())
    })
    .await
    .unwrap();
    db.close().await.unwrap();
}
