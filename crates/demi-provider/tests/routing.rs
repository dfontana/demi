use anyhow::Result;
use async_trait::async_trait;
use demi_core::{native::NativeToolResult, native_policy::*, tasks::*, *};
use demi_provider::{
    model_pool::{ModelPoolConfig, ModelPreset, ProviderAvailability, SessionModelRouter},
    routing::RoutedProvider,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Semaphore, broadcast};

const CONFIG: &str = r#"{"version":1,"models":[{"model":"openai/pro","context_window":100000},{"model":"openai/lite","context_window":32000},{"model":"openai/other","context_window":200000}],"default":"pro","cheap":"lite"}"#;
struct Shared {
    requests: Mutex<Vec<ProviderRequest>>,
    actions: Mutex<HashMap<String, VecDeque<Value>>>,
    gate: Arc<Semaphore>,
    block_first: AtomicBool,
}
struct Adapter {
    model: String,
    shared: Arc<Shared>,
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
        w: Work,
        request: Option<ProviderRequest>,
        _: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        let request = request.unwrap();
        assert_eq!(Some(request.selection.clone()), self.selection());
        assert!(valid_context(&request.context));
        self.shared.requests.lock().unwrap().push(request);
        if self.shared.block_first.swap(false, Ordering::SeqCst) {
            self.shared.gate.acquire().await.unwrap().forget();
        }
        let action = self
            .shared
            .actions
            .lock()
            .unwrap()
            .entry(w.agent.name.clone())
            .or_default()
            .pop_front();
        let response = ProviderResponse {
            text: "done".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: action
                .map(|value| ProposedToolCall {
                    id: value["id"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("call-{}", w.run_id)),
                    name: value["name"].as_str().unwrap().into(),
                    arguments_json: value["args"].to_string(),
                })
                .into_iter()
                .collect(),
        };
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}
fn fixture(block: bool) -> (Arc<RoutedProvider>, SessionModelRouter, Arc<Shared>) {
    fixture_config(block, CONFIG)
}
fn fixture_config(
    block: bool,
    config: &str,
) -> (Arc<RoutedProvider>, SessionModelRouter, Arc<Shared>) {
    let router = ModelPoolConfig::from_json(config.as_bytes())
        .unwrap()
        .build_router(ProviderAvailability {
            openai: true,
            codex: false,
        })
        .unwrap();
    let shared = Arc::new(Shared {
        requests: Mutex::new(Vec::new()),
        actions: Mutex::new(HashMap::new()),
        gate: Arc::new(Semaphore::new(0)),
        block_first: AtomicBool::new(block),
    });
    let mut adapters = HashMap::new();
    for model in router.registry().models() {
        let p: Arc<dyn Provider> = Arc::new(Adapter {
            model: model.model_id().into(),
            shared: shared.clone(),
        });
        adapters.insert(model.canonical_id().to_owned(), p);
    }
    (
        Arc::new(
            RoutedProvider::new(
                router.clone(),
                adapters,
                ModelPreset::Default,
                TaskModelRequest::default(),
            )
            .unwrap(),
        ),
        router,
        shared,
    )
}
struct Host;
#[async_trait]
impl NativeTaskHost for Host {
    async fn execute(
        &self,
        _: &Store,
        _: &NativeToolDispatch,
        _: NativeStop,
    ) -> Result<NativeToolResult> {
        Ok(NativeToolResult::Output("{}".into()))
    }
}
fn tools() -> Vec<NativeTool> {
    vec![NativeTool {
        definition: ToolDefinition {
            name: "mutate".into(),
            description: "work".into(),
            parameters_json: r#"{"type":"object"}"#.into(),
        },
        access: NativeAccess::Work,
    }]
}
async fn root(s: &Store) -> String {
    s.execute(
        "root",
        Command::CreateRoot {
            name: "emissary".into(),
        },
    )
    .await
    .unwrap()
    .agent_id
}
async fn send(s: &Store, r: &str, text: &str) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    s.execute(
        &format!("send-{}", NEXT.fetch_add(1, Ordering::SeqCst)),
        Command::Send {
            target_id: r.into(),
            source_id: None,
            text: text.into(),
        },
    )
    .await
    .unwrap();
}
async fn idle(s: &Store, r: &str) {
    let waited = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if s.snapshot(r).await.unwrap().agent.state == AgentState::Idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    assert!(
        waited.is_ok(),
        "expected Idle, observed {:?}",
        s.snapshot(r).await.unwrap().agent.state
    );
}
async fn requests(shared: &Shared, n: usize) {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if shared.requests.lock().unwrap().len() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
fn push(shared: &Shared, args: Value) {
    shared
        .actions
        .lock()
        .unwrap()
        .entry("emissary".into())
        .or_default()
        .push_back(args);
}
async fn result(s: &Store, r: &str) -> Value {
    let snap = s.snapshot(r).await.unwrap();
    let result: ToolResult = serde_json::from_str(
        &snap
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "tool_result")
            .unwrap()
            .content,
    )
    .unwrap();
    serde_json::from_str(&result.text).unwrap()
}

