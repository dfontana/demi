#![cfg(target_os = "linux")]
//! Exercise the terminal entrypoint's actual runtime-selection path with offline projected
//! providers. No terminal, credentials, provider transport, or writer is installed.
use async_trait::async_trait;
use demi_core::{
    AgentState, ApprovalDecision, Command, EffectKind, InvocationState, ProposedToolCall, Provider,
    ProviderFailure, ProviderProgress, ProviderRequest, ProviderResponse, ProviderSelection,
    ProviderUsage, ScriptedProvider, Store, TurnOutcome, TurnResult, Work,
};
use serde_json::json;
use std::{
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};

const OP: &str = "replace_existing_file";
const BEFORE: &str = "privateBeforeProductStartup193\n\u{202e}\x1b[31m";
const AFTER: &str = "model replacement\n";
struct Offline {
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
    propose: Option<String>,
}
#[async_trait]
impl Provider for Offline {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "offline".into(),
            model: "product-startup".into(),
        })
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("requires projection")
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let request = request.unwrap();
        assert_eq!(request.agent_id, work.agent.id);
        self.requests.lock().unwrap().push(request);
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
                    id: "original product call @73".into(),
                    name: OP.into(),
                    arguments_json: json!({"path":"file", "replacement":AFTER}).to_string(),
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
async fn root(store: &Store, name: &str) -> String {
    store
        .execute(name, Command::CreateRoot { name: name.into() })
        .await
        .unwrap()
        .agent_id
}
async fn ready(store: &Store, agent: &str) {
    store
        .execute(
            &format!("send-{agent}"),
            Command::Send {
                target_id: agent.into(),
                source_id: None,
                text: "offline request".into(),
            },
        )
        .await
        .unwrap();
}
async fn settled(store: &Store, agents: &[String], parked: Option<&str>) {
    tokio::time::timeout(Duration::from_secs(8), async {
        let mut poll = tokio::time::interval(Duration::from_millis(5));
        loop {
            poll.tick().await;
            let mut all = true;
            for id in agents {
                let state = store.snapshot(id).await.unwrap().agent.state;
                assert_ne!(state, AgentState::NeedsAttention);
                all &= state
                    == if Some(id.as_str()) == parked {
                        AgentState::WaitingApproval
                    } else {
                        AgentState::Idle
                    };
            }
            if all {
                break;
            }
        }
    })
    .await
    .unwrap();
}

async fn offer_matrix(read: bool, write: bool) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("workspace");
    fs::create_dir(&path).unwrap();
    let store = Store::open(temp.path().join("db")).await.unwrap();
    let scope = demi_workspace::registration::register(&store, &path, vec![])
        .await
        .unwrap()
        .scope;
    let other = demi_workspace::registration::register(&store, &path, vec![])
        .await
        .unwrap()
        .scope;
    assert_ne!(scope, other, "different opaque IDs, same physical root");
    let exact = root(&store, "exact").await;
    let read_only = root(&store, "read-only").await;
    let process = root(&store, "process-only").await;
    let wrong = root(&store, "wrong-write").await;
    let missing = root(&store, "missing").await;
    for id in [&exact, &read_only] {
        demi_workspace::registration::grant(&store, id, &scope)
            .await
            .unwrap();
    }
    store
        .set_effect_grant(&exact, EffectKind::Write, Some(&scope))
        .await
        .unwrap();
    store
        .set_effect_grant(&process, EffectKind::Process, Some(&scope))
        .await
        .unwrap();
    store
        .set_effect_grant(&wrong, EffectKind::Write, Some(&other))
        .await
        .unwrap();
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: exact.clone(),
                name: "ungranted child".into(),
                prompt: "offline request".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let mut agents = vec![
        exact.clone(),
        read_only.clone(),
        process,
        wrong,
        missing,
        child.clone(),
    ];
    for id in &agents[..5] {
        ready(&store, id).await;
    }
    let observed = Arc::new(Mutex::new(Vec::new()));
    let prepared = demi_workspace::startup::prepare(
        &store,
        read.then_some(scope.as_str()),
        write.then_some(scope.as_str()),
        || {
            Ok(Arc::new(Offline {
                requests: observed.clone(),
                propose: None,
            }) as Arc<dyn Provider>)
        },
    )
    .await
    .unwrap();
    let runtime = super::tui::start_runtime(
        store.clone(),
        prepared.provider,
        prepared.read_host,
        prepared.write_proposal_host,
    )
    .await
    .unwrap();
    settled(&store, &agents, None).await;
    // Roots created while the frontend is live acquire no ambient grants either.
    let fresh = root(&store, "new-frontend-root").await;
    ready(&store, &fresh).await;
    agents.push(fresh.clone());
    settled(&store, &agents, None).await;
    runtime.shutdown().await.unwrap();
    let requests = observed.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        agents.len(),
        "all Ready records schedule, not just visible root"
    );
    for request in requests.iter() {
        assert_eq!(
            request.tools.iter().filter(|t| t.name == OP).count(),
            usize::from(write && request.agent_id == exact)
        );
        assert_eq!(
            request
                .tools
                .iter()
                .filter(|t| ["read_file", "list_files", "search"].contains(&t.name.as_str()))
                .count(),
            if read && [&exact, &read_only].contains(&&request.agent_id) {
                3
            } else {
                0
            }
        );
    }
    for id in [&child, &fresh] {
        assert!(store.workspace_grant(id).await.unwrap().scope.is_none());
        for kind in [EffectKind::Write, EffectKind::Process] {
            assert!(store.effect_grant(id, kind).await.unwrap().scope.is_none());
        }
    }
}
#[tokio::test]
async fn default_start_has_no_write_offer_even_with_saved_grant() {
    offer_matrix(false, false).await;
}
#[tokio::test]
async fn read_only_start_retains_no_write_offer() {
    offer_matrix(true, false).await;
}
#[tokio::test]
async fn write_only_start_filters_current_exact_grants_without_model_reads() {
    offer_matrix(false, true).await;
}
#[tokio::test]
async fn combined_start_offers_reads_and_exact_grant_proposals_without_writer() {
    offer_matrix(true, true).await;
}

