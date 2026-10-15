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
async fn owner_grant_inspection_is_read_only_and_survives_reopen() {
    use demi_core::store::WorkspaceGrant;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("inspection.sqlite");
    let store = Store::open(&path).await.unwrap();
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
                prompt: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    // Keep an interrupted run pending: inspection must not recover or schedule it.
    let _work = store.claim(&child).await.unwrap().unwrap();
    let snapshot = serde_json::to_value(store.snapshot(&child).await.unwrap()).unwrap();
    let events = serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap();
    let ungranted = WorkspaceGrant {
        agent_id: child.clone(),
        scope: None,
        epoch: 0,
    };
    for _ in 0..2 {
        assert_eq!(store.workspace_grant(&child).await.unwrap(), ungranted);
    }
    for invalid in [
        "".to_owned(),
        "missing".into(),
        "a".repeat(129),
        "\0".into(),
    ] {
        assert!(store.workspace_grant(&invalid).await.is_err());
    }
    assert_eq!(
        serde_json::to_value(store.snapshot(&child).await.unwrap()).unwrap(),
        snapshot
    );
    assert_eq!(
        serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap(),
        events
    );
    // Inspection must also support legacy opaque scopes without looking up a
    // registration, reconstructing a filesystem capability, or asserting validity.
    store
        .set_workspace_grant(&root, Some("legacy-scope"))
        .await
        .unwrap();
    let mut expected = WorkspaceGrant {
        agent_id: root.clone(),
        scope: Some("legacy-scope".into()),
        epoch: 1,
    };
    assert_eq!(store.workspace_grant(&root).await.unwrap(), expected);
    assert_eq!(store.workspace_grant(&child).await.unwrap(), ungranted);
    store
        .set_workspace_grant(&root, Some("legacy-scope"))
        .await
        .unwrap();
    expected.epoch = 2;
    assert_eq!(store.workspace_grant(&root).await.unwrap(), expected);
    store.revoke_registered_workspace(&root).await.unwrap();
    expected.scope = None;
    expected.epoch = 3;
    assert_eq!(store.workspace_grant(&root).await.unwrap(), expected);
    drop(store);
    let store = reopen(&path).await;
    assert_eq!(store.workspace_grant(&root).await.unwrap(), expected);
    assert_eq!(store.workspace_grant(&child).await.unwrap(), ungranted);
    assert_eq!(
        serde_json::to_value(store.snapshot(&child).await.unwrap()).unwrap(),
        snapshot
    );
    let registration = store
        .register_workspace(temp.path().to_str().unwrap(), "opaque-policy")
        .await
        .unwrap();
    store
        .grant_registered_workspace(&root, &registration.scope, "opaque-policy")
        .await
        .unwrap();
    expected.scope = Some(registration.scope);
    expected.epoch = 4;
    assert_eq!(store.workspace_grant(&root).await.unwrap(), expected);
    drop(store);
    let store = reopen(&path).await;
    assert_eq!(store.workspace_grant(&root).await.unwrap(), expected);
    drop(store);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(move |db| {
        let count: i64 = db.query_row(
            "SELECT count(*) FROM workspace_grants WHERE agent_id=?1",
            [&child],
            |r| r.get(0),
        )?;
        assert_eq!(count, 0, "inspection must not create a grant row");
        Ok::<_, tokio_rusqlite::rusqlite::Error>(())
    })
    .await
    .unwrap();
    db.close().await.unwrap();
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
    db.call(|db| db.execute_batch("DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; DROP TABLE workspace_registrations; PRAGMA user_version=6;"))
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
    db.call(|db| db.execute_batch("DROP TABLE approval_calls; DROP TABLE approvals; DROP TABLE effect_grants; DROP TABLE workspace_registrations; CREATE TABLE workspace_registrations(scope TEXT); PRAGMA user_version=6;")).await.unwrap();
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
