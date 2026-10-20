//! Old formats are rejected, never upgraded or removed.
use demi_core::Store;

#[tokio::test]
async fn unsupported_versions_preserve_original_database_contents() {
    for version in [-1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("unsupported.db");
        let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
        db.call(move|db|{db.execute_batch("CREATE TABLE original(data TEXT); INSERT INTO original VALUES ('retained uncertainty');")?;db.pragma_update(None,"user_version",version)}).await.unwrap();
        db.close().await.unwrap();
        let error = Store::open(&path)
            .await
            .err()
            .expect("unsupported format accepted");
        assert!(
            error
                .to_string()
                .contains("unsupported flat conversation storage")
        );
        let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
        db.call(move |db| -> tokio_rusqlite::rusqlite::Result<()> {
            assert_eq!(
                db.pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0))?,
                version
            );
            assert_eq!(
                db.query_row::<String, _, _>("SELECT data FROM original", [], |r| r.get(0))?,
                "retained uncertainty"
            );
            Ok(())
        })
        .await
        .unwrap();
        db.close().await.unwrap();
    }
}
