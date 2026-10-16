//! Public startup preparation is inert and precedes provider construction.
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use demi_core::{
    Command, EffectClass, EffectKind, InvocationIntent, Provider, ScriptedProvider, Store,
};
use demi_workspace::startup;

fn provider() -> anyhow::Result<Arc<dyn Provider>> {
    Ok(Arc::new(ScriptedProvider::new(std::time::Duration::ZERO)))
}
async fn root(store: &Store, name: &str) -> String {
    let id = store
        .execute(
            &format!("create-{name}"),
            Command::CreateRoot { name: name.into() },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            &format!("send-{name}"),
            Command::Send {
                target_id: id.clone(),
                source_id: None,
                text: "begin".into(),
            },
        )
        .await
        .unwrap();
    id
}
async fn start_provider(store: &Store, id: &str) {
    let (work, _) = store.claim_authorized(id).await.unwrap().unwrap();
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: "private-started-provider".into(),
                run_id: work.run_id.clone(),
                agent_id: id.into(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "1".into(),
                target: "offline".into(),
                scope: "provider".into(),
                policy: "explicit".into(),
                operation_fingerprint: work.run_id,
                recipient_key: None,
                retry_of: None,
            },
            Some(demi_core::ProviderSelection {
                provider: "offline".into(),
                model: "fixture".into(),
            }),
        )
        .await
        .unwrap();
    assert!(
        store
            .start_invocation("private-started-provider")
            .await
            .unwrap()
    );
}
async fn durable(store: &Store, ready: &str, running: &str) -> String {
    format!(
        "{:?}{:?}{:?}{:?}{:?}{:?}",
        store.agents().await.unwrap(),
        store.snapshot(ready).await.unwrap(),
        store.snapshot(running).await.unwrap(),
        store.invocations(running, 0, 100).await.unwrap(),
        store.events(0, 100).await.unwrap(),
        store.effect_grant(ready, EffectKind::Write).await.unwrap()
    )
}

