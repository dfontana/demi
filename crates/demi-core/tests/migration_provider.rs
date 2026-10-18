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
async fn v2_to_v8_retains_transcript_and_fts() {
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
    db.call(|db| db.execute_batch("DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; DROP TABLE native_calls; DROP TABLE workspace_grants; DROP TABLE provider_turns; PRAGMA user_version=2;"))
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
    assert_eq!(version, 10);
}

#[tokio::test]
async fn malformed_native_schema_fails_v4_to_v5_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad-native.sqlite");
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
    db.call(|db| db.execute_batch("DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; DROP TABLE native_calls; DROP TABLE workspace_grants; CREATE TABLE native_calls(invocation_id TEXT, agent_id TEXT, call_id TEXT, name TEXT, arguments TEXT, grant_epoch INTEGER, result TEXT); PRAGMA user_version=4;"))
        .await.unwrap();
    db.close().await.unwrap();
    let error = timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(&path).await {
                Err(error) if format!("{error:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                result => break result,
            }
        }
    })
    .await
    .unwrap();
    assert!(
        error.is_err(),
        "accepted table missing native uniqueness/foreign keys"
    );
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let lookup = id.clone();
    db.call(move |db| {
        let v: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let name: String = db.query_row("SELECT name FROM agents WHERE id=?1", [&lookup], |r| {
            r.get(0)
        })?;
        let grants: i64 = db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE name='workspace_grants'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!((v, name.as_str(), grants), (4, "intact", 0));
        db.execute_batch("DROP TABLE native_calls")
    })
    .await
    .unwrap();
    db.close().await.unwrap();
    assert_eq!(
        reopen(&path).await.snapshot(&id).await.unwrap().agent.name,
        "intact"
    );
}

#[tokio::test]
async fn v5_to_v8_adds_separate_closure_evidence_without_losing_existing_native_calls() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v5-native.sqlite");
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
    let original = id.clone();
    let intent = serde_json::json!({
        "id":"native:old-run", "run_id":"old-run", "agent_id":id,
        "generation":0, "class":"read_only", "version":"native-read-v1",
        "target":"read_file", "scope":"scope", "policy":"workspace-grant-v1",
        "operation_fingerprint":"old-run", "recipient_key":null, "retry_of":null
    })
    .to_string();
    db.call(move |db| {
        db.execute_batch(
            "DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; ALTER TABLE native_calls RENAME TO native_calls_v6;
            DROP INDEX native_calls_agent;
            CREATE TABLE native_calls(invocation_id TEXT PRIMARY KEY REFERENCES invocations(id),
                agent_id TEXT NOT NULL REFERENCES agents(id), call_id TEXT NOT NULL,
                name TEXT NOT NULL, arguments TEXT NOT NULL, grant_epoch INTEGER, result TEXT,
                UNIQUE(agent_id,call_id));
            CREATE INDEX native_calls_agent ON native_calls(agent_id,call_id);
            DROP TABLE native_calls_v6;
            PRAGMA user_version=5;",
        )?;
        db.execute(
            "INSERT INTO runs(id,agent_id,generation,state,task_epoch,task_attempt)
            VALUES ('old-run',?1,0,'interrupted',1,1)",
            [&id],
        )?;
        db.execute(
            "INSERT INTO invocations(id,run_id,agent_id,generation,intent,state)
            VALUES ('native:old-run','old-run',?1,0,?2,'unknown')",
            tokio_rusqlite::rusqlite::params![id, intent],
        )?;
        db.execute(
            "INSERT INTO native_calls(invocation_id,agent_id,call_id,name,arguments,grant_epoch)
            VALUES ('native:old-run',?1,'old-call','read_file','{}',1)",
            [&id],
        )?;
        Ok::<_, tokio_rusqlite::rusqlite::Error>(())
    })
    .await
    .unwrap();
    db.close().await.unwrap();
    let store = reopen(&path).await;
    assert_eq!(
        store.snapshot(&original).await.unwrap().agent.name,
        "intact"
    );
    let native = store.invocations(&original, 0, 5).await.unwrap();
    assert_eq!(native[0].native_call.as_ref().unwrap().call_id, "old-call");
    assert_eq!(
        native[0].native_call.as_ref().unwrap().recovery_evidence,
        None
    );
    drop(store);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let version: i64 = db
        .call(|db| db.pragma_query_value(None, "user_version", |r| r.get(0)))
        .await
        .unwrap();
    assert_eq!(version, 10);
}

#[tokio::test]
async fn failed_v5_to_v6_rolls_back_version_and_keeps_agent_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad-v5.sqlite");
    let store = Store::open(&path).await.unwrap();
    let id = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "still intact".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    drop(store);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| db.execute_batch("DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; DROP TABLE native_calls; PRAGMA user_version=5;"))
        .await
        .unwrap();
    db.close().await.unwrap();
    let failed = timeout(Duration::from_secs(3), async {
        loop {
            match Store::open(&path).await {
                Err(e) if format!("{e:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                result => return result,
            }
        }
    })
    .await
    .unwrap();
    assert!(failed.is_err(), "accepted missing v5 native table");
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let lookup = id.clone();
    db.call(move |db| {
        let v: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let name: String = db.query_row("SELECT name FROM agents WHERE id=?1", [&lookup], |r| r.get(0))?;
        assert_eq!((v, name.as_str()), (5, "still intact"));
        db.execute_batch("CREATE TABLE native_calls(invocation_id TEXT PRIMARY KEY REFERENCES invocations(id),
            agent_id TEXT NOT NULL REFERENCES agents(id), call_id TEXT NOT NULL,
            name TEXT NOT NULL, arguments TEXT NOT NULL, grant_epoch INTEGER, result TEXT,
            UNIQUE(agent_id,call_id)); CREATE INDEX native_calls_agent ON native_calls(agent_id,call_id);")
    }).await.unwrap();
    db.close().await.unwrap();
    assert_eq!(
        reopen(&path).await.snapshot(&id).await.unwrap().agent.name,
        "still intact"
    );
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
    db.call(|db| db.execute_batch("DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; DROP TABLE native_calls; DROP TABLE workspace_grants; DROP TABLE provider_turns; CREATE TABLE provider_turns(x TEXT); PRAGMA user_version=2;"))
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
