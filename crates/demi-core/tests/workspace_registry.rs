use std::{path::Path, time::Duration};

use demi_core::{Command, Store};
use tokio::time::{sleep, timeout};

async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Err(e) if format!("{e:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                result => return result.unwrap(),
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn fresh_scopes_checked_grants_and_child_no_inheritance() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "r",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let child = store
        .execute(
            "c",
            Command::Spawn {
                parent_id: root.clone(),
                name: "child".into(),
                prompt: "hello".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    assert!(store.register_workspace("relative", "v1").await.is_err());
    let workspace = tempfile::tempdir().unwrap();
    let workspace_path = workspace.path().to_str().unwrap();
    let first = store
        .register_workspace(workspace_path, "v1")
        .await
        .unwrap();
    let next = store
        .register_workspace(workspace_path, "v2")
        .await
        .unwrap();
    assert_ne!(first.scope, next.scope);
    assert_eq!(store.registered_workspaces().await.unwrap().len(), 2);
    assert!(
        store
            .grant_registered_workspace(&root, "unknown", "v1")
            .await
            .is_err()
    );
    assert!(
        store
            .grant_registered_workspace("unknown", &first.scope, "v1")
            .await
            .is_err()
    );
    assert!(
        store
            .grant_registered_workspace(&root, &first.scope, "v2")
            .await
            .is_err()
    );
    store
        .grant_registered_workspace(&root, &first.scope, "v1")
        .await
        .unwrap();
    assert_eq!(store.native_tools(&root).await.unwrap().len(), 3);
    assert!(store.native_tools(&child).await.unwrap().is_empty());
    store
        .grant_registered_workspace(&root, &next.scope, "v2")
        .await
        .unwrap();
    store.revoke_registered_workspace(&root).await.unwrap();
    assert!(store.native_tools(&root).await.unwrap().is_empty());
}

#[tokio::test]
async fn v6_upgrade_preserves_agents_and_grants_and_malformed_migration_rolls_back() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("store.sqlite");
    let store = Store::open(&path).await.unwrap();
    let agent = store
        .execute(
            "r",
            Command::CreateRoot {
                name: "kept".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&agent, Some("old-trusted-scope"))
        .await
        .unwrap();
    drop(store);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| db.execute_batch("DROP TABLE workspace_registrations; PRAGMA user_version=6;"))
        .await
        .unwrap();
    db.close().await.unwrap();
    let store = reopen(&path).await;
    assert_eq!(store.snapshot(&agent).await.unwrap().agent.name, "kept");
    assert_eq!(store.native_tools(&agent).await.unwrap().len(), 3);
    assert!(store.registered_workspaces().await.unwrap().is_empty());
    let workspace_path = temp.path().to_str().unwrap();
    let scope = store
        .register_workspace(workspace_path, "v1")
        .await
        .unwrap()
        .scope;
    assert_eq!(
        store.registered_workspace(&scope).await.unwrap().root,
        workspace_path
    );
    drop(store);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(|db| db.execute_batch("DROP TABLE workspace_registrations; CREATE TABLE workspace_registrations(scope TEXT); PRAGMA user_version=6;")).await.unwrap();
    db.close().await.unwrap();
    let failed = timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(&path).await {
                Err(e) if format!("{e:#}").contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                other => return other,
            }
        }
    })
    .await
    .unwrap();
    assert!(failed.is_err());
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    let lookup = agent.clone();
    db.call(move |db| {
        let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let name: String = db.query_row("SELECT name FROM agents WHERE id=?1", [&lookup], |r| {
            r.get(0)
        })?;
        let scope: String = db.query_row(
            "SELECT scope FROM workspace_grants WHERE agent_id=?1",
            [&lookup],
            |r| r.get(0),
        )?;
        assert_eq!(
            (version, name.as_str(), scope.as_str()),
            (6, "kept", "old-trusted-scope")
        );
        Ok::<_, tokio_rusqlite::rusqlite::Error>(())
    })
    .await
    .unwrap();
    db.close().await.unwrap();
}