async fn reopen(path: &std::path::Path) -> Store {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match Store::open(path).await {
                Ok(store) => break store,
                Err(error) => {
                    assert!(error.chain().any(|cause| matches!(
                        cause.downcast_ref::<std::fs::TryLockError>(),
                        Some(std::fs::TryLockError::WouldBlock)
                    )));
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        }
    })
    .await
    .unwrap()
}

async fn missing_durable_pin_after_reopen(reuse: bool) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pin.db");
    let s = Store::open(&path).await.unwrap();
    let r = root(&s).await;
    let (provider, _, shared) = fixture(false);
    let p = s
        .native_policy(
            &r,
            tools(),
            demi_core::tasks::TaskExecution {
                cwd: "/tmp/demi-fake-host".into(),
            },
        )
        .await
        .unwrap();
    push(
        &shared,
        json!({"name":"delegate_task","args":{"tasks":[{"name":"worker","prompt":"work","model":{"minimum_context_window":90000}}]}}),
    );
    send(&s, &r, "assign pinned worker").await;
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        provider,
        RuntimeConfig::default(),
        p.clone(),
        Arc::new(Host),
    )
    .await
    .unwrap();
    p.activate();
    idle(&s, &r).await;
    let c = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "worker")
        .unwrap()
        .id;
    idle(&s, &c).await;
    let pin = s.task_record(&c).await.unwrap().unwrap();
    assert_eq!(pin.model.selection.model, "pro");
    assert_eq!(pin.model.minimum_context_window, Some(90000));
    let old_invocations = s.invocations(&c, 0, 100).await.unwrap();
    rt.shutdown().await.unwrap();
    drop(p);
    drop(s);

    let s = reopen(&path).await;
    let (provider, _, shared) = fixture_config(
        false,
        r#"{"version":1,"models":[{"model":"openai/pro-next","context_window":100000},{"model":"openai/lite","context_window":32000}],"default":"pro-next","cheap":"lite"}"#,
    );
    // This still is a legitimate fuzzy *new request*, not a valid durable pin.
    assert_eq!(
        provider
            .resolve_task_model(&TaskModelRequest {
                model: Some("openai/pro".into()),
                ..Default::default()
            })
            .unwrap()
            .selection
            .model,
        "pro-next"
    );
    let p = s
        .native_policy(
            &r,
            tools(),
            demi_core::tasks::TaskExecution {
                cwd: "/tmp/demi-fake-host".into(),
            },
        )
        .await
        .unwrap();
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        provider,
        RuntimeConfig::default(),
        p.clone(),
        Arc::new(Host),
    )
    .await
    .unwrap();
    if reuse {
        push(
            &shared,
            json!({"name":"delegate_task","args":{"tasks":[{"name":"reused","prompt":"reuse old pin","worker_id":c}]}}),
        );
        send(&s, &r, "reuse after reopening changed pool").await;
        p.activate();
        idle(&s, &r).await;
        assert_eq!(result(&s, &r).await["error"], "model_unavailable");
        assert_eq!(s.snapshot(&c).await.unwrap().agent.state, AgentState::Idle);
    } else {
        send(&s, &c, "continue old pin").await;
        p.activate();
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                if s.snapshot(&c).await.unwrap().agent.state == AgentState::NeedsAttention {
                    break;
                }
                assert!(
                    shared.requests.lock().unwrap().is_empty(),
                    "missing durable model was replaced by a fuzzy match"
                );
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
    }
    let after = s.task_record(&c).await.unwrap().unwrap();
    assert_eq!(
        after.model, pin.model,
        "unavailable pins must not change models"
    );
    assert_eq!(after.origin, pin.origin);
    assert_eq!(after.call_id, pin.call_id);
    assert_eq!(after.assigned_by, pin.assigned_by);
    if reuse {
        assert_eq!(after, pin, "failed reuse must not create a new assignment");
    }
    assert_eq!(
        s.invocations(&c, 0, 100).await.unwrap().len(),
        old_invocations.len(),
        "no replacement dispatch may create provider intent"
    );
    assert!(
        shared
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|q| q.agent_id != c)
    );
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn persisted_worker_pin_missing_on_reopen_never_falls_back_to_fuzzy_replacement() {
    missing_durable_pin_after_reopen(false).await;
}

