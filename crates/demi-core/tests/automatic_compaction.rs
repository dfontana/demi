#[path = "support/maintenance_activation.rs"]
mod maintenance_activation;
#[path = "support/maintenance_compaction.rs"]
mod maintenance_compaction;
#[path = "support/maintenance_retention.rs"]
mod maintenance_retention;

use async_trait::async_trait;
use demi_core::*;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;
struct Fake {
    requests: Mutex<Vec<ProviderRequest>>,
    summaries: AtomicUsize,
    gate: Option<(Semaphore, Semaphore)>,
    fail: bool,
    budget: usize,
    output: Option<ProviderResponse>,
    ledger: Option<Store>,
}
#[async_trait]
impl Provider for Fake {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "configured-small".into(),
        })
    }
    fn context_budget_bytes(&self, _: &ProviderSelection) -> usize {
        self.budget
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        _: Work,
        r: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let r = r.unwrap();
        assert!(valid_context(&r.context));
        if let Some(store) = &self.ledger {
            let invocation = store
                .invocations(&r.agent_id, 0, 100)
                .await
                .unwrap()
                .into_iter()
                .find(|i| i.intent.id == r.invocation_id)
                .unwrap();
            assert_eq!(invocation.state, InvocationState::Started);
            assert_eq!(invocation.provider_turn.unwrap().selection, r.selection);
            assert!(!r.invocation_id.starts_with("compact:"));
        }
        self.requests.lock().unwrap().push(r);
        Ok(TurnResult {
            outcome: TurnOutcome::Reply("new answer".into()),
            response: Some(response("new answer")),
        })
    }
    async fn summarize(
        &self,
        _: Work,
        r: ProviderRequest,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<ProviderResponse, ProviderFailure> {
        assert!(valid_context(&r.context));
        assert!(r.tools.is_empty());
        assert!(r.invocation_id.starts_with("compact:"));
        if let Some(store) = &self.ledger {
            let ledger = store.invocations(&r.agent_id, 0, 100).await.unwrap();
            assert!(ledger.iter().all(|i| !i.intent.id.starts_with("provider:")));
            let own = ledger
                .iter()
                .find(|i| i.intent.id == r.invocation_id)
                .unwrap();
            assert_eq!(own.state, InvocationState::Started);
            assert_eq!(own.provider_turn.as_ref().unwrap().selection, r.selection);
        }
        self.summaries.fetch_add(1, Ordering::SeqCst);
        if let Some((entered, release)) = &self.gate {
            entered.add_permits(1);
            release.acquire().await.unwrap().forget();
        }
        if self.fail {
            return Err(ProviderFailure::new(ProviderErrorKind::Transport));
        }
        if let Some(output) = &self.output {
            return Ok(output.clone());
        }
        Ok(response(
            "Nonverbatim: earlier fixture exchanges established the numbered work history; preserve source identities, inspect originals for exact evidence, continue the latest user task. No tool execution is inferred.",
        ))
    }
}
fn response(text: &str) -> ProviderResponse {
    ProviderResponse {
        text: text.into(),
        response_id: Some("fixture-summary".into()),
        usage: ProviderUsage {
            input_tokens: Some(100),
            output_tokens: Some(20),
            total_tokens: Some(120),
        },
        tool_calls: vec![],
    }
}
async fn seed(store: &Store, root: &str, start: usize, count: usize) {
    for n in start..start + count {
        store
            .execute(
                &format!("send-{n}"),
                Command::Send {
                    target_id: root.into(),
                    source_id: None,
                    text: format!("fixture goal {n}: {}", "detail ".repeat(40)),
                },
            )
            .await
            .unwrap();
        let w = store.claim(root).await.unwrap().unwrap();
        store
            .finish(
                &w,
                &format!("fixture answer {n}: {}", "evidence ".repeat(30)),
                false,
            )
            .await
            .unwrap();
    }
}
async fn state(store: &Store, root: &str, want: AgentState) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let s = store.snapshot(root).await.unwrap().agent.state;
            if s == want {
                break;
            }
            assert_ne!(
                s,
                AgentState::NeedsAttention,
                "events: {:?}",
                store.events(0, 1000).await.unwrap()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
fn fake(gate: bool, fail: bool) -> Arc<Fake> {
    Arc::new(Fake {
        requests: Mutex::new(vec![]),
        summaries: AtomicUsize::new(0),
        gate: gate.then(|| (Semaphore::new(0), Semaphore::new(0))),
        fail,
        budget: 24 * 1024,
        output: None,
        ledger: None,
    })
}
async fn assert_no_ordinary(store: &Store, target: &str) {
    let ledger = store.invocations(target, 0, 100).await.unwrap();
    assert!(
        ledger.iter().all(|i| !i.intent.id.starts_with("provider:")),
        "invented ordinary invocation: {ledger:?}"
    );
    let starts = store
        .events(0, 10000)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| {
            e.agent_id == target
                && e.kind == "invocation_started"
                && e.payload["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("provider:"))
        })
        .count();
    assert_eq!(starts, 0);
}
#[tokio::test]
async fn gated_summary_has_no_ordinary_start_until_success_and_never_after_stop() {
    for stopped in [false, true] {
        let store = Store::memory().await.unwrap();
        let root = store
            .execute(
                "root",
                Command::CreateRoot {
                    name: "fixture".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        seed(&store, &root, 0, 35).await;
        store
            .execute(
                "new",
                Command::Send {
                    target_id: root.clone(),
                    source_id: None,
                    text: "frozen recent input".into(),
                },
            )
            .await
            .unwrap();
        let sources = store.snapshot(&root).await.unwrap().messages;
        let mut provider = fake(true, false);
        Arc::get_mut(&mut provider).unwrap().ledger = Some(store.clone());
        let runtime = Runtime::start(store.clone(), provider.clone(), RuntimeConfig::default())
            .await
            .unwrap();
        tokio::time::timeout(
            Duration::from_secs(5),
            provider.gate.as_ref().unwrap().0.acquire(),
        )
        .await
        .unwrap()
        .unwrap()
        .forget();
        assert_no_ordinary(&store, &root).await;
        assert!(provider.requests.lock().unwrap().is_empty());
        let ledger = store.invocations(&root, 0, 100).await.unwrap();
        assert!(ledger.iter().any(|i|i.intent.id.starts_with("compact:")&&i.state==InvocationState::Started));
        let prep = store
            .events(0, 1000)
            .await
            .unwrap()
            .into_iter()
            .find(|e| e.kind == "context_preparation_intent")
            .unwrap();
        assert_eq!(prep.payload["selection"]["model"], "configured-small");
        if stopped {
            store
                .execute(
                    "stop",
                    Command::Cancel {
                        target_id: root.clone(),
                    },
                )
                .await
                .unwrap();
            let shutdown = tokio::spawn(runtime.shutdown());
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(!shutdown.is_finished());
            provider.gate.as_ref().unwrap().1.add_permits(32);
            shutdown.await.unwrap().unwrap();
            assert_no_ordinary(&store, &root).await;
            assert!(provider.requests.lock().unwrap().is_empty());
            let summary = store
                .invocations(&root, 0, 100)
                .await
                .unwrap()
                .into_iter()
                .find(|i| i.intent.id.starts_with("compact:"))
                .unwrap();
            assert_eq!(summary.state, InvocationState::Unknown);
            assert_eq!(
                summary
                    .provider_turn
                    .unwrap()
                    .response
                    .unwrap()
                    .usage
                    .total_tokens,
                Some(120)
            );
            assert!(
                store
                    .selected_context_summary(&root)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
                serde_json::to_value(sources).unwrap()
            );
        } else {
            provider.gate.as_ref().unwrap().1.add_permits(32);
            state(&store, &root, AgentState::Idle).await;
            runtime.shutdown().await.unwrap();
            let calls = provider.requests.lock().unwrap().clone();
            assert_eq!(calls.len(), 1);
            let ledger = store.invocations(&root, 0, 100).await.unwrap();
            let ordinary = ledger
                .iter()
                .filter(|i| i.intent.id.starts_with("provider:"))
                .collect::<Vec<_>>();
            assert_eq!(ordinary.len(), 1);
            assert_eq!(ordinary[0].intent.id, calls[0].invocation_id);
            assert_eq!(
                ordinary[0].provider_turn.as_ref().unwrap().selection,
                calls[0].selection
            );
            assert_eq!(ordinary[0].state, InvocationState::Succeeded);
            let events = store.events(0, 10000).await.unwrap();
            let starts = events
                .iter()
                .filter(|e| {
                    e.kind == "invocation_started" && e.payload["id"] == ordinary[0].intent.id
                })
                .collect::<Vec<_>>();
            assert_eq!(starts.len(), 1);
            assert!(
                events
                    .iter()
                    .filter(|e| e.kind == "context_compacted")
                    .all(|e| e.id < starts[0].id)
            );
        }
    }
}

#[tokio::test]
async fn automatic_and_repeated_compaction_keep_originals_suffix_sources_and_usage() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    seed(&store, &root, 0, 35).await;
    let original = store.snapshot(&root).await.unwrap().messages;
    let provider = fake(false, false);
    store
        .execute(
            "new",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "recent task must remain verbatim".into(),
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start(store.clone(), provider.clone(), RuntimeConfig::default())
        .await
        .unwrap();
    state(&store, &root, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    assert!(provider.summaries.load(Ordering::SeqCst) > 0);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    let first = store
        .selected_context_summary(&root)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.metadata.usage.unwrap().total_tokens, Some(120));
    assert_eq!(first.metadata.model, provider.selection());
    assert_eq!(
        serde_json::to_value(&store.snapshot(&root).await.unwrap().messages[..original.len()])
            .unwrap(),
        serde_json::to_value(&original).unwrap()
    );
    {
        let requests = provider.requests.lock().unwrap();
        let r = &requests[0];
        assert_eq!(r.context[0].role, ContextRole::Summary);
        assert!(
            r.context
                .iter()
                .any(|m| m.text.contains("recent task must remain verbatim"))
        );
        assert!(r.context.len() > 4);
    }
    seed(&store, &root, 100, 12).await;
    let before = store.snapshot(&root).await.unwrap().messages;
    store
        .execute(
            "new-again",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "second recent task".into(),
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start(store.clone(), provider.clone(), RuntimeConfig::default())
        .await
        .unwrap();
    state(&store, &root, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    let second = store
        .selected_context_summary(&root)
        .await
        .unwrap()
        .unwrap();
    assert!(second.revision > first.revision);
    assert!(second.basis.source_ids.len() > first.basis.source_ids.len());
    assert_eq!(
        serde_json::to_value(&store.snapshot(&root).await.unwrap().messages[..before.len()])
            .unwrap(),
        serde_json::to_value(before).unwrap()
    );
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    let ledger = store.invocations(&root, 0, 100).await.unwrap();
    assert!(
        ledger
            .iter()
            .filter(|i| i.intent.id.starts_with("compact:"))
            .all(|i| i.state == InvocationState::Succeeded
                && i.provider_turn
                    .as_ref()
                    .unwrap()
                    .response
                    .as_ref()
                    .unwrap()
                    .usage
                    .total_tokens
                    == Some(120))
    );
}
#[tokio::test]
async fn failed_summarizer_is_explicit_and_never_drops_or_runs_normal_turn() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    seed(&store, &root, 0, 30).await;
    store
        .execute(
            "new",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "keep me".into(),
            },
        )
        .await
        .unwrap();
    let original = store.snapshot(&root).await.unwrap().messages;
    let provider = fake(false, true);
    let runtime = Runtime::start(store.clone(), provider.clone(), RuntimeConfig::default())
        .await
        .unwrap();
    state(&store, &root, AgentState::NeedsAttention).await;
    runtime.shutdown().await.unwrap();
    assert_no_ordinary(&store, &root).await;
    assert!(provider.requests.lock().unwrap().is_empty());
    assert_eq!(
        serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
        serde_json::to_value(original).unwrap()
    );
    assert!(
        store
            .selected_context_summary(&root)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .invocations(&root, 0, 100)
            .await
            .unwrap()
            .iter()
            .any(|i| i.intent.id.starts_with("compact:") && i.state == InvocationState::Unknown)
    );
}
#[tokio::test]
async fn focused_compaction_is_idempotent_maintenance_without_transcript_or_normal_turn() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    seed(&store, &root, 0, 8).await;
    let original = store.snapshot(&root).await.unwrap().messages;
    let client = store.local_client();
    let token = client.conversation(&root).await.unwrap().token;
    let receipt = client
        .compact_conversation(
            "focus",
            token.clone(),
            &root,
            "Focus on goals and remaining tests",
        )
        .await
        .unwrap();
    assert_eq!(
        client
            .compact_conversation("focus", token, &root, "Focus on goals and remaining tests")
            .await
            .unwrap()
            .event_id,
        receipt.event_id
    );
    let provider = fake(false, false);
    let runtime = Runtime::start(store.clone(), provider.clone(), RuntimeConfig::default())
        .await
        .unwrap();
    state(&store, &root, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    assert!(provider.requests.lock().unwrap().is_empty());
    assert!(provider.summaries.load(Ordering::SeqCst) > 0);
    assert_no_ordinary(&store, &root).await;
    assert_eq!(
        serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
        serde_json::to_value(original).unwrap()
    );
    assert!(
        store
            .events(0, 1000)
            .await
            .unwrap()
            .iter()
            .any(|e| e.kind == "context_compaction_intent"
                && e.payload.to_string().contains("Focus on goals"))
    );
}
#[tokio::test]
async fn tiny_model_budget_fails_before_any_summarizer_or_normal_dispatch() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    seed(&store, &root, 0, 8).await;
    store
        .execute(
            "new",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "retain input".into(),
            },
        )
        .await
        .unwrap();
    let original = store.snapshot(&root).await.unwrap().messages;
    let mut provider = fake(false, false);
    Arc::get_mut(&mut provider).unwrap().budget = 128;
    let runtime = Runtime::start(store.clone(), provider.clone(), RuntimeConfig::default())
        .await
        .unwrap();
    state(&store, &root, AgentState::NeedsAttention).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(provider.summaries.load(Ordering::SeqCst), 0);
    assert_no_ordinary(&store, &root).await;
    assert!(provider.requests.lock().unwrap().is_empty());
    assert!(
        store
            .selected_context_summary(&root)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
        serde_json::to_value(original).unwrap()
    );
}
#[tokio::test]
async fn invalid_summary_retains_prior_selection_originals_and_reported_usage() {
    let mut with_tools = response("proposed summary");
    with_tools.tool_calls.push(ProposedToolCall {
        id: "invalid-summary-call".into(),
        name: "shell".into(),
        arguments_json: "{}".into(),
    });
    for bad in [response(""), response(&"x".repeat(1501)), with_tools] {
        let store = Store::memory().await.unwrap();
        let root = store
            .execute(
                "root",
                Command::CreateRoot {
                    name: "fixture".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        seed(&store, &root, 0, 8).await;
        let client = store.local_client();
        let token = client.conversation(&root).await.unwrap().token;
        client
            .compact_conversation("first", token, &root, "retain goals")
            .await
            .unwrap();
        let runtime = Runtime::start(store.clone(), fake(false, false), RuntimeConfig::default())
            .await
            .unwrap();
        state(&store, &root, AgentState::Idle).await;
        runtime.shutdown().await.unwrap();
        let selected = store
            .selected_context_summary(&root)
            .await
            .unwrap()
            .unwrap();
        let original = store.snapshot(&root).await.unwrap().messages;
        let token = client.conversation(&root).await.unwrap().token;
        client
            .compact_conversation("invalid", token, &root, "retain remaining tests")
            .await
            .unwrap();
        let mut provider = fake(false, false);
        Arc::get_mut(&mut provider).unwrap().output = Some(bad);
        let runtime = Runtime::start(store.clone(), provider.clone(), RuntimeConfig::default())
            .await
            .unwrap();
        state(&store, &root, AgentState::Idle).await;
        assert!(store.context_maintenance_failed(&root).await.unwrap());
        runtime.shutdown().await.unwrap();
        assert_no_ordinary(&store, &root).await;
        assert!(provider.requests.lock().unwrap().is_empty());
        assert_eq!(
            store
                .selected_context_summary(&root)
                .await
                .unwrap()
                .unwrap()
                .id,
            selected.id
        );
        assert_eq!(
            serde_json::to_value(store.snapshot(&root).await.unwrap().messages).unwrap(),
            serde_json::to_value(original).unwrap()
        );
        let bad = store
            .invocations(&root, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.intent.id.starts_with("compact:") && i.state == InvocationState::Unknown)
            .unwrap();
        assert_eq!(
            bad.provider_turn
                .unwrap()
                .response
                .unwrap()
                .usage
                .total_tokens,
            Some(120)
        );
    }
}

struct CatalogOnly;
#[async_trait]
impl Provider for CatalogOnly {
    fn task_model_catalog(&self) -> tasks::TaskModelCatalog {
        let option = |model: &str, window| tasks::TaskModelOption {
            selection: ProviderSelection {
                provider: "fixture".into(),
                model: model.into(),
            },
            context_window: window,
            thinking_levels: vec![],
        };
        tasks::TaskModelCatalog {
            default: Some(ProviderSelection {
                provider: "fixture".into(),
                model: "large".into(),
            }),
            cheap: None,
            models: vec![
                option("large", Some(200_000)),
                option("small", Some(4096)),
                option("unknown", None),
            ],
        }
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
}
#[test]
fn configured_budget_uses_selected_identity_metadata_not_session_default() {
    let provider = CatalogOnly;
    let identity = |model: &str| ProviderSelection {
        provider: "fixture".into(),
        model: model.into(),
    };
    assert_eq!(provider.context_budget_bytes(&identity("large")), 48 * 1024);
    assert_eq!(
        provider.context_budget_bytes(&identity("small")),
        4096 * 3 * 60 / 100
    );
    assert_eq!(
        provider.context_budget_bytes(&identity("unknown")),
        48 * 1024
    );
    assert_eq!(
        provider.context_budget_bytes(&identity("absent")),
        48 * 1024
    );
}
struct NoTools;
fn native_tools() -> Vec<native_policy::NativeTool> {
    vec![native_policy::NativeTool {
        access: native_policy::NativeAccess::Inspect,
        definition: ToolDefinition {
            name: "inspect_fixture".into(),
            description: "fake inspect".into(),
            parameters_json: r#"{"type":"object"}"#.into(),
        },
    }]
}
#[async_trait]
impl native_policy::NativeTaskHost for NoTools {
    async fn execute(
        &self,
        _: &Store,
        _: &native_policy::NativeToolDispatch,
        _: native_policy::NativeStop,
    ) -> anyhow::Result<native::NativeToolResult> {
        unreachable!()
    }
}
#[tokio::test]
async fn worker_compaction_does_not_block_foreground_and_stop_joins_then_reopens_paused() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("owned.db");
    let store = Store::open(&path).await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "foreground".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let policy = store
        .native_policy(
            &root,
            native_tools(),
            tasks::TaskExecution {
                cwd: "/fake/cwd".into(),
            },
        )
        .await
        .unwrap();
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: root.clone(),
                name: "worker".into(),
                prompt: "seed".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let w = store.claim(&child).await.unwrap().unwrap();
    store.finish(&w, "seeded", false).await.unwrap();
    seed(&store, &child, 0, 30).await;
    store
        .execute(
            "child-new",
            Command::Send {
                target_id: child.clone(),
                source_id: None,
                text: "worker recent input".into(),
            },
        )
        .await
        .unwrap();
    let provider = fake(true, false);
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider.clone(),
        RuntimeConfig::default(),
        policy.clone(),
        Arc::new(NoTools),
    )
    .await
    .unwrap();
    policy.activate();
    tokio::time::timeout(
        Duration::from_secs(5),
        provider.gate.as_ref().unwrap().0.acquire(),
    )
    .await
    .unwrap()
    .unwrap()
    .forget();
    assert!(
        store
            .invocations(&child, 0, 100)
            .await
            .unwrap()
            .iter()
            .any(|i| i.intent.id.starts_with("compact:") && i.state == InvocationState::Started)
    );
    let client = store.local_client();
    let view = client.conversation(&root).await.unwrap();
    client
        .submit_branch_input(
            "foreground-now",
            view.token.clone(),
            conversation::BranchInput::Send {
                target_id: root.clone(),
                text: "foreground remains available".into(),
            },
        )
        .await
        .unwrap();
    state(&store, &root, AgentState::Idle).await;
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    client
        .activate_conversation(
            "stop",
            view.token.clone(),
            &view.token.branch_id,
            conversation::ActivationMode::Stop,
        )
        .await
        .unwrap();
    assert_eq!(store.progress_conversation_activation().await.unwrap(), 0);
    let shutdown = tokio::spawn(runtime.shutdown());
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!shutdown.is_finished());
    provider.gate.as_ref().unwrap().1.add_permits(1);
    shutdown.await.unwrap().unwrap();
    assert!(
        store
            .selected_context_summary(&child)
            .await
            .unwrap()
            .is_none()
    );
    let old = store.invocations(&child, 0, 100).await.unwrap();
    assert_no_ordinary(&store, &child).await;
    assert!(
        old.iter()
            .filter(|i| i.intent.id.starts_with("compact:"))
            .all(|i| i
                .provider_turn
                .as_ref()
                .unwrap()
                .response
                .as_ref()
                .unwrap()
                .usage
                .total_tokens
                == Some(120))
    );
    assert!(
        old.iter()
            .any(|i| i.intent.id.starts_with("compact:") && i.state == InvocationState::Unknown)
    );
    let calls = provider.summaries.load(Ordering::SeqCst);
    drop(client);
    drop(policy);
    drop(store);
    let store = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(&path).await {
                Ok(s) => break s,
                Err(e)
                    if e.chain().any(|c| {
                        matches!(
                            c.downcast_ref::<std::fs::TryLockError>(),
                            Some(std::fs::TryLockError::WouldBlock)
                        ) || c
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::WouldBlock)
                    }) =>
                {
                    tokio::time::sleep(Duration::from_millis(5)).await
                }
                Err(e) => panic!("{e:#}"),
            }
        }
    })
    .await
    .unwrap();
    let policy = store
        .native_policy(
            &root,
            native_tools(),
            tasks::TaskExecution {
                cwd: "/fake/cwd".into(),
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider.clone(),
        RuntimeConfig::default(),
        policy,
        Arc::new(NoTools),
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(provider.summaries.load(Ordering::SeqCst), calls);
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    runtime.shutdown().await.unwrap();
}
#[tokio::test]
async fn automatic_summary_never_becomes_selected_on_fork_outside_its_source() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    seed(&store, &root, 0, 30).await;
    let user = store.snapshot(&root).await.unwrap().messages[4].id;
    store
        .execute(
            "new",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "original lateral-only task".into(),
            },
        )
        .await
        .unwrap();
    let provider = fake(false, false);
    let runtime = Runtime::start(store.clone(), provider.clone(), RuntimeConfig::default())
        .await
        .unwrap();
    state(&store, &root, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    let summary = store
        .selected_context_summary(&root)
        .await
        .unwrap()
        .unwrap();
    assert!(summary.basis.source_end > user);
    let client = store.local_client();
    let view = client.conversation(&root).await.unwrap();
    let fork = client
        .fork_conversation("fork", &view.token.branch_id, user)
        .await
        .unwrap()
        .agent_id;
    assert!(
        store
            .selected_context_summary(&fork)
            .await
            .unwrap()
            .is_none()
    );
    let branch = client.snapshot(&fork).await.unwrap().branch_id.unwrap();
    client
        .activate_conversation(
            "activate",
            view.token,
            &branch,
            conversation::ActivationMode::Wait,
        )
        .await
        .unwrap();
    assert_eq!(store.progress_conversation_activation().await.unwrap(), 1);
    let view = client.conversation(&root).await.unwrap();
    client
        .submit_branch_input(
            "fresh",
            view.token,
            conversation::BranchInput::Send {
                target_id: fork.clone(),
                text: "fork latest".into(),
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start(store.clone(), provider.clone(), RuntimeConfig::default())
        .await
        .unwrap();
    state(&store, &fork, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    {
        let requests = provider.requests.lock().unwrap();
        let r = requests.last().unwrap();
        assert!(
            r.context.iter().all(|m| m.role != ContextRole::Summary
                && !m.text.contains("original lateral-only task"))
        );
        assert!(r.context.iter().any(|m| m.text.contains("fork latest")));
    }
    assert_eq!(
        store
            .selected_context_summary(&root)
            .await
            .unwrap()
            .unwrap()
            .id,
        summary.id
    );
}