#[tokio::test]
async fn default_and_provider_factory_failure_are_safe_and_inert() {
    let store = Store::memory().await.unwrap();
    let ready = root(&store, "ready").await;
    let running = root(&store, "running").await;
    start_provider(&store, &running).await;
    let before = durable(&store, &ready, &running).await;
    let calls = AtomicUsize::new(0);
    let prepared = startup::prepare(&store, None, None, || {
        calls.fetch_add(1, Ordering::SeqCst);
        provider()
    })
    .await
    .unwrap();
    assert!(prepared.read_host.is_none());
    assert!(prepared.write_proposal_host.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let error = startup::prepare(&store, None, None, || {
        Err(anyhow::anyhow!(
            "private-root/secret descriptor before diff"
        ))
    })
    .await
    .err()
    .unwrap();
    assert_eq!(format!("{error:#}"), "provider startup failed");
    assert!(!format!("{error:?}").contains("private-root/secret"));
    assert_eq!(durable(&store, &ready, &running).await, before);
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use demi_core::WriteProposalHost;
    use demi_workspace::registration;
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    struct Fixture {
        _dir: tempfile::TempDir,
        store: Store,
        root: PathBuf,
        ready: String,
        running: String,
        scope: String,
        descriptor: String,
    }
    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("privateRootSentinelStartup");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("file"), "privateBeforeSentinelStartup").unwrap();
        // Startup validates the saved policy but must NOT evaluate dynamic rules
        // or observe any target (this would reject a real file preflight).
        fs::write(root.join(".gitignore"), "[malformed\n").unwrap();
        let store = Store::memory().await.unwrap();
        let reg = registration::register(&store, &root, vec![]).await.unwrap();
        let ready = root_agent(&store, "ready").await;
        let running = root_agent(&store, "running").await;
        start_provider(&store, &running).await;
        store
            .set_effect_grant(&ready, EffectKind::Write, Some(&reg.scope))
            .await
            .unwrap();
        Fixture {
            _dir: dir,
            store,
            root,
            ready,
            running,
            scope: reg.scope,
            descriptor: reg.descriptor,
        }
    }
    async fn root_agent(store: &Store, name: &str) -> String {
        super::root(store, name).await
    }
    async fn denied(f: &Fixture, read: Option<&str>, write: Option<&str>, expected: &str) {
        let before = durable(&f.store, &f.ready, &f.running).await;
        let error = startup::prepare(&f.store, read, write, || panic!("factory must not run"))
            .await
            .err()
            .unwrap();
        assert_eq!(format!("{error:#}"), expected);
        let diagnostic = format!("{error:?}");
        assert!(!diagnostic.contains(f.root.to_str().unwrap()));
        assert!(!diagnostic.contains("private-secret-descriptor"));
        assert!(!diagnostic.contains("private-policy"));
        assert_eq!(durable(&f.store, &f.ready, &f.running).await, before);
    }

    #[tokio::test]
    async fn same_id_and_write_only_prepare_without_grant_mutation_target_reads_or_dynamic_policy()
    {
        let f = fixture().await;
        let before = durable(&f.store, &f.ready, &f.running).await;
        for read in [None, Some(f.scope.as_str())] {
            let prepared = startup::prepare(&f.store, read, Some(&f.scope), provider)
                .await
                .unwrap();
            assert_eq!(prepared.read_host.is_some(), read.is_some());
            let ad = prepared
                .write_proposal_host
                .unwrap()
                .advertisement()
                .unwrap();
            assert_eq!(ad.scope, f.scope);
            assert_eq!(ad.definition.name, "replace_existing_file");
            let schema: serde_json::Value =
                serde_json::from_str(&ad.definition.parameters_json).unwrap();
            assert_eq!(schema["type"], "object");
            assert_eq!(schema["additionalProperties"], false);
            assert_eq!(
                schema["required"],
                serde_json::json!(["path", "replacement"])
            );
            assert_eq!(schema["properties"].as_object().unwrap().len(), 2);
            let public = serde_json::to_string(&ad.definition).unwrap();
            for private in [
                &f.scope,
                f.root.to_str().unwrap(),
                "privateBeforeSentinelStartup",
                "registration_descriptor",
                "diff",
            ] {
                assert!(!public.contains(private));
            }
        }
        let prepared = startup::prepare(&f.store, Some(&f.scope), None, provider)
            .await
            .unwrap();
        assert!(prepared.read_host.is_some());
        assert!(prepared.write_proposal_host.is_none());
        // No target is required for startup validation.
        fs::remove_file(f.root.join("file")).unwrap();
        assert!(
            startup::prepare(&f.store, None, Some(&f.scope), provider)
                .await
                .is_ok()
        );
        assert_eq!(durable(&f.store, &f.ready, &f.running).await, before);
        let error = startup::prepare(&f.store, None, Some(&f.scope), || {
            Err(anyhow::anyhow!("secret credentials"))
        })
        .await
        .err()
        .unwrap();
        assert_eq!(format!("{error:#}"), "provider startup failed");
        assert_eq!(durable(&f.store, &f.ready, &f.running).await, before);
    }

    #[tokio::test]
    async fn unequal_ids_even_same_root_fail_before_reconstruction_or_factory() {
        let f = fixture().await;
        let other = registration::register(&f.store, &f.root, vec![])
            .await
            .unwrap();
        assert_ne!(f.scope, other.scope);
        denied(
            &f,
            Some(&other.scope),
            Some(&f.scope),
            "workspace startup scopes must match",
        )
        .await;
        // An unavailable root cannot mask the earlier exact-ID check.
        fs::remove_dir_all(&f.root).unwrap();
        denied(
            &f,
            Some(&other.scope),
            Some(&f.scope),
            "workspace startup scopes must match",
        )
        .await;
        denied(
            &f,
            Some("unknown-read"),
            Some("unknown-write"),
            "workspace startup scopes must match",
        )
        .await;
    }

    #[tokio::test]
    async fn missing_replaced_and_symlink_roots_fail_before_factory_preserving_durable_work() {
        let f = fixture().await;
        let moved = f.root.with_extension("moved");
        fs::rename(&f.root, &moved).unwrap();
        for read in [false, true] {
            denied(
                &f,
                read.then_some(f.scope.as_str()),
                (!read).then_some(f.scope.as_str()),
                "workspace startup validation failed",
            )
            .await;
        }
        fs::create_dir(&f.root).unwrap();
        denied(
            &f,
            None,
            Some(&f.scope),
            "workspace startup validation failed",
        )
        .await;
        fs::remove_dir(&f.root).unwrap();
        std::os::unix::fs::symlink(&moved, &f.root).unwrap();
        denied(
            &f,
            Some(&f.scope),
            Some(&f.scope),
            "workspace startup validation failed",
        )
        .await;
    }

    #[tokio::test]
    async fn entire_saved_descriptor_and_policy_fail_before_factory_and_legacy_policy_stays_v1() {
        let f = fixture().await;
        for scope in ["", "unknown", "private\nmalformed", &"s".repeat(129)] {
            denied(&f, None, Some(scope), "workspace startup validation failed").await;
        }
        let valid: serde_json::Value = serde_json::from_str(&f.descriptor).unwrap();
        let mut descriptors = vec!["{private-secret-descriptor".to_owned()];
        for (key, value) in [
            ("version", serde_json::json!(3)),
            ("ignored", serde_json::json!(["../private-policy"])),
            ("private_unknown_field", serde_json::json!("private-value")),
        ] {
            let mut d = valid.clone();
            d[key] = value;
            descriptors.push(d.to_string());
        }
        let mut changed = valid.clone();
        changed["identity"]["inode"] = serde_json::json!(0);
        descriptors.push(changed.to_string());
        for descriptor in descriptors {
            let reg = f
                .store
                .register_workspace(f.root.to_str().unwrap(), &descriptor)
                .await
                .unwrap();
            denied(
                &f,
                None,
                Some(&reg.scope),
                "workspace startup validation failed",
            )
            .await;
        }
        let mut legacy = valid;
        legacy["version"] = serde_json::json!(1);
        let reg = f
            .store
            .register_workspace(f.root.to_str().unwrap(), &legacy.to_string())
            .await
            .unwrap();
        assert!(
            startup::prepare(&f.store, Some(&reg.scope), Some(&reg.scope), provider)
                .await
                .is_ok()
        );
        assert_eq!(
            f.store
                .registered_workspace(&reg.scope)
                .await
                .unwrap()
                .descriptor,
            reg.descriptor
        );
        // Only explicit absolute registered roots are supported.
        assert!(
            registration::register(&f.store, Path::new("relative"), vec![])
                .await
                .is_err()
        );
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_registered_preparation_fails_closed_before_factory() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::memory().await.unwrap();
    let ready = root(&store, "ready").await;
    let running = root(&store, "running").await;
    start_provider(&store, &running).await;
    let descriptor = serde_json::json!({"version": 2, "identity": {
        "boot": "fixture", "mount": 1, "dev_major": 1, "dev_minor": 1,
        "inode": 1, "birth_seconds": 1, "birth_nanos": 0
    }, "ignored": []})
    .to_string();
    let reg = store
        .register_workspace(dir.path().to_str().unwrap(), &descriptor)
        .await
        .unwrap();
    let before = durable(&store, &ready, &running).await;
    for (read, write) in [
        (Some(reg.scope.as_str()), None),
        (None, Some(reg.scope.as_str())),
        (Some(reg.scope.as_str()), Some(reg.scope.as_str())),
    ] {
        let error = startup::prepare(&store, read, write, || panic!("macOS factory must not run"))
            .await
            .err()
            .unwrap();
        assert_eq!(format!("{error:#}"), "workspace startup validation failed");
        assert_eq!(durable(&store, &ready, &running).await, before);
    }
}