#[tokio::test]
async fn reused_worker_pin_missing_on_reopen_is_unavailable_without_new_assignment_or_dispatch() {
    missing_durable_pin_after_reopen(true).await;
}

#[test]
fn durable_pin_validation_requires_exact_canonical_identity_and_satisfied_constraints() {
    let (provider, _, _) = fixture(false);
    let pin = provider
        .resolve_task_model(&TaskModelRequest {
            model: Some("pro".into()),
            minimum_context_window: Some(90000),
            ..Default::default()
        })
        .unwrap();
    assert!(provider.validate_task_model(&pin).is_ok());
    for identity in ["PRO", "pro", "pro-next"] {
        let mut changed = pin.clone();
        changed.selection.model = identity.into();
        if identity == "pro" {
            changed.selection.provider = "OpenAI".into();
        }
        assert!(provider.validate_task_model(&changed).is_err());
    }
    let mut changed = pin.clone();
    changed.minimum_context_window = Some(100001);
    assert!(provider.validate_task_model(&changed).is_err());
    changed.minimum_context_window = Some(0);
    assert!(provider.validate_task_model(&changed).is_err());
    changed = pin;
    changed.thinking = Some("high".into());
    assert!(provider.validate_task_model(&changed).is_err());
}

struct Flip {
    inner: Arc<RoutedProvider>,
    first: AtomicBool,
}
#[async_trait]
impl Provider for Flip {
    fn selection_for_work(
        &self,
        w: &Work,
        pin: Option<&TaskModel>,
    ) -> Result<Option<ProviderSelection>> {
        let frozen = self.inner.selection_for_work(w, pin)?;
        if self.first.swap(false, Ordering::SeqCst) {
            self.inner
                .router()
                .set_session_override(ModelPreset::Default, "other")
                .unwrap();
        }
        Ok(frozen)
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        w: Work,
        r: Option<ProviderRequest>,
        p: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        self.inner.turn_request(w, r, p).await
    }
}