#[tokio::test]
async fn real_tui_runtime_parks_private_proposal_but_never_approves_or_writes() {
    for read in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("privateRootProductStartup193");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("file"), BEFORE).unwrap();
        let store = Store::open(temp.path().join("db")).await.unwrap();
        let scope = demi_workspace::registration::register(&store, &path, vec![])
            .await
            .unwrap()
            .scope;
        let agent = root(&store, "root").await;
        store
            .set_effect_grant(&agent, EffectKind::Write, Some(&scope))
            .await
            .unwrap();
        demi_workspace::registration::grant(&store, &agent, &scope)
            .await
            .unwrap();
        ready(&store, &agent).await;
        let observed = Arc::new(Mutex::new(Vec::new()));
        let prepared = demi_workspace::startup::prepare(
            &store,
            read.then_some(scope.as_str()),
            Some(&scope),
            || {
                Ok(Arc::new(Offline {
                    requests: observed.clone(),
                    propose: Some(agent.clone()),
                }) as Arc<dyn Provider>)
            },
        )
        .await
        .unwrap();
        let runtime = super::tui::start_runtime(
            store.clone(),
            prepared.provider,
            prepared.read_host,
            prepared.write_proposal_host,
        )
        .await
        .unwrap();
        settled(&store, std::slice::from_ref(&agent), Some(&agent)).await;
        runtime.shutdown().await.unwrap();
        let approvals = store.approvals(&agent, 0, 100).await.unwrap();
        assert_eq!(approvals.len(), 1);
        let parked = store
            .parked_approval(&approvals[0].request.invocation_id)
            .await
            .unwrap();
        assert_eq!(parked.approval.invocation_state, InvocationState::Intent);
        assert_eq!(parked.approval.decision, None::<ApprovalDecision>);
        assert!(parked.result.is_none());
        assert_eq!(parked.call_id, "original product call @73");
        assert_ne!(
            parked.provider_invocation_id,
            parked.approval.request.invocation_id
        );
        let review = demi_workspace::file_edit::inspect(&parked.approval.request).unwrap();
        assert_eq!(review.before, BEFORE.as_bytes());
        assert_eq!(review.replacement, AFTER.as_bytes());
        let snapshot = store.snapshot(&agent).await.unwrap();
        assert!(!snapshot.messages.iter().any(|m| m.role == "tool_result"));
        let public = json!({"requests": *observed.lock().unwrap(), "snapshot": snapshot, "events": store.events(0, 1000).await.unwrap(), "effects": store.invocations(&agent, 0, 100).await.unwrap()}).to_string();
        for secret in [
            "privateRootProductStartup193",
            "privateBeforeProductStartup193",
            &review.diff,
        ] {
            assert!(!public.contains(secret));
        }
        assert!(
            store
                .search(&agent, "privateBeforeProductStartup193", 20)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(fs::read(path.join("file")).unwrap(), BEFORE.as_bytes());
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
    }
}

#[tokio::test]
async fn scripted_default_never_proposes_writes_even_when_explicitly_selected() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("root");
    fs::create_dir(&path).unwrap();
    let store = Store::open(temp.path().join("db")).await.unwrap();
    let scope = demi_workspace::registration::register(&store, &path, vec![])
        .await
        .unwrap()
        .scope;
    let agent = root(&store, "root").await;
    store
        .set_effect_grant(&agent, EffectKind::Write, Some(&scope))
        .await
        .unwrap();
    ready(&store, &agent).await;
    let prepared = demi_workspace::startup::prepare(&store, None, Some(&scope), || {
        Ok(Arc::new(ScriptedProvider::new(Duration::ZERO)) as Arc<dyn Provider>)
    })
    .await
    .unwrap();
    let runtime = super::tui::start_runtime(
        store.clone(),
        prepared.provider,
        prepared.read_host,
        prepared.write_proposal_host,
    )
    .await
    .unwrap();
    settled(&store, std::slice::from_ref(&agent), None).await;
    runtime.shutdown().await.unwrap();
    assert!(store.approvals(&agent, 0, 100).await.unwrap().is_empty());
}
