#![cfg(target_os = "linux")]
use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

use demi_core::{
    Command, EffectKind, Store,
    native::{NativeToolHost, NativeToolResult},
    provider::ProposedToolCall,
};
use demi_workspace::{
    readonly::{Data, Error, Request},
    registration,
};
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
async fn persisted_reconstruction_and_replacement_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("allowed.txt"), "pinned content").unwrap();
    std::fs::create_dir(root.join("ignored")).unwrap();
    std::fs::write(root.join("ignored/hidden.txt"), "must remain denied").unwrap();
    let db = dir.path().join("db.sqlite");
    let store = Store::open(&db).await.unwrap();
    let agent = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    assert!(
        registration::register(&store, Path::new("relative"), vec![])
            .await
            .is_err()
    );
    assert!(
        registration::register(&store, &root, vec!["../escape".into()])
            .await
            .is_err()
    );
    let registration = registration::register(&store, &root, vec!["ignored".into()])
        .await
        .unwrap();
    let changed_policy = registration::register(&store, &root, vec!["different".into()])
        .await
        .unwrap();
    assert_ne!(registration.scope, changed_policy.scope);
    assert!(!registration.descriptor.contains("pinned content"));
    registration::grant(&store, &agent, &registration.scope)
        .await
        .unwrap();
    drop(store);
    let store = reopen(&db).await;
    let host = registration::read_host(&store, &registration.scope)
        .await
        .unwrap();
    let output = host.execute(
        &registration.scope,
        "native:restart",
        &ProposedToolCall {
            id: "call".into(),
            name: "read_file".into(),
            arguments_json: r#"{"path":"allowed.txt","max_bytes":128}"#.into(),
        },
        &AtomicBool::new(false),
    );
    assert!(
        matches!(output, NativeToolResult::Output(ref text) if text.contains("pinned content"))
    );
    let read = registration::reconstruct(&store, &registration.scope)
        .await
        .unwrap();
    assert_eq!(
        read.execute(
            "invocation",
            Request::ReadFile {
                path: "allowed.txt".into(),
                max_bytes: 128
            },
            &AtomicBool::new(false)
        )
        .unwrap()
        .data,
        Data::Text {
            text: "pinned content".into()
        }
    );
    assert!(
        read.execute(
            "ignored-check",
            Request::ReadFile {
                path: "ignored/hidden.txt".into(),
                max_bytes: 128
            },
            &AtomicBool::new(false)
        )
        .is_err()
    );
    assert_eq!(store.native_tools(&agent).await.unwrap().len(), 3);
    drop(read);
    drop(host);
    std::fs::rename(&root, dir.path().join("moved")).unwrap();
    assert!(
        registration::reconstruct(&store, &registration.scope)
            .await
            .is_err()
    );
    assert!(
        registration::grant_write(&store, &agent, &registration.scope)
            .await
            .is_err()
    );
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("allowed.txt"), "replacement").unwrap();
    assert!(
        registration::read_host(&store, &registration.scope)
            .await
            .is_err()
    );
    assert!(
        registration::reconstruct(&store, &registration.scope)
            .await
            .is_err()
    );
    assert!(
        registration::grant(&store, &agent, &registration.scope)
            .await
            .is_err()
    );
    let before = store.effect_grant(&agent, EffectKind::Write).await.unwrap();
    assert!(
        registration::grant_write(&store, &agent, &registration.scope)
            .await
            .is_err()
    );
    assert_eq!(
        store.effect_grant(&agent, EffectKind::Write).await.unwrap(),
        before
    );
    std::fs::remove_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(dir.path().join("moved"), &root).unwrap();
    assert!(
        registration::grant_write(&store, &agent, &registration.scope)
            .await
            .is_err()
    );
    assert_eq!(
        store.effect_grant(&agent, EffectKind::Write).await.unwrap(),
        before
    );
    assert!(
        registration::reconstruct(&store, &registration.scope)
            .await
            .is_err()
    );
    assert!(
        registration::grant(&store, &agent, &registration.scope)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn root_spelling_cannot_bypass_symlink_replacement_denial() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let store = Store::memory().await.unwrap();
    let agent = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let mut registrations = Vec::new();
    for suffix in ["", "/", "/."] {
        let spelling = format!("{}{suffix}", root.display());
        let reg = registration::register(&store, Path::new(&spelling), vec![])
            .await
            .unwrap();
        assert!(registration::reconstruct(&store, &reg.scope).await.is_ok());
        registrations.push(reg);
    }
    // Point at exactly the same inode, so only no-symlink resolution (not the
    // identity comparison) can reject this substitution.
    let moved = dir.path().join("moved");
    std::fs::rename(&root, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &root).unwrap();
    for reg in registrations {
        assert!(registration::reconstruct(&store, &reg.scope).await.is_err());
        assert!(registration::read_host(&store, &reg.scope).await.is_err());
        assert!(
            registration::grant_write(&store, &agent, &reg.scope)
                .await
                .is_err()
        );
        assert!(
            registration::grant(&store, &agent, &reg.scope)
                .await
                .is_err()
        );
        assert!(
            registration::register(&store, Path::new(&reg.root), vec![])
                .await
                .is_err()
        );
    }
    // A symlinked ancestor is rejected as well, not just a final-component link.
    std::fs::create_dir(moved.join("child")).unwrap();
    assert!(
        registration::register(&store, &root.join("child"), vec![])
            .await
            .is_err()
    );
    assert!(store.native_tools(&agent).await.unwrap().is_empty());
}