#[tokio::test]
async fn frozen_selection_is_identical_in_durable_intent_request_and_adapter_even_if_default_changes_between_them()
 {
    let (provider, router, shared) = fixture(true);
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    send(&s, &r, "first").await;
    let rt = Runtime::start(
        s.clone(),
        Arc::new(Flip {
            inner: provider,
            first: AtomicBool::new(true),
        }),
        RuntimeConfig::default(),
    )
    .await
    .unwrap();
    requests(&shared, 1).await;
    assert_eq!(
        router.snapshot().effective_default.canonical_id(),
        "openai/other"
    );
    let ledger = s.invocations(&r, 0, 10).await.unwrap();
    assert_eq!(
        ledger[0].provider_turn.as_ref().unwrap().selection.model,
        "pro"
    );
    assert_eq!(ledger[0].state, InvocationState::Started);
    assert_eq!(shared.requests.lock().unwrap()[0].selection.model, "pro");
    send(&s, &r, "queued during inflight").await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        shared.requests.lock().unwrap().len(),
        1,
        "one serialized turn per agent"
    );
    shared.gate.add_permits(1);
    idle(&s, &r).await;
    requests(&shared, 2).await;
    assert_eq!(shared.requests.lock().unwrap()[1].selection.model, "other");
    let ledger = s.invocations(&r, 0, 10).await.unwrap();
    for (invocation, request) in ledger.iter().zip(shared.requests.lock().unwrap().iter()) {
        assert_eq!(
            invocation.provider_turn.as_ref().unwrap().selection,
            request.selection
        );
    }
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn worker_pins_reuse_advisor_escalation_constraints_and_explicit_user_choice_use_actual_pool()
{
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("routing.db");
    let (provider, router, shared) = fixture(false);
    let s = Store::open(&path).await.unwrap();
    let r = root(&s).await;
    let p = s
        .native_policy(
            &r,
            tools(),
            demi_core::tasks::TaskExecution {
                cwd: "/tmp/demi-fake-host".into(),
            },
        )
        .await
        .unwrap();
    push(
        &shared,
        json!({"name":"delegate_task","args":{"tasks":[{"name":"worker","prompt":"first"}]}}),
    );
    send(&s, &r, "delegate").await;
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        provider.clone(),
        RuntimeConfig::default(),
        p.clone(),
        Arc::new(Host),
    )
    .await
    .unwrap();
    p.activate();
    idle(&s, &r).await;
    let worker = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "worker")
        .unwrap()
        .id;
    idle(&s, &worker).await;
    let pin = s.task_record(&worker).await.unwrap().unwrap();
    assert_eq!(pin.model.selection.model, "pro");
    push(&shared, json!({"name":"task_models","args":{}}));
    send(&s, &r, "discover real eligible models").await;
    idle(&s, &r).await;
    let catalog = result(&s, &r).await;
    assert_eq!(catalog["models"].as_array().unwrap().len(), 3);
    assert_eq!(catalog["default"]["model"], "pro");
    assert_eq!(catalog["cheap"]["model"], "lite");
    assert!(
        catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["thinking_levels"].as_array().unwrap().is_empty())
    );
    router
        .set_session_override(ModelPreset::Default, "other")
        .unwrap();
    send(&s, &worker, "worker continuation").await;
    idle(&s, &worker).await;
    assert_eq!(
        s.task_record(&worker).await.unwrap().unwrap().model,
        pin.model
    );
    push(
        &shared,
        json!({"name":"delegate_task","args":{"tasks":[{"name":"reused","prompt":"again","worker_id":worker},{"name":"new","prompt":"new default"},{"name":"cheap","prompt":"cheap preset","model":{"cheap":true}}]}}),
    );
    send(&s, &r, "reuse and create").await;
    idle(&s, &r).await;
    let agents = s.agents().await.unwrap();
    for (name, model) in [("worker", "pro"), ("new", "other"), ("cheap", "lite")] {
        let agent = agents.iter().find(|a| a.name == name).unwrap();
        idle(&s, &agent.id).await;
        assert_eq!(
            s.task_record(&agent.id)
                .await
                .unwrap()
                .unwrap()
                .model
                .selection
                .model,
            model
        );
    }
    push(
        &shared,
        json!({"name":"consult_advisor","args":{"name":"advisor","prompt":"research","model":{"model":"pro","minimum_context_window":90000}}}),
    );
    send(&s, &r, "advisor escalation").await;
    idle(&s, &r).await;
    let advisor = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "advisor")
        .unwrap();
    idle(&s, &advisor.id).await;
    assert_eq!(
        s.task_record(&advisor.id)
            .await
            .unwrap()
            .unwrap()
            .model
            .selection
            .model,
        "pro"
    );
    for model in [
        json!({"model":"not-configured"}),
        json!({"thinking":"high"}),
        json!({"minimum_context_window":999999}),
    ] {
        push(
            &shared,
            json!({"name":"delegate_task","args":{"tasks":[{"name":"invalid","prompt":"no fallback","model":model}]}}),
        );
        send(&s, &r, "invalid constraint").await;
        idle(&s, &r).await;
        assert_eq!(result(&s, &r).await["error"], "model_unavailable");
        assert!(
            !s.agents()
                .await
                .unwrap()
                .iter()
                .any(|a| a.name == "invalid")
        );
    }
    let explicit = json!({"name":"delegate_task","args":{"tasks":[{"name":"explicit","prompt":"user model","model":{"model":"pro"}}]}});
    push(&shared, explicit.clone());
    send(&s, &r, "model cannot self escalate").await;
    idle(&s, &r).await;
    assert_eq!(
        result(&s, &r).await["error"],
        "explicit_model_requires_user_choice"
    );
    s.authorize_worker_model(
        &p,
        ProviderSelection {
            provider: "openai".into(),
            model: "pro".into(),
        },
    )
    .await
    .unwrap();
    push(&shared, explicit);
    send(&s, &r, "user authorized").await;
    idle(&s, &r).await;
    assert!(
        s.agents()
            .await
            .unwrap()
            .iter()
            .any(|a| a.name == "explicit")
    );
    let new_worker = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "new")
        .unwrap()
        .id;
    idle(&s, &new_worker).await;
    rt.shutdown().await.unwrap();
    let pin = s.task_record(&new_worker).await.unwrap().unwrap();
    drop(p);
    drop(s);
    let reopened = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            match Store::open(&path).await {
                Ok(s) => break s,
                Err(e) => {
                    assert!(e.chain().any(|c| matches!(
                        c.downcast_ref::<std::fs::TryLockError>(),
                        Some(std::fs::TryLockError::WouldBlock)
                    )));
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
        }
    })
    .await
    .unwrap();
    let (fresh, router, requests_reopened) = fixture(false);
    assert_eq!(
        router.snapshot().effective_default.canonical_id(),
        "openai/pro"
    );
    let policy = reopened
        .native_policy(
            &r,
            tools(),
            demi_core::tasks::TaskExecution {
                cwd: "/tmp/demi-fake-host".into(),
            },
        )
        .await
        .unwrap();
    let rt = Runtime::start_with_native_policy(
        reopened.clone(),
        fresh,
        RuntimeConfig::default(),
        policy.clone(),
        Arc::new(Host),
    )
    .await
    .unwrap();
    send(&reopened, &new_worker, "continued after reopen").await;
    send(&reopened, &advisor.id, "advisor after reopen").await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(requests_reopened.requests.lock().unwrap().is_empty());
    assert_eq!(
        reopened
            .task_record(&new_worker)
            .await
            .unwrap()
            .unwrap()
            .model,
        pin.model
    );
    policy.activate();
    idle(&reopened, &new_worker).await;
    idle(&reopened, &advisor.id).await;
    {
        let requests = requests_reopened.requests.lock().unwrap();
        assert_eq!(
            requests
                .iter()
                .find(|q| q.agent_id == new_worker)
                .unwrap()
                .selection
                .model,
            "other"
        );
        assert!(
            requests
                .iter()
                .find(|q| q.agent_id == advisor.id)
                .unwrap()
                .context
                .iter()
                .any(|m| m.text.contains("instruction, not enforced isolation"))
        );
    }
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn maximum_pool_alias_error_is_bounded_and_next_provider_context_and_catalog_pages_work() {
    let models = (0..256)
        .map(
            |n| json!({"model":format!("openai/{}{:03}", "m".repeat(125), n),"aliases":["shared"]}),
        )
        .collect::<Vec<_>>();
    let config = json!({"version":1,"default":models[0]["model"],"cheap":models[1]["model"],"models":models}).to_string();
    assert!(config.len() <= 65536);
    let (provider, _, shared) = fixture_config(false, &config);
    let original_error = provider
        .resolve_task_model(&TaskModelRequest {
            model: Some("shared".into()),
            ..Default::default()
        })
        .unwrap_err();
    let call_id = "\\".repeat(128);
    let original_wire = serde_json::to_vec(&ToolResult {
        call_id: call_id.clone(),
        text: json!({"error":"model_unavailable","detail":original_error}).to_string(),
    })
    .unwrap();
    assert!(
        original_wire.len() > MAX_ORDINARY_MESSAGE_BYTES,
        "counterfactual original alias error must exceed the protocol cap"
    );
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let p = s
        .native_policy(
            &r,
            tools(),
            demi_core::tasks::TaskExecution {
                cwd: "/tmp/demi-fake-host".into(),
            },
        )
        .await
        .unwrap();
    push(
        &shared,
        json!({"id":call_id,"name":"delegate_task","args":{"tasks":[{"name":"not-accepted","prompt":"work","model":{"model":"shared"}}]}}),
    );
    send(&s, &r, "ambiguous request").await;
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        provider,
        RuntimeConfig::default(),
        p.clone(),
        Arc::new(Host),
    )
    .await
    .unwrap();
    p.activate();
    idle(&s, &r).await;
    let value = result(&s, &r).await;
    assert_eq!(value["error"], "model_unavailable");
    let detail = value["detail"].as_str().unwrap();
    let prefix = detail.strip_suffix("\n[model error detail omitted; use task_models and follow next_offset for eligible identities]").unwrap();
    assert!(original_error.starts_with(prefix));
    assert!(prefix.len() < original_error.len());
    assert_eq!(s.agents().await.unwrap().len(), 1);
    assert_eq!(
        s.snapshot(&r)
            .await
            .unwrap()
            .messages
            .last()
            .unwrap()
            .content,
        "done"
    );
    {
        let requests = shared.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            2,
            "the bounded error must reach a real follow-up provider turn"
        );
        let next = requests.last().unwrap();
        assert!(valid_context(&next.context));
        assert!(next.context.iter().map(|m| m.text.len()).sum::<usize>() <= MAX_CONTEXT_BYTES);
        let wire = next
            .context
            .iter()
            .find(|m| m.role == ContextRole::ToolResult)
            .unwrap();
        assert!(wire.text.len() <= MAX_ORDINARY_MESSAGE_BYTES);
        let result: ToolResult = serde_json::from_str(&wire.text).unwrap();
        assert_eq!(result.call_id, call_id);
        assert_eq!(serde_json::from_str::<Value>(&result.text).unwrap(), value);
        assert_eq!(serde_json::to_vec(&result).unwrap().len(), wire.text.len());
    }
    // Omission does not strand the model: inspect all 256 eligible identities via
    // actual paged control replies and normal foreground continuations.
    let mut offset = 0;
    let mut seen = Vec::new();
    loop {
        // Explicit deterministic source compaction keeps this catalog fixture
        // independent of DMI-038. No last-16 history eviction is permitted.
        let snapshot = s.snapshot(&r).await.unwrap();
        let end = snapshot
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .unwrap()
            .id;
        let source = s.compaction_source(&r, end).await.unwrap();
        s.compact_context(
            &format!("models-summary-{offset}"),
            source.basis,
            "Prior model catalog fixture pages".into(),
            demi_core::context::SummaryMetadata {
                provenance: "fixture/manual".into(),
                model: None,
                usage: None,
            },
        )
        .await
        .unwrap();
        push(
            &shared,
            json!({"name":"task_models","args":{"offset":offset}}),
        );
        send(&s, &r, "eligible models page").await;
        idle(&s, &r).await;
        let page = result(&s, &r).await;
        assert_eq!(page["default"]["model"], format!("{}000", "m".repeat(125)));
        assert_eq!(page["cheap"]["model"], format!("{}001", "m".repeat(125)));
        seen.extend(
            page["models"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| m["selection"]["model"].as_str().unwrap().to_owned()),
        );
        {
            let requests = shared.requests.lock().unwrap();
            let next = requests.last().unwrap();
            assert!(valid_context(&next.context));
            let pair = next
                .context
                .iter()
                .rev()
                .find(|m| m.role == ContextRole::ToolResult)
                .unwrap();
            assert!(pair.text.len() <= MAX_ORDINARY_MESSAGE_BYTES);
            let bounded: ToolResult = serde_json::from_str(&pair.text).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&bounded.text).unwrap(), page);
        }
        match page["next_offset"].as_u64() {
            Some(next) => {
                assert!(next > offset);
                offset = next;
            }
            None => break,
        }
    }
    assert_eq!(seen.len(), 256);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 256);
    assert_eq!(s.snapshot(&r).await.unwrap().agent.state, AgentState::Idle);
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_override_validates_foreground_constraints_before_mutating_effective_presets() {
    let (provider, router, shared) = fixture(false);
    let mut adapters = HashMap::new();
    for model in ["pro", "lite", "other"] {
        let p: Arc<dyn Provider> = Arc::new(Adapter {
            model: model.into(),
            shared: shared.clone(),
        });
        adapters.insert(format!("openai/{model}"), p);
    }
    let constrained = RoutedProvider::new(
        router.clone(),
        adapters,
        ModelPreset::Default,
        TaskModelRequest {
            minimum_context_window: Some(90_000),
            ..Default::default()
        },
    )
    .unwrap();
    constrained
        .set_session_override(ModelPreset::Cheap, "other")
        .unwrap();
    assert!(
        constrained
            .set_session_override(ModelPreset::Default, "lite")
            .unwrap_err()
            .contains("context")
    );
    assert_eq!(
        router.snapshot().effective_default.canonical_id(),
        "openai/pro"
    );
    assert!(
        constrained
            .set_session_override(ModelPreset::Default, "not-configured")
            .is_err()
    );
    assert_eq!(
        constrained.foreground_model().unwrap().selection.model,
        "pro"
    );
    assert!(
        provider
            .resolve_task_model(&TaskModelRequest {
                thinking: Some("off".into()),
                ..Default::default()
            })
            .is_err(),
        "even off is unsupported, never silently dropped"
    );
    let router = ModelPoolConfig::from_json(br#"{"version":1,"models":[{"model":"openai/pro","context_window":100000},{"model":"openai/lite","context_window":96000},{"model":"openai/other","context_window":16000}],"default":"pro","cheap":"lite"}"#).unwrap().build_router(ProviderAvailability {openai:true,codex:false}).unwrap();
    let mut adapters = HashMap::new();
    for model in ["pro", "lite", "other"] {
        let adapter: Arc<dyn Provider> = Arc::new(Adapter {
            model: model.into(),
            shared: shared.clone(),
        });
        adapters.insert(format!("openai/{model}"), adapter);
    }
    let cheap_foreground = RoutedProvider::new(
        router.clone(),
        adapters,
        ModelPreset::Cheap,
        TaskModelRequest {
            minimum_context_window: Some(90000),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        cheap_foreground
            .set_session_override(ModelPreset::Cheap, "other")
            .is_err()
    );
    assert_eq!(
        router.snapshot().effective_cheap.canonical_id(),
        "openai/lite"
    );
}
