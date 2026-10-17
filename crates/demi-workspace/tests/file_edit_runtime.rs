#![cfg(target_os = "linux")]
//! Public real-adapter fixtures. Isolated roots/databases; offline providers only.
use async_trait::async_trait;
use demi_core::{
    AgentState, ApprovalRequest, ApprovedWriteHost, Command, ContextRole, EffectClass, EffectKind,
    InvocationIntent, InvocationState, ProposedToolCall, Provider, ProviderRequest,
    ProviderResponse, ProviderSelection, ProviderUsage, Runtime, RuntimeConfig, Store, ToolResult,
    TurnOutcome, TurnResult, Work,
};
use demi_workspace::{
    file_edit::{ApprovedFileWriteHost, model},
    registration,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{broadcast, mpsc},
    time::{sleep, timeout},
};

const PROVIDER: &str = "opaque provider #5";
const EFFECT: &str = "unrelated approval #91";
const CALL: &str = "original wire call #700";
const BEFORE: &str = "private-before-only-173\n";
const AFTER: &str = "replacement proposed by model\n";
struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    agent: String,
    request: ApprovalRequest,
}
fn response(replacement: &str) -> ProviderResponse {
    ProviderResponse {
        text: "proposal".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: CALL.into(),
            name: "replace_existing_file".into(),
            arguments_json: serde_json::json!({"path":"file","replacement":replacement})
                .to_string(),
        }],
    }
}
async fn fixture(mismapped: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("private-owner-root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), BEFORE).unwrap();
    let store = Store::open(dir.path().join("db.sqlite")).await.unwrap();
    let scope = registration::register(&store, &root, vec![])
        .await
        .unwrap()
        .scope;
    let agent = store
        .execute(
            "create",
            Command::CreateRoot {
                name: "writer".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "send",
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "begin".into(),
            },
        )
        .await
        .unwrap();
    store
        .set_effect_grant(&agent, EffectKind::Write, Some(&scope))
        .await
        .unwrap();
    let (work, auth) = store.claim_authorized(&agent).await.unwrap().unwrap();
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: PROVIDER.into(),
                run_id: work.run_id,
                agent_id: agent.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "fixture-v1".into(),
                target: "offline".into(),
                scope: "provider".into(),
                policy: "explicit".into(),
                operation_fingerprint: PROVIDER.into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "fixture".into(),
                model: "offline".into(),
            }),
        )
        .await
        .unwrap();
    assert!(store.start_invocation(PROVIDER).await.unwrap());
    let good = response(AFTER);
    let request = model::preflight_proposal(&store, &scope, EFFECT, &good)
        .await
        .unwrap();
    // Raw trusted Store callers can persist a semantically wrong mapping. The
    // concrete host, not the kernel's opaque request gate, must reject it.
    store
        .park_approval_proposal(
            &auth,
            PROVIDER,
            if mismapped {
                response("not the approved replacement")
            } else {
                good
            },
            request.clone(),
        )
        .await
        .unwrap();
    Fixture {
        dir,
        root,
        store,
        agent,
        request,
    }
}
fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(2),
    }
}
fn provider() -> Arc<dyn Provider> {
    Arc::new(demi_core::ScriptedProvider::new(Duration::from_millis(1)))
}
fn host() -> Arc<dyn ApprovedWriteHost> {
    Arc::new(ApprovedFileWriteHost::default())
}
async fn until_state(store: &Store, id: &str, state: AgentState) {
    timeout(Duration::from_secs(5), async {
        while store.snapshot(id).await.unwrap().agent.state != state {
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Ok(store) => return store,
                Err(e)
                    if matches!(
                        e.downcast_ref::<std::fs::TryLockError>(),
                        Some(std::fs::TryLockError::WouldBlock)
                    ) =>
                {
                    sleep(Duration::from_millis(2)).await
                }
                Err(e) => panic!("reopen: {e:#}"),
            }
        }
    })
    .await
    .unwrap()
}
fn no_stage(root: &Path) {
    assert!(!fs::read_dir(root).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".demi-write-")
    }));
}
struct Capture(mpsc::UnboundedSender<ProviderRequest>);
#[async_trait]
impl Provider for Capture {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "offline".into(),
        })
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        _: Work,
        request: Option<ProviderRequest>,
        _: broadcast::Sender<demi_core::ProviderProgress>,
    ) -> Result<TurnResult, demi_core::ProviderFailure> {
        self.0.send(request.unwrap()).unwrap();
        Ok(TurnResult {
            outcome: TurnOutcome::Reply("done".into()),
            response: None,
        })
    }
}
fn check_pair(request: &ProviderRequest) -> usize {
    let index = request
        .context
        .iter()
        .position(|m| m.role == ContextRole::ToolResult)
        .unwrap();
    assert_eq!(request.context[index - 1].role, ContextRole::AssistantCalls);
    assert_eq!(
        serde_json::from_str::<ProviderResponse>(&request.context[index - 1].text).unwrap(),
        response(AFTER)
    );
    let pair: ToolResult = serde_json::from_str(&request.context[index].text).unwrap();
    assert_eq!(
        (pair.call_id.as_str(), pair.text.as_str()),
        (CALL, r#"{"ok":true}"#)
    );
    assert_eq!(
        request
            .context
            .iter()
            .filter(|m| m.role == ContextRole::ToolResult)
            .count(),
        1
    );
    index
}

#[tokio::test]
async fn provider_free_real_write_reopens_pairs_privately_and_leaves_all_followups_unscheduled() {
    let Fixture {
        dir,
        root,
        store,
        agent,
        request,
    } = fixture(false).await;
    store.approve_parked_approval(&request).await.unwrap();
    store
        .execute(
            "deferred-owner",
            Command::Steer {
                target_id: agent.clone(),
                text: "deferred owner input".into(),
            },
        )
        .await
        .unwrap();
    let other = store
        .execute(
            "other-root",
            Command::CreateRoot {
                name: "other".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "other-ready",
            Command::Send {
                target_id: other.clone(),
                source_id: None,
                text: "must not schedule".into(),
            },
        )
        .await
        .unwrap();
    let child = store
        .execute(
            "other-child",
            Command::Spawn {
                parent_id: other.clone(),
                name: "retained running child".into(),
                prompt: "must not recover".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let _held_work = store.claim(&child).await.unwrap().unwrap();
    let unrelated = serde_json::json!([
        store.snapshot(&other).await.unwrap(),
        store.snapshot(&child).await.unwrap(),
    ]);
    let path = dir.path().join("db.sqlite");
    drop(store);
    let store = reopen(&path).await;
    let before = store.parked_approval(EFFECT).await.unwrap();
    let runtime = Runtime::start_write_dispatch(store.clone(), config(), host())
        .await
        .unwrap();
    let mut changed = request.clone();
    changed.parameters.push(b' ');
    // This response is also an inert supervisor barrier before explicit admission.
    assert!(runtime.dispatch_approved_write(changed).await.is_err());
    assert_eq!(store.parked_approval(EFFECT).await.unwrap(), before);
    assert_eq!(fs::read(root.join("file")).unwrap(), BEFORE.as_bytes());
    no_stage(&root);
    assert!(
        runtime
            .dispatch_approved_write(request.clone())
            .await
            .unwrap()
    );
    until_state(&store, &agent, AgentState::Ready).await;
    assert!(
        !runtime
            .dispatch_approved_write(request.clone())
            .await
            .unwrap()
    );
    runtime.shutdown().await.unwrap();
    assert_eq!(fs::read(root.join("file")).unwrap(), AFTER.as_bytes());
    no_stage(&root);
    assert_eq!(
        store.approval(EFFECT).await.unwrap().invocation_state,
        InvocationState::Succeeded
    );
    assert_eq!(
        serde_json::json!([
            store.snapshot(&other).await.unwrap(),
            store.snapshot(&child).await.unwrap(),
        ]),
        unrelated,
    );
    for id in [&other, &child] {
        assert!(store.invocations(id, 0, 100).await.unwrap().is_empty());
    }
    assert_eq!(store.invocations(&agent, 0, 100).await.unwrap().len(), 2);
    let snapshot = store.snapshot(&agent).await.unwrap();
    // Projection is a pure public API, not a provider turn or an authority token.
    let projected = demi_core::provider::project(
        &Work {
            run_id: "projection-only".into(),
            generation: snapshot.agent.generation,
            agent: snapshot.agent.clone(),
            messages: snapshot.messages.clone(),
            mail: snapshot.mailbox.clone(),
        },
        ProviderSelection {
            provider: "fixture".into(),
            model: "offline".into(),
        },
    )
    .unwrap();
    let pair_index = check_pair(&projected);
    assert!(
        projected
            .context
            .iter()
            .position(|m| m.text.contains("deferred owner input"))
            .unwrap()
            > pair_index
    );
    let projections = format!(
        "{projected:?}{snapshot:?}{:?}",
        store.events(0, 1000).await.unwrap(),
    );
    for private in [
        "private-before-only-173",
        root.to_str().unwrap(),
        "registration_descriptor",
        "--- ",
    ] {
        assert!(
            !projections.contains(private),
            "private owner data projected"
        );
    }
    assert!(
        store
            .search(&agent, "private-before-only-173", 10)
            .await
            .unwrap()
            .is_empty()
    );
    let completed = store.parked_approval(EFFECT).await.unwrap();
    let events = store.events(0, 1000).await.unwrap();
    drop(store);
    let store = reopen(&path).await;
    let runtime = Runtime::start_write_dispatch(store.clone(), config(), host())
        .await
        .unwrap();
    assert!(!runtime.dispatch_approved_write(request).await.unwrap());
    runtime.shutdown().await.unwrap();
    assert_eq!(store.parked_approval(EFFECT).await.unwrap(), completed);
    assert_eq!(
        serde_json::to_value(store.events(0, 1000).await.unwrap()).unwrap(),
        serde_json::to_value(events).unwrap()
    );
    assert_eq!(
        store.snapshot(&agent).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert_eq!(fs::read(root.join("file")).unwrap(), AFTER.as_bytes());
    no_stage(&root);
}

#[tokio::test]
async fn real_runtime_exact_ids_followup_deferred_mail_privacy_and_idempotency() {
    let f = fixture(false).await;
    f.store
        .execute(
            "queued",
            Command::Steer {
                target_id: f.agent.clone(),
                text: "deferred owner input".into(),
            },
        )
        .await
        .unwrap();
    let child = f
        .store
        .execute(
            "spawn",
            Command::Spawn {
                parent_id: f.agent.clone(),
                name: "child".into(),
                prompt: "work".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let work = f.store.claim(&child).await.unwrap().unwrap();
    assert!(
        f.store
            .finish(&work, "deferred child result", false)
            .await
            .unwrap()
    );
    let (tx, mut turns) = mpsc::unbounded_channel();
    let runtime = Runtime::start_with_approved_writes(
        f.store.clone(),
        Arc::new(Capture(tx)),
        config(),
        host(),
    )
    .await
    .unwrap();
    assert!(
        runtime
            .dispatch_approved_write(f.request.clone())
            .await
            .is_err()
    );
    f.store.approve_parked_approval(&f.request).await.unwrap();
    let mut changed = f.request.clone();
    changed.parameters.push(b' ');
    assert!(runtime.dispatch_approved_write(changed).await.is_err());
    assert!(
        runtime
            .dispatch_approved_write(f.request.clone())
            .await
            .unwrap()
    );
    let projected = timeout(Duration::from_secs(5), turns.recv())
        .await
        .unwrap()
        .unwrap();
    let pair_index = check_pair(&projected);
    for text in ["deferred owner input", "deferred child result"] {
        assert!(
            projected
                .context
                .iter()
                .position(|m| m.text.contains(text))
                .unwrap()
                > pair_index
        );
    }
    let context = format!("{projected:?}");
    for private in [
        BEFORE,
        "private-before-only-173",
        f.root.to_str().unwrap(),
        "registration_descriptor",
        "--- ",
    ] {
        assert!(!context.contains(private), "private review data projected");
    }
    assert!(
        !projected
            .tools
            .iter()
            .any(|tool| tool.name == "replace_existing_file"),
        "adapter must not install a Write offer"
    );
    until_state(&f.store, &f.agent, AgentState::Idle).await;
    assert!(
        !runtime
            .dispatch_approved_write(f.request.clone())
            .await
            .unwrap()
    );
    assert_eq!(fs::read(f.root.join("file")).unwrap(), AFTER.as_bytes());
    no_stage(&f.root);
    assert_eq!(
        f.store.approval(EFFECT).await.unwrap().invocation_state,
        InvocationState::Succeeded
    );
    assert_eq!(
        f.store
            .parked_approval(EFFECT)
            .await
            .unwrap()
            .provider_invocation_id,
        PROVIDER
    );
    let snapshot = f.store.snapshot(&f.agent).await.unwrap();
    assert_eq!(
        snapshot
            .messages
            .iter()
            .filter(|m| m.role == "tool_result")
            .count(),
        1
    );
    let events = format!("{:?}", f.store.events(0, 1000).await.unwrap());
    assert!(!events.contains("private-before-only-173"));
    assert!(!events.contains("registration_descriptor"));
    assert!(
        f.store
            .search(&f.agent, "private-before-only-173", 10)
            .await
            .unwrap()
            .is_empty()
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn borrowed_trait_never_finalizes_success_error_foreign_or_fenced_receipts() {
    for scenario in [
        "success", "stale", "mapping", "foreign", "cancel", "regrant",
    ] {
        let f = fixture(scenario == "mapping").await;
        f.store.approve_parked_approval(&f.request).await.unwrap();
        let receipt = f
            .store
            .start_parked_effect(&f.request)
            .await
            .unwrap()
            .unwrap();
        match scenario {
            "stale" => fs::write(f.root.join("file"), "external edit").unwrap(),
            "cancel" => {
                f.store
                    .execute(
                        "cancel",
                        Command::Cancel {
                            target_id: f.agent.clone(),
                        },
                    )
                    .await
                    .unwrap();
            }
            "regrant" => {
                f.store
                    .set_effect_grant(&f.agent, EffectKind::Write, Some(&f.request.scope))
                    .await
                    .unwrap();
            }
            _ => {}
        }
        let other = Store::open(f.dir.path().join("other.sqlite"))
            .await
            .unwrap();
        let h: &dyn ApprovedWriteHost = &ApprovedFileWriteHost::default();
        let result = h
            .execute(
                if scenario == "foreign" {
                    &other
                } else {
                    &f.store
                },
                &receipt,
            )
            .await;
        assert_eq!(result.is_ok(), scenario == "success");
        if let Err(error) = result {
            assert_eq!(error.to_string(), "parked write failed; outcome unknown");
        }
        assert_eq!(receipt.request(), &f.request); // same non-Clone receipt still held by caller
        assert!(
            f.store
                .parked_approval(EFFECT)
                .await
                .unwrap()
                .result
                .is_none()
        );
        let fenced = matches!(scenario, "cancel" | "regrant");
        assert_eq!(
            f.store.approval(EFFECT).await.unwrap().invocation_state,
            if fenced {
                InvocationState::Unknown
            } else {
                InvocationState::Started
            }
        );
        assert_eq!(
            fs::read(f.root.join("file")).unwrap(),
            if scenario == "success" {
                AFTER.as_bytes()
            } else if scenario == "stale" {
                b"external edit"
            } else {
                BEFORE.as_bytes()
            }
        );
        no_stage(&f.root);
        if scenario == "success" {
            assert!(f.store.complete_parked_effect(&receipt).await.unwrap());
        } else {
            let _ = f.store.fail_parked_effect(&receipt).await.unwrap();
        }
        assert_eq!(
            f.store.approval(EFFECT).await.unwrap().invocation_state,
            if scenario == "success" {
                InvocationState::Succeeded
            } else {
                InvocationState::Unknown
            }
        );
    }
}

#[tokio::test]
async fn runtime_stale_policy_metadata_and_mismapping_fail_without_pair_or_replay() {
    for scenario in ["content", "policy", "root", "metadata", "mapping"] {
        let f = fixture(scenario == "mapping").await;
        f.store.approve_parked_approval(&f.request).await.unwrap();
        match scenario {
            "content" => fs::write(f.root.join("file"), "external edit").unwrap(),
            "policy" => fs::write(f.root.join(".gitignore"), "file\n").unwrap(),
            "root" => {
                fs::rename(&f.root, f.dir.path().join("moved-root")).unwrap();
                fs::create_dir(&f.root).unwrap();
                fs::write(f.root.join("file"), BEFORE).unwrap();
            }
            "metadata" => {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(f.root.join("file"), fs::Permissions::from_mode(0o4755))
                    .unwrap();
            }
            _ => {}
        }
        let runtime =
            Runtime::start_with_approved_writes(f.store.clone(), provider(), config(), host())
                .await
                .unwrap();
        assert!(
            runtime
                .dispatch_approved_write(f.request.clone())
                .await
                .unwrap()
        );
        until_state(&f.store, &f.agent, AgentState::NeedsAttention).await;
        assert_eq!(
            f.store.approval(EFFECT).await.unwrap().invocation_state,
            InvocationState::Unknown
        );
        assert!(
            f.store
                .parked_approval(EFFECT)
                .await
                .unwrap()
                .result
                .is_none()
        );
        assert!(
            !runtime
                .dispatch_approved_write(f.request.clone())
                .await
                .unwrap()
        );
        assert_eq!(
            fs::read(f.root.join("file")).unwrap(),
            if scenario == "content" {
                b"external edit".as_slice()
            } else {
                BEFORE.as_bytes()
            }
        );
        no_stage(&f.root);
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn approved_wait_reopens_without_auto_dispatch_then_explicit_real_write_succeeds() {
    let Fixture {
        dir,
        root,
        store,
        agent,
        request,
    } = fixture(false).await;
    store.approve_parked_approval(&request).await.unwrap();
    let path = dir.path().join("db.sqlite");
    drop(store);
    let store = reopen(&path).await;
    let (tx, mut turns) = mpsc::unbounded_channel();
    let runtime =
        Runtime::start_with_approved_writes(store.clone(), Arc::new(Capture(tx)), config(), host())
            .await
            .unwrap();
    sleep(Duration::from_millis(20)).await;
    assert_eq!(
        store.snapshot(&agent).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert_eq!(
        store.approval(EFFECT).await.unwrap().invocation_state,
        InvocationState::Intent
    );
    assert!(turns.try_recv().is_err());
    assert_eq!(fs::read(root.join("file")).unwrap(), BEFORE.as_bytes());
    no_stage(&root);
    assert!(
        runtime
            .dispatch_approved_write(request.clone())
            .await
            .unwrap()
    );
    let followup = timeout(Duration::from_secs(5), turns.recv())
        .await
        .unwrap()
        .unwrap();
    check_pair(&followup);
    until_state(&store, &agent, AgentState::Idle).await;
    assert!(!runtime.dispatch_approved_write(request).await.unwrap());
    assert_eq!(fs::read(root.join("file")).unwrap(), AFTER.as_bytes());
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn started_restart_is_unknown_and_never_replays_real_adapter() {
    let Fixture {
        dir,
        root,
        store,
        agent,
        request,
    } = fixture(false).await;
    store.approve_parked_approval(&request).await.unwrap();
    drop(store.start_parked_effect(&request).await.unwrap().unwrap());
    let path = dir.path().join("db.sqlite");
    drop(store); // model a crash after durable start, before host execution
    let store = reopen(&path).await;
    let (tx, mut turns) = mpsc::unbounded_channel();
    let runtime =
        Runtime::start_with_approved_writes(store.clone(), Arc::new(Capture(tx)), config(), host())
            .await
            .unwrap();
    assert_eq!(
        store.snapshot(&agent).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert_eq!(
        store.approval(EFFECT).await.unwrap().invocation_state,
        InvocationState::Unknown
    );
    assert!(!runtime.dispatch_approved_write(request).await.unwrap());
    assert!(
        store
            .parked_approval(EFFECT)
            .await
            .unwrap()
            .result
            .is_none()
    );
    assert!(turns.try_recv().is_err());
    assert_eq!(fs::read(root.join("file")).unwrap(), BEFORE.as_bytes());
    no_stage(&root);
    runtime.shutdown().await.unwrap();
}
