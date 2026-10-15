#![cfg(target_os = "linux")]
use demi_core::{
    AgentState, Command, EffectClass, EffectKind, InvocationIntent, InvocationState,
    ProposedToolCall, ProviderResponse, ProviderSelection, ProviderUsage, Resolution, Store,
};
use demi_workspace::{
    file_edit::{self, model},
    registration,
};
use std::{fs, path::PathBuf, time::Duration};
use tokio::time::{sleep, timeout};

const PROVIDER: &str = "provider::independent";
const EFFECT: &str = "effect::independent";
const CALL: &str = "call::independent";

struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    agent: String,
    request: demi_core::ApprovalRequest,
}
fn response(args: &str) -> ProviderResponse {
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
            arguments_json: args.into(),
        }],
    }
}
fn good() -> ProviderResponse {
    response(r#"{"path":"file","replacement":"after"}"#)
}
async fn fixture(raw: Option<(&str, &str)>) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), b"before").unwrap();
    let store = Store::open(&dir.path().join("db.sqlite")).await.unwrap();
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
                version: "provider-v1".into(),
                target: "model".into(),
                scope: "provider".into(),
                policy: "selected".into(),
                operation_fingerprint: PROVIDER.into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "test".into(),
                model: "fixture".into(),
            }),
        )
        .await
        .unwrap();
    assert!(store.start_invocation(PROVIDER).await.unwrap());
    let request = model::preflight_proposal(&store, &scope, EFFECT, &good())
        .await
        .unwrap();
    if let Some((field, value)) = raw {
        let mut proposed = good();
        if field == "operation" {
            proposed.tool_calls[0].name = value.into();
            let mut request = request.clone();
            request.operation = value.into();
            store
                .park_approval_proposal(&auth, PROVIDER, proposed, request)
                .await
                .unwrap();
        } else {
            proposed.tool_calls[0].arguments_json = if field == "malformed" {
                value.into()
            } else {
                format!(
                    r#"{{"path":"{}","replacement":"{}"}}"#,
                    if field == "path" { value } else { "file" },
                    if field == "replacement" {
                        value
                    } else {
                        "after"
                    }
                )
            };
            store
                .park_approval_proposal(&auth, PROVIDER, proposed, request.clone())
                .await
                .unwrap();
        }
    } else {
        model::park_proposal(&store, &auth, PROVIDER, good(), &scope, EFFECT)
            .await
            .unwrap();
    }
    let request = store
        .parked_approval(EFFECT)
        .await
        .unwrap()
        .approval
        .request;
    Fixture {
        dir,
        root,
        store,
        agent,
        request,
    }
}
async fn start(f: &Fixture) -> demi_core::ParkedDispatch {
    f.store.approve_parked_approval(&f.request).await.unwrap();
    let receipt = f
        .store
        .start_parked_effect(&f.request)
        .await
        .unwrap()
        .unwrap();
    assert!(
        f.store
            .start_parked_effect(&f.request)
            .await
            .unwrap()
            .is_none()
    );
    receipt
}
fn file(f: &Fixture) -> Vec<u8> {
    fs::read(f.root.join("file")).unwrap()
}
fn no_stage(f: &Fixture) {
    assert!(!fs::read_dir(&f.root).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".demi-write-")
    }));
}
async fn reopen(path: &std::path::Path) -> Store {
    timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Err(e) if e.to_string().contains("already open") => {
                    sleep(Duration::from_millis(10)).await
                }
                other => return other.unwrap(),
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn persisted_mapping_live_replacement_exact_pair_mail_order_and_reopen() {
    let f = fixture(None).await;
    f.store
        .execute(
            "queued",
            Command::Steer {
                target_id: f.agent.clone(),
                text: "queued input".into(),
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
    assert!(f.store.finish(&work, "done", false).await.unwrap());
    let receipt = start(&f).await;
    assert_eq!(receipt.request(), &f.request);
    file_edit::write_parked(&f.store, receipt).await.unwrap();
    assert_eq!(file(&f), b"after");
    no_stage(&f);
    assert_eq!(
        f.store.snapshot(&f.agent).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert_eq!(
        f.store
            .parked_approval(EFFECT)
            .await
            .unwrap()
            .result
            .as_deref(),
        Some(r#"{"ok":true}"#)
    );
    let snapshot = f.store.snapshot(&f.agent).await.unwrap();
    assert_eq!(
        snapshot
            .messages
            .iter()
            .map(|m| m.role.as_str())
            .collect::<Vec<_>>(),
        ["user", "assistant_calls", "tool_result", "user", "user"]
    );
    let pair: serde_json::Value = serde_json::from_str(&snapshot.messages[2].content).unwrap();
    assert_eq!(pair["call_id"], CALL);
    assert_eq!(pair["text"], r#"{"ok":true}"#);
    let db = f.dir.path().join("db.sqlite");
    let Fixture {
        store,
        dir: _dir,
        agent,
        request,
        ..
    } = f;
    drop(store);
    let store = reopen(&db).await;
    assert_eq!(store.recover().await.unwrap(), 0);
    assert!(store.start_parked_effect(&request).await.unwrap().is_none());
    assert_eq!(
        store
            .parked_approval(EFFECT)
            .await
            .unwrap()
            .result
            .as_deref(),
        Some(r#"{"ok":true}"#)
    );
    assert_eq!(
        store
            .snapshot(&agent)
            .await
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.role == "tool_result")
            .count(),
        1
    );
    assert!(store.claim(&agent).await.unwrap().is_some()); // follow-up turn, not effect replay
}

#[tokio::test]
async fn approved_wait_reopens_then_explicit_writer_pairs_followup_once() {
    let f = fixture(None).await;
    f.store.approve_parked_approval(&f.request).await.unwrap();
    let db = f.dir.path().join("db.sqlite");
    let Fixture {
        store,
        dir: _dir,
        agent,
        request,
        root,
    } = f;
    drop(store);
    let store = reopen(&db).await;
    assert_eq!(store.recover().await.unwrap(), 0);
    assert!(store.claim(&agent).await.unwrap().is_none());
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    assert!(model::revalidate_parked(&store, EFFECT).await.is_ok());
    let receipt = store.start_parked_effect(&request).await.unwrap().unwrap();
    file_edit::write_parked(&store, receipt).await.unwrap();
    assert_eq!(fs::read(root.join("file")).unwrap(), b"after");
    assert_eq!(
        store.approval(EFFECT).await.unwrap().invocation_state,
        InvocationState::Succeeded
    );
    let followup = store.claim(&agent).await.unwrap().unwrap();
    let calls = followup
        .messages
        .iter()
        .find(|m| m.role == "assistant_calls")
        .unwrap();
    assert_eq!(
        serde_json::from_str::<ProviderResponse>(&calls.content).unwrap(),
        good()
    );
    let pairs = followup
        .messages
        .iter()
        .filter(|m| m.role == "tool_result")
        .collect::<Vec<_>>();
    assert_eq!(pairs.len(), 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&pairs[0].content).unwrap(),
        serde_json::json!({"call_id":CALL,"text":r#"{"ok":true}"#})
    );
    assert!(store.start_parked_effect(&request).await.unwrap().is_none());
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

#[tokio::test]
async fn foreign_store_and_raw_core_mismapping_fail_before_staging() {
    for raw in [
        None,
        Some(("path", "other")),
        Some(("replacement", "wrong")),
        Some(("operation", "other_operation")),
        Some(("malformed", r#"{"path":"file","replacement":5}"#)),
    ] {
        let f = fixture(raw).await;
        let receipt = start(&f).await;
        if raw.is_none() {
            let other = Store::open(&f.dir.path().join("other.db")).await.unwrap();
            assert_eq!(
                file_edit::write_parked(&other, receipt)
                    .await
                    .unwrap_err()
                    .to_string(),
                "parked write failed; outcome unknown"
            );
            assert_eq!(
                f.store.approval(EFFECT).await.unwrap().invocation_state,
                InvocationState::Started
            );
        } else {
            assert_eq!(
                file_edit::write_parked(&f.store, receipt)
                    .await
                    .unwrap_err()
                    .to_string(),
                "parked write failed; outcome unknown"
            );
            assert_eq!(
                f.store.approval(EFFECT).await.unwrap().invocation_state,
                InvocationState::Unknown
            );
        }
        assert_eq!(file(&f), b"before");
        no_stage(&f);
        assert!(
            f.store
                .parked_approval(EFFECT)
                .await
                .unwrap()
                .result
                .is_none()
        );
    }
}

#[tokio::test]
async fn stale_target_policy_root_and_fences_never_write_or_pair() {
    for scenario in [
        "content",
        "policy",
        "root",
        "cancel",
        "regrant",
        "mode",
        "special-mode",
    ] {
        let f = fixture(None).await;
        let receipt = start(&f).await;
        match scenario {
            "content" => fs::write(f.root.join("file"), b"changed").unwrap(),
            "policy" => fs::write(f.root.join(".gitignore"), b"file\n").unwrap(),
            "root" => {
                fs::rename(&f.root, f.dir.path().join("old-root")).unwrap();
                fs::create_dir(&f.root).unwrap();
                fs::write(f.root.join("file"), b"before").unwrap();
            }
            "mode" | "special-mode" => {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    f.root.join("file"),
                    fs::Permissions::from_mode(if scenario == "mode" { 0o444 } else { 0o4755 }),
                )
                .unwrap();
            }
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
            _ => {
                f.store
                    .set_effect_grant(&f.agent, EffectKind::Write, Some(&f.request.scope))
                    .await
                    .unwrap();
            }
        }
        assert_eq!(
            file_edit::write_parked(&f.store, receipt)
                .await
                .unwrap_err()
                .to_string(),
            "parked write failed; outcome unknown",
            "{scenario}"
        );
        assert_eq!(
            file(&f),
            if scenario == "content" {
                b"changed".as_slice()
            } else {
                b"before".as_slice()
            }
        );
        no_stage(&f);
        assert!(
            f.store
                .parked_approval(EFFECT)
                .await
                .unwrap()
                .result
                .is_none()
        );
        assert_eq!(
            f.store.approval(EFFECT).await.unwrap().invocation_state,
            InvocationState::Unknown
        );
    }
}

#[tokio::test]
async fn denied_unstarted_and_recovered_start_require_explicit_closure_no_replay() {
    let f = fixture(None).await;
    f.store.deny_parked_approval(EFFECT).await.unwrap();
    assert!(f.store.start_parked_effect(&f.request).await.is_err());
    assert_eq!(file(&f), b"before");
    let f = fixture(None).await;
    let receipt = start(&f).await;
    drop(receipt); // durable start but no call to the writer
    let db = f.dir.path().join("db.sqlite");
    let Fixture {
        store,
        dir: _dir,
        agent,
        request,
        root,
    } = f;
    drop(store);
    let store = reopen(&db).await;
    assert_eq!(store.recover().await.unwrap(), 1);
    assert_eq!(
        store.approval(EFFECT).await.unwrap().invocation_state,
        InvocationState::Unknown
    );
    assert!(store.start_parked_effect(&request).await.unwrap().is_none());
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
    assert!(
        store
            .execute(
                "early",
                Command::Retry {
                    target_id: agent.clone()
                }
            )
            .await
            .is_err()
    );
    let closed = store
        .close_interrupted_approval(EFFECT, "owner checked workspace")
        .await
        .unwrap();
    assert_eq!(closed.result.as_deref(), Some(r#"{"error":"interrupted"}"#));
    assert!(
        store
            .execute(
                "still unknown",
                Command::Retry {
                    target_id: agent.clone()
                }
            )
            .await
            .is_err()
    );
    store
        .reconcile_invocation(EFFECT, Resolution::Failed, "owner verified outcome")
        .await
        .unwrap();
    store
        .execute("retry after owner", Command::Retry { target_id: agent })
        .await
        .unwrap();
    assert!(store.start_parked_effect(&request).await.unwrap().is_none());
    assert_eq!(fs::read(root.join("file")).unwrap(), b"before");
}
