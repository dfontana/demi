#![cfg(target_os = "linux")]
//! Actual shared product preparation and TUI runtime branch; no terminal or credentials.
use super::*;
use async_trait::async_trait;
use demi_core::{
    Command, EffectKind, ProposedToolCall, ProviderFailure, ProviderProgress, ProviderRequest,
    ProviderResponse, ProviderSelection, ProviderUsage, TurnOutcome, TurnResult, Work,
};
use std::{
    fs,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Offline {
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
    propose: Option<String>,
}
#[async_trait]
impl Provider for Offline {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "offline".into(),
            model: "process-product".into(),
        })
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        anyhow::bail!("projection required")
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        self.requests.lock().unwrap().push(request.unwrap());
        let response = ProviderResponse {
            text: "offline".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: if self.propose.as_deref() == Some(work.agent.id.as_str()) {
                vec![ProposedToolCall {
                    id: "independent process product call".into(),
                    name: "run_process".into(),
                    arguments_json: r#"{"executable":"/usr/bin/true","argv":[],"timeout_ms":1000}"#
                        .into(),
                }]
            } else {
                vec![]
            },
        };
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}
fn policy(root: &Path) -> demi_workspace::process::ProcessPolicyV1 {
    let home = root.join("private-home");
    fs::create_dir(&home).unwrap();
    let path = home.to_str().unwrap().to_owned();
    demi_workspace::process::ProcessPolicyV1 {
        version: 1,
        executables: vec!["/usr/bin/true".into()],
        path: vec!["/usr/bin".into()],
        home: path.clone(),
        cargo_home: path.clone(),
        tmpdir: path,
        authority: "same-user-unconfined".into(),
        network: "ambient-unrestricted".into(),
        output: "provider-context".into(),
    }
}
async fn root(store: &Store, name: &str) -> String {
    store
        .execute(name, Command::CreateRoot { name: name.into() })
        .await
        .unwrap()
        .agent_id
}
async fn ready(store: &Store, id: &str) {
    store
        .execute(
            &format!("send-{id}"),
            Command::Send {
                target_id: id.into(),
                source_id: None,
                text: "offline".into(),
            },
        )
        .await
        .unwrap();
}
async fn settled(store: &Store, ids: &[String], parked: Option<&str>) {
    timeout(Duration::from_secs(8), async {
        loop {
            let mut all = true;
            for id in ids {
                all &= store.snapshot(id).await.unwrap().agent.state
                    == if Some(id.as_str()) == parked {
                        AgentState::WaitingApproval
                    } else {
                        AgentState::Idle
                    };
            }
            if all {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn startup_compares_every_opaque_id_before_policy_load_and_provider_factory() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::memory().await.unwrap();
    let calls = AtomicUsize::new(0);
    let fifo = temp.path().join("missing-private-policy");
    for (r, w, p, file, expected) in [
        (
            None,
            None,
            Some("scope"),
            None,
            "Process startup requires both --process-workspace and --process-policy",
        ),
        (
            None,
            None,
            None,
            Some(fifo.as_path()),
            "Process startup requires both --process-workspace and --process-policy",
        ),
        (
            Some("a"),
            Some("a"),
            Some("b"),
            Some(fifo.as_path()),
            "workspace startup scopes must match",
        ),
        (
            Some("a"),
            Some("b"),
            Some("a"),
            Some(fifo.as_path()),
            "workspace startup scopes must match",
        ),
        (
            None,
            Some("b"),
            Some("a"),
            Some(fifo.as_path()),
            "workspace startup scopes must match",
        ),
        (
            None,
            None,
            Some("a"),
            Some(fifo.as_path()),
            "process startup policy unavailable",
        ),
    ] {
        let result = prepare_tui(&store, r, w, p, file, || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(ScriptedProvider::new(Duration::ZERO)))
        })
        .await;
        assert_eq!(result.err().unwrap().to_string(), expected);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(store.agents().await.unwrap().is_empty());
}

async fn matrix(selected: bool, combined: bool, propose: bool) {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let config = policy(&workspace);
    let file = temp.path().join("private-policy.json");
    fs::write(&file, serde_json::to_vec(&config).unwrap()).unwrap();
    let store = Store::memory().await.unwrap();
    let scope = demi_workspace::registration::register(&store, &workspace, vec![])
        .await
        .unwrap()
        .scope;
    let other = demi_workspace::registration::register(&store, &workspace, vec![])
        .await
        .unwrap()
        .scope;
    let exact = root(&store, "exact").await;
    let write_only = root(&store, "write-only").await;
    let wrong = root(&store, "wrong-process").await;
    let missing = root(&store, "missing").await;
    for (id, kind, s) in [
        (&exact, EffectKind::Process, &scope),
        (&exact, EffectKind::Write, &scope),
        (&write_only, EffectKind::Write, &scope),
        (&wrong, EffectKind::Process, &other),
    ] {
        store.set_effect_grant(id, kind, Some(s)).await.unwrap();
    }
    demi_workspace::registration::grant(&store, &exact, &scope)
        .await
        .unwrap();
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: exact.clone(),
                name: "ungranted".into(),
                prompt: "offline".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let ids = vec![exact.clone(), write_only, wrong, missing, child.clone()];
    for id in &ids[..4] {
        ready(&store, id).await;
    }
    let before = store.events(0, 1000).await.unwrap();
    let requests = Arc::new(Mutex::new(vec![]));
    let prepared = prepare_tui(
        &store,
        combined.then_some(scope.as_str()),
        combined.then_some(scope.as_str()),
        selected.then_some(scope.as_str()),
        selected.then_some(file.as_path()),
        || {
            Ok(Arc::new(Offline {
                requests: requests.clone(),
                propose: propose.then_some(exact.clone()),
            }))
        },
    )
    .await
    .unwrap();
    assert_eq!(prepared.startup.read_host.is_some(), combined);
    assert_eq!(prepared.startup.write_proposal_host.is_some(), combined);
    assert_eq!(
        serde_json::to_value(store.events(0, 1000).await.unwrap()).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    // Distinct IDs for one physical directory must reject, not normalize to a root.
    assert_eq!(
        prepare_tui(
            &store,
            Some(&other),
            None,
            Some(&scope),
            Some(&file),
            || panic!("factory must not run")
        )
        .await
        .err()
        .unwrap()
        .to_string(),
        "workspace startup scopes must match"
    );
    let runtime = tui::start_runtime_with_process(
        store.clone(),
        prepared.startup.provider,
        prepared.startup.read_host,
        prepared.startup.write_proposal_host,
        prepared.process_proposal_host,
    )
    .await
    .unwrap();
    settled(&store, &ids, propose.then_some(exact.as_str())).await;
    runtime.shutdown().await.unwrap();
    let requests = requests.lock().unwrap().clone();
    assert_eq!(requests.len(), ids.len());
    for request in requests.iter() {
        assert_eq!(
            request
                .tools
                .iter()
                .filter(|t| t.name == "run_process")
                .count(),
            usize::from(selected && request.agent_id == exact)
        );
        assert_eq!(
            request
                .tools
                .iter()
                .filter(|t| t.name == "replace_existing_file")
                .count(),
            usize::from(
                combined && [exact.as_str(), ids[1].as_str()].contains(&request.agent_id.as_str())
            )
        );
        assert_eq!(
            request
                .tools
                .iter()
                .filter(|t| ["read_file", "list_files", "search"].contains(&t.name.as_str()))
                .count(),
            if combined && request.agent_id == exact {
                3
            } else {
                0
            }
        );
    }
    if propose {
        let row = store
            .invocations(&exact, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.intent.class == demi_core::EffectClass::Unsafe)
            .unwrap();
        let parked = store.parked_approval(&row.intent.id).await.unwrap();
        assert_eq!(parked.approval.request.kind, EffectKind::Process);
        assert_eq!(
            parked.approval.invocation_state,
            demi_core::InvocationState::Intent
        );
        assert_eq!(parked.approval.decision, None);
        assert!(parked.result.is_none());
        demi_workspace::process::model::revalidate_parked(&store, &row.intent.id)
            .await
            .unwrap();
        for private in [&config.home, &config.cargo_home, &config.tmpdir] {
            assert!(
                !serde_json::to_string(&store.events(0, 1000).await.unwrap())
                    .unwrap()
                    .contains(private)
            );
            assert!(!serde_json::to_string(&requests).unwrap().contains(private));
        }
    }
    assert!(
        store
            .effect_grant(&child, EffectKind::Process)
            .await
            .unwrap()
            .scope
            .is_none()
    );
}
#[tokio::test]
async fn default_saved_process_grant_still_never_offers() {
    matrix(false, false, false).await;
}
#[tokio::test]
async fn process_only_offers_exact_current_grant_without_reads_or_writes() {
    matrix(true, false, false).await;
}
#[tokio::test]
async fn combined_same_id_keeps_three_independent_grants() {
    matrix(true, true, false).await;
}
#[tokio::test]
async fn actual_tui_runtime_genuine_process_proposal_is_private_parked_and_inert() {
    matrix(true, false, true).await;
}
