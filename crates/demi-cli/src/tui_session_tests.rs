//! Frontend session commands operate the real router/Store, without credentials or a wire.
use super::*;
use async_trait::async_trait;
use demi_core::{
    ProposedToolCall, ProviderFailure, ProviderProgress, ProviderRequest, ProviderResponse,
    ProviderSelection, ProviderUsage, TurnOutcome, TurnResult, Work,
};
use demi_provider::{
    model_pool::{ModelPoolConfig, ProviderAvailability},
    routing::RoutedProvider,
};
use demi_workspace::native_tools::OrdinaryNativeHost;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::broadcast;

struct Adapter {
    model: String,
    overflow: AtomicBool,
    requests: Arc<std::sync::Mutex<Vec<ProviderRequest>>>,
}
#[async_trait]
impl Provider for Adapter {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "openai".into(),
            model: self.model.clone(),
        })
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        _: Work,
        request: Option<ProviderRequest>,
        _: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        let request = request.unwrap();
        assert_eq!(request.selection.model, self.model);
        self.requests.lock().unwrap().push(request.clone());
        let calls = if self.overflow.swap(false, Ordering::SeqCst) {
            vec![ProposedToolCall {
                id: format!("batch-{}", request.run_id),
                name: "delegate_task".into(),
                arguments_json:
                    r#"{"tasks":[{"name":"a","prompt":"a"},{"name":"b","prompt":"b"}]}"#.into(),
            }]
        } else {
            Vec::new()
        };
        let response = ProviderResponse {
            text: "done".into(),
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
fn routed(overflow: bool) -> Arc<RoutedProvider> {
    routed_with_requests(overflow).0
}
fn routed_with_requests(
    overflow: bool,
) -> (
    Arc<RoutedProvider>,
    Arc<std::sync::Mutex<Vec<ProviderRequest>>>,
) {
    let config=br#"{"version":1,"models":[{"model":"openai/pro"},{"model":"openai/lite"},{"model":"openai/other"}],"default":"pro","cheap":"lite"}"#;
    let router = ModelPoolConfig::from_json(config)
        .unwrap()
        .build_router(ProviderAvailability {
            openai: true,
            codex: false,
        })
        .unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut adapters = std::collections::HashMap::new();
    for model in ["pro", "lite", "other"] {
        let p: Arc<dyn Provider> = Arc::new(Adapter {
            model: model.into(),
            overflow: AtomicBool::new(overflow && model == "pro"),
            requests: requests.clone(),
        });
        adapters.insert(format!("openai/{model}"), p);
    }
    (
        Arc::new(
            RoutedProvider::new(
                router,
                adapters,
                demi_provider::model_pool::ModelPreset::Default,
                Default::default(),
            )
            .unwrap(),
        ),
        requests,
    )
}

#[tokio::test]
async fn session_model_commands_are_real_insert_only_then_submit_and_never_rewrite_presets() {
    let s = Store::memory().await.unwrap();
    let client = s.local_client();
    let r = find_or_create_root(&client).await.unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let host = OrdinaryNativeHost::new();
    let p = s
        .native_policy(
            &r,
            host.tools(),
            demi_workspace::native_tools::OrdinaryNativeHost::execution(temporary.path())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let routed = routed(false);
    let mut app = App::with_native_policy(r, p);
    app.attach_session(s, Some(routed.clone()));
    app.refresh(&client).await.unwrap();
    assert!(app.command_catalog.commands.contains_key("models"));
    assert!(app.command_catalog.commands.contains_key("default-model"));
    app.input = "/def".into();
    handle_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &mut app,
        &client,
    )
    .await
    .unwrap();
    assert_eq!(app.input, "/default-model ");
    assert_eq!(
        routed.router().snapshot().effective_default.canonical_id(),
        "openai/pro"
    );
    app.input = "/default-model other".into();
    submit_input(&mut app, &client).await.unwrap();
    assert_eq!(
        routed.router().snapshot().effective_default.canonical_id(),
        "openai/other"
    );
    assert_eq!(
        routed.router().snapshot().saved_default.canonical_id(),
        "openai/pro"
    );
    assert!(app.status.contains("Configuration unchanged"));
    app.input = "/cheap-model unknown".into();
    submit_input(&mut app, &client).await.unwrap();
    assert!(app.status_error);
    assert_eq!(app.input, "/cheap-model unknown");
    assert_eq!(
        routed.router().snapshot().effective_cheap.canonical_id(),
        "openai/lite"
    );
    app.input = "/models".into();
    submit_input(&mut app, &client).await.unwrap();
    assert!(app.status.contains("openai/other"));
    assert!(app.status.contains("Thinking unsupported"));
}

#[tokio::test]
async fn capacity_prompt_and_permit_deny_commands_use_real_runtime_without_replaying_assignment() {
    let s = Store::memory().await.unwrap();
    let client = s.local_client();
    let r = find_or_create_root(&client).await.unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let host = Arc::new(OrdinaryNativeHost::new());
    let p = s
        .native_policy(
            &r,
            host.tools(),
            demi_workspace::native_tools::OrdinaryNativeHost::execution(temporary.path())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    s.configure_worker_limits(
        &p,
        demi_core::tasks::WorkerLimits {
            concurrent: 1,
            fanout: 1,
        },
    )
    .await
    .unwrap();
    let routed = routed(true);
    let runtime = Runtime::start_with_native_policy(
        s.clone(),
        routed.clone(),
        RuntimeConfig::default(),
        p.clone(),
        host,
    )
    .await
    .unwrap();
    let mut app = App::with_native_policy(r.clone(), p.clone());
    app.attach_session(s.clone(), Some(routed));
    app.input = "delegate batch".into();
    submit_input(&mut app, &client).await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            app.refresh(&client).await.unwrap();
            if !app.capacity.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    let id = app.capacity[0].id;
    assert_eq!(app.capacity[0].decision, "pending");
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(160, 24)).unwrap();
    terminal.draw(|frame| render(frame, &mut app)).unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains(&format!("/permit {id} or /deny {id}")));
    app.input = format!("/permit {id}");
    submit_input(&mut app, &client).await.unwrap();
    assert_eq!(
        s.worker_limits(&p).await.unwrap(),
        demi_core::tasks::WorkerLimits {
            concurrent: 2,
            fanout: 2
        }
    );
    assert_eq!(
        s.agents().await.unwrap().len(),
        1,
        "permission must not replay task intent"
    );
    app.input = "/deny 99999".into();
    submit_input(&mut app, &client).await.unwrap();
    assert!(app.status_error);
    assert_eq!(s.worker_limits(&p).await.unwrap().concurrent, 2);
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn tui_model_controls_change_real_turn_routing_not_existing_workers_and_navigation_restores_paused()
 {
    let s = Store::memory().await.unwrap();
    let client = s.local_client();
    let r = find_or_create_root(&client).await.unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let host = Arc::new(OrdinaryNativeHost::new());
    let policy = s
        .native_policy(
            &r,
            host.tools(),
            demi_workspace::native_tools::OrdinaryNativeHost::execution(temporary.path())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let (routed, requests) = routed_with_requests(true);
    let runtime = Runtime::start_with_native_policy(
        s.clone(),
        routed.clone(),
        RuntimeConfig::default(),
        policy.clone(),
        host,
    )
    .await
    .unwrap();
    let mut app = App::with_native_policy(r.clone(), policy.clone());
    app.attach_session(s.clone(), Some(routed.clone()));
    app.input = "delegate".into();
    submit_input(&mut app, &client).await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let agents = s.agents().await.unwrap();
            if agents.len() == 3 && agents.iter().all(|a| a.state == AgentState::Idle) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    let worker = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.parent_id.is_some())
        .unwrap()
        .id;
    let original = s.task_record(&worker).await.unwrap().unwrap();
    app.input = "/default-model other".into();
    submit_input(&mut app, &client).await.unwrap();
    app.input = "next emissary turn".into();
    submit_input(&mut app, &client).await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if s.snapshot(&r).await.unwrap().agent.state == AgentState::Idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        requests
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|q| q.agent_id == r)
            .unwrap()
            .selection
            .model,
        "other"
    );
    app.selected_id = worker.clone();
    app.refresh(&client).await.unwrap();
    app.input = "continue pinned worker".into();
    submit_input(&mut app, &client).await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if s.snapshot(&worker).await.unwrap().agent.state == AgentState::Idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        requests
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|q| q.agent_id == worker)
            .unwrap()
            .selection
            .model,
        "pro"
    );
    assert_eq!(
        s.task_record(&worker).await.unwrap().unwrap().model,
        original.model
    );
    runtime.shutdown().await.unwrap();
    let fresh_policy = s
        .native_policy(
            &r,
            OrdinaryNativeHost::new().tools(),
            OrdinaryNativeHost::execution(temporary.path())
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let mut restored = App::with_native_policy(r, fresh_policy);
    restored.attach_session(s, Some(routed));
    restored.restore_input_target().await.unwrap();
    restored.refresh(&client).await.unwrap();
    assert_eq!(restored.selected_id, worker);
    assert!(!restored.conversation_active);
    assert!(!restored.direct_work);
}