#[tokio::test]
async fn policy_versions_survive_reopen_without_silent_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("blocked.txt"), "fixture content").unwrap();
    std::fs::write(root.join(".gitignore"), "blocked.txt\n").unwrap();
    let db = dir.path().join("db.sqlite");
    let store = Store::open(&db).await.unwrap();
    let agent = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let current = registration::register(&store, &root, vec![]).await.unwrap();
    let mut descriptor: serde_json::Value = serde_json::from_str(&current.descriptor).unwrap();
    assert_eq!(descriptor["version"], 2);
    assert!(!current.descriptor.contains("blocked.txt"));
    // The old adapter emitted this exact descriptor shape. Use the public Store
    // API rather than mutating SQLite or relying on internal registration IDs.
    descriptor["version"] = serde_json::json!(1);
    let legacy = store
        .register_workspace(root.to_str().unwrap(), &descriptor.to_string())
        .await
        .unwrap();
    assert_ne!(current.scope, legacy.scope);
    drop(store);
    let store = reopen(&db).await;
    assert_eq!(
        store
            .registered_workspace(&legacy.scope)
            .await
            .unwrap()
            .descriptor,
        legacy.descriptor
    );
    assert_eq!(
        store
            .registered_workspace(&current.scope)
            .await
            .unwrap()
            .descriptor,
        current.descriptor
    );
    let current_read = registration::reconstruct(&store, &current.scope)
        .await
        .unwrap();
    let legacy_read = registration::reconstruct(&store, &legacy.scope)
        .await
        .unwrap();
    let read = |capability: &demi_workspace::readonly::ReadOnly| {
        capability.execute(
            "public-api-call",
            Request::ReadFile {
                path: "blocked.txt".into(),
                max_bytes: 128,
            },
            &AtomicBool::new(false),
        )
    };
    assert_eq!(read(&current_read), Err(Error::Denied));
    assert_eq!(
        read(&legacy_read).unwrap().data,
        Data::Text {
            text: "fixture content".into()
        }
    );
    for scope in [&legacy.scope, &current.scope] {
        registration::grant_write(&store, &agent, scope)
            .await
            .unwrap();
        assert_eq!(
            store
                .effect_grant(&agent, EffectKind::Write)
                .await
                .unwrap()
                .scope
                .as_ref(),
            Some(scope)
        );
    }
    // V2 intentionally observes repository rules afresh, without rebinding the
    // opaque scope, changing its descriptor, or mutating grants.
    std::fs::write(root.join(".gitignore"), "!blocked.txt\n").unwrap();
    assert!(read(&current_read).is_ok());
    std::fs::write(root.join(".gitignore"), "[malformed\n").unwrap();
    assert_eq!(read(&current_read), Err(Error::Limit));
    assert!(read(&legacy_read).is_ok());
    // Configuration validates descriptors, not target contents or mutable repository rules.
    registration::grant_write(&store, &agent, &current.scope)
        .await
        .unwrap();
    assert_eq!(
        store
            .registered_workspace(&current.scope)
            .await
            .unwrap()
            .descriptor,
        current.descriptor
    );
}

#[tokio::test]
async fn malformed_or_unsupported_saved_policy_never_reconstructs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let db = dir.path().join("db.sqlite");
    let store = Store::open(&db).await.unwrap();
    let agent = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let reg = registration::register(&store, &root, vec![]).await.unwrap();
    registration::grant_write(&store, &agent, &reg.scope)
        .await
        .unwrap();
    let before = store.effect_grant(&agent, EffectKind::Write).await.unwrap();
    assert!(
        store
            .register_workspace("relative", &reg.descriptor)
            .await
            .is_err()
    );
    assert_eq!(
        store.effect_grant(&agent, EffectKind::Write).await.unwrap(),
        before
    );
    for scope in ["", "unknown", "bad\x1b[31m", &"x".repeat(129)] {
        assert!(
            registration::grant_write(&store, &agent, scope)
                .await
                .is_err()
        );
        assert_eq!(
            store.effect_grant(&agent, EffectKind::Write).await.unwrap(),
            before
        );
    }
    let valid: serde_json::Value = serde_json::from_str(&reg.descriptor).unwrap();
    let mut descriptors = vec!["{".to_owned()];
    // Keep all other fields valid so each rejection exercises the intended check.
    for (pointer, replacement) in [
        ("/version", serde_json::json!(3)),
        ("/ignored", serde_json::json!(["../escape"])),
        (
            "/identity/boot",
            serde_json::json!("00000000-0000-0000-0000-000000000000"),
        ),
        ("/identity/mount", serde_json::json!(0)),
        ("/identity/inode", serde_json::json!(0)),
        ("/identity/birth_seconds", serde_json::json!(0)),
        ("/identity/birth_nanos", serde_json::json!(1_000_000_000)),
    ] {
        let mut value = valid.clone();
        *value.pointer_mut(pointer).unwrap() = replacement;
        descriptors.push(value.to_string());
    }
    let mut unknown_field = valid;
    unknown_field["secret_tokens"] = serde_json::json!(["synthetic-secret"]);
    descriptors.push(unknown_field.to_string());
    for descriptor in descriptors {
        // The host-neutral Store accepts opaque descriptors. Its public API must
        // not let malformed or incompatible adapter data bypass reconstruction.
        let malformed = store
            .register_workspace(root.to_str().unwrap(), &descriptor)
            .await
            .unwrap();
        assert!(
            registration::reconstruct(&store, &malformed.scope)
                .await
                .is_err()
        );
        assert!(
            registration::grant_write(&store, &agent, &malformed.scope)
                .await
                .is_err()
        );
        assert_eq!(
            store.effect_grant(&agent, EffectKind::Write).await.unwrap(),
            before
        );
        assert!(
            registration::grant(&store, &agent, &malformed.scope)
                .await
                .is_err()
        );
    }
    assert!(store.native_tools(&agent).await.unwrap().is_empty());
    assert!(registration::reconstruct(&store, &reg.scope).await.is_ok());
}
