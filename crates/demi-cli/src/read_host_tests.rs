#![cfg(target_os = "linux")]

use async_trait::async_trait;
use demi_core::{
    AgentState, Command, ContextRole, EffectKind, ProposedToolCall, Provider, ProviderErrorKind,
    ProviderFailure, ProviderProgress, ProviderRequest, ProviderResponse, ProviderSelection,
    ProviderUsage, Store, ToolResult, TurnOutcome, TurnResult, Work,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::broadcast,
    time::{sleep, timeout},
};

use crate::tui;

const SELECTED: &str = "SELECTED_SCOPE_ONLY_needle";
const OTHER: &str = "OTHER_SCOPE_MUST_NOT_LEAK_needle";
const IDS: [&str; 3] = ["read/é-1", "list:nonconventional-2", "search?3"];

#[derive(Default)]
struct Observed {
    requests: Mutex<Vec<ProviderRequest>>,
    steps: Mutex<HashMap<String, usize>>,
}

struct FixtureProvider {
    selected: String,
    mixed: String,
    child: String,
    observed: Arc<Observed>,
}

#[async_trait]
impl Provider for FixtureProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "offline-fixture".into(),
            model: "local".into(),
        })
    }

    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("fixture requires a projected request")
    }

    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        _: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let request =
            request.ok_or_else(|| ProviderFailure::new(ProviderErrorKind::InvalidRequest))?;
        self.observed.requests.lock().unwrap().push(request);
        let step = {
            let mut steps = self.observed.steps.lock().unwrap();
            let step = steps.entry(work.agent.id.clone()).or_default();
            let result = *step;
            *step += 1;
            result
        };
        let (id, name, args) = if work.agent.id == self.selected {
            match step {
                0 => (
                    IDS[0],
                    "read_file",
                    json!({"path":"chosen.txt","max_bytes":1024}),
                ),
                1 => (IDS[1], "list_files", json!({"path":"","max_depth":0})),
                2 => (
                    IDS[2],
                    "search",
                    json!({"path":"","query":"needle","max_depth":0,"max_hits":4}),
                ),
                _ => ("", "", Value::Null),
            }
        } else if work.agent.id == self.mixed || work.agent.id == self.child {
            if step == 0 {
                (
                    if work.agent.id == self.mixed {
                        "mixed-attempt"
                    } else {
                        "child-forgery"
                    },
                    "read_file",
                    json!({"path":"chosen.txt","max_bytes":1024}),
                )
            } else {
                ("", "", Value::Null)
            }
        } else {
            ("", "", Value::Null)
        };
        let calls = if id.is_empty() {
            Vec::new()
        } else {
            vec![ProposedToolCall {
                id: id.into(),
                name: name.into(),
                arguments_json: args.to_string(),
            }]
        };
        let response = ProviderResponse {
            text: "offline response".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: calls,
        };
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}

fn pairs(messages: &[demi_core::Message]) -> Vec<(String, Value)> {
    let mut pairs = Vec::new();
    for pair in messages.windows(2) {
        if pair[0].role == "assistant_calls" && pair[1].role == "tool_result" {
            let proposal: ProviderResponse = serde_json::from_str(&pair[0].content).unwrap();
            let result: ToolResult = serde_json::from_str(&pair[1].content).unwrap();
            assert_eq!(proposal.tool_calls.len(), 1);
            assert_eq!(proposal.tool_calls[0].id, result.call_id);
            pairs.push((result.call_id, serde_json::from_str(&result.text).unwrap()));
        }
    }
    pairs
}

#[tokio::test]
async fn actual_tui_startup_path_pairs_selected_reads_and_denies_other_scopes_after_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let selected_dir = temp.path().join("selected");
    let other_dir = temp.path().join("other");
    fs::create_dir(&selected_dir).unwrap();
    fs::create_dir(&other_dir).unwrap();
    fs::write(selected_dir.join("chosen.txt"), SELECTED).unwrap();
    fs::write(other_dir.join("chosen.txt"), OTHER).unwrap();
    let db = temp.path().join("state.sqlite");
    let store = Store::open(&db).await.unwrap();
    let scope = demi_workspace::registration::register(&store, &selected_dir, vec![])
        .await
        .unwrap()
        .scope;
    let other_scope = demi_workspace::registration::register(&store, &other_dir, vec![])
        .await
        .unwrap()
        .scope;
    let selected = store
        .execute(
            "selected",
            Command::CreateRoot {
                name: "selected".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let mixed = store
        .execute(
            "mixed",
            Command::CreateRoot {
                name: "mixed".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: selected.clone(),
                name: "ungranted-child".into(),
                prompt: "inspect workspace".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    demi_workspace::registration::grant(&store, &selected, &scope)
        .await
        .unwrap();
    demi_workspace::registration::grant(&store, &mixed, &other_scope)
        .await
        .unwrap();
    store
        .set_effect_grant(&selected, EffectKind::Write, Some(&scope))
        .await
        .unwrap();
    let grants = [selected.clone(), mixed.clone(), child.clone()];
    let before = futures_grants(&store, &grants).await;
    for (id, target) in [("ready-selected", &selected), ("ready-mixed", &mixed)] {
        store
            .execute(
                id,
                Command::Send {
                    target_id: target.clone(),
                    source_id: None,
                    text: "inspect".into(),
                },
            )
            .await
            .unwrap();
    }
    // Exercise the same reconstruction/provider boundary as the CLI Tui branch.
    let observed = Arc::new(Observed::default());
    let prepared = demi_workspace::startup::prepare(&store, Some(&scope), None, || {
        Ok(Arc::new(FixtureProvider {
            selected: selected.clone(),
            mixed: mixed.clone(),
            child: child.clone(),
            observed: observed.clone(),
        }) as Arc<dyn Provider>)
    })
    .await
    .unwrap();
    assert!(
        prepared.write_proposal_host.is_none(),
        "Read-only TUI startup never installs a Write proposal host"
    );
    assert_eq!(
        store
            .effect_grant(&selected, EffectKind::Write)
            .await
            .unwrap()
            .scope
            .as_deref(),
        Some(scope.as_str()),
        "the regression fixture has a saved Write grant"
    );
    let runtime = tui::start_runtime(store.clone(), prepared.provider, prepared.read_host, None)
        .await
        .unwrap();
    timeout(Duration::from_secs(8), async {
        loop {
            let snapshots = [
                store.snapshot(&selected).await.unwrap(),
                store.snapshot(&mixed).await.unwrap(),
                store.snapshot(&child).await.unwrap(),
            ];
            assert!(
                snapshots
                    .iter()
                    .all(|s| s.agent.state != AgentState::NeedsAttention)
            );
            if snapshots.iter().all(|s| s.agent.state == AgentState::Idle)
                && snapshots
                    .iter()
                    .map(|s| pairs(&s.messages).len())
                    .collect::<Vec<_>>()
                    == [3, 1, 1]
            {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    runtime.shutdown().await.unwrap();
    drop(store);
    let store = timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(store) = Store::open(&db).await {
                break store;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        futures_grants(&store, &grants).await,
        before,
        "startup/read dispatch must not mutate grants"
    );
    let selected_pairs = pairs(&store.snapshot(&selected).await.unwrap().messages);
    assert_eq!(
        selected_pairs
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        IDS
    );
    assert_eq!(selected_pairs[0].1["data"]["data"]["text"], SELECTED);
    assert!(
        selected_pairs[1].1["data"]["data"]["paths"]
            .to_string()
            .contains("chosen.txt")
    );
    assert!(
        selected_pairs[2].1["data"]["data"]["hits"]
            .to_string()
            .contains(SELECTED)
    );
    for id in [&mixed, &child] {
        let denied = pairs(&store.snapshot(id).await.unwrap().messages);
        assert_eq!(denied.len(), 1);
        assert_eq!(denied[0].1, json!({"error":"denied"}));
        let text = serde_json::to_string(&denied).unwrap();
        assert!(!text.contains(SELECTED));
        assert!(!text.contains(OTHER));
    }
    let requests = observed.requests.lock().unwrap();
    assert!(
        requests
            .iter()
            .flat_map(|request| &request.tools)
            .all(|tool| {
                let name = tool.name.to_ascii_lowercase();
                !name.contains("write") && !name.contains("edit")
            }),
        "Read-only TUI provider requests must not advertise Write tools, even with a saved Write grant"
    );
    let child_request = requests.iter().find(|r| r.agent_id == child).unwrap();
    assert!(
        child_request
            .tools
            .iter()
            .all(|t| !["read_file", "list_files", "search"].contains(&t.name.as_str()))
    );
    let mixed_request = requests.iter().find(|r| r.agent_id == mixed).unwrap();
    assert_eq!(
        mixed_request
            .tools
            .iter()
            .filter(|t| ["read_file", "list_files", "search"].contains(&t.name.as_str()))
            .count(),
        3,
        "other granted scopes currently see definitions, but the single-scope host denies dispatch"
    );
    for id in IDS {
        let request = requests
            .iter()
            .filter(|r| r.agent_id == selected)
            .find(|r| {
                r.context.windows(2).any(|p| {
                    p[0].role == ContextRole::AssistantCalls
                        && p[1].role == ContextRole::ToolResult
                        && serde_json::from_str::<ToolResult>(&p[1].text)
                            .unwrap()
                            .call_id
                            == id
                })
            })
            .unwrap();
        assert!(demi_core::provider::valid_context(&request.context));
    }
}

async fn futures_grants(
    store: &Store,
    agents: &[String; 3],
) -> Vec<demi_core::store::WorkspaceGrant> {
    let mut grants = Vec::new();
    for id in agents {
        grants.push(store.workspace_grant(id).await.unwrap());
    }
    grants
}

#[tokio::test]
async fn absent_opt_in_keeps_granted_agent_without_read_definitions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    fs::create_dir(&root).unwrap();
    let store = Store::open(temp.path().join("store.sqlite")).await.unwrap();
    let scope = demi_workspace::registration::register(&store, &root, vec![])
        .await
        .unwrap()
        .scope;
    let selected = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    demi_workspace::registration::grant(&store, &selected, &scope)
        .await
        .unwrap();
    store
        .execute(
            "send",
            Command::Send {
                target_id: selected.clone(),
                source_id: None,
                text: "inspect".into(),
            },
        )
        .await
        .unwrap();
    let observed = Arc::new(Observed::default());
    let prepared = demi_workspace::startup::prepare(&store, None, None, || {
        Ok(Arc::new(FixtureProvider {
            selected: "unmatched".into(),
            mixed: "unmatched".into(),
            child: "unmatched".into(),
            observed: observed.clone(),
        }) as Arc<dyn Provider>)
    })
    .await
    .unwrap();
    assert!(prepared.read_host.is_none());
    assert!(prepared.write_proposal_host.is_none());
    let runtime = tui::start_runtime(store.clone(), prepared.provider, prepared.read_host, None)
        .await
        .unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            if store.snapshot(&selected).await.unwrap().agent.state == AgentState::Idle {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    runtime.shutdown().await.unwrap();
    assert!(observed.requests.lock().unwrap().iter().all(|r| {
        r.tools
            .iter()
            .all(|t| !["read_file", "list_files", "search"].contains(&t.name.as_str()))
    }));
    assert!(pairs(&store.snapshot(&selected).await.unwrap().messages).is_empty());
}
