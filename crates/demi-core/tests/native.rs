use async_trait::async_trait;
use demi_core::{
    AgentState, Command, EffectClass, InvocationIntent, InvocationState, ProposedToolCall,
    Provider, ProviderFailure, ProviderProgress, ProviderResponse, ProviderSelection,
    ProviderUsage, Runtime, RuntimeConfig, Store, TurnOutcome, TurnResult, Work,
    native::{NativeToolError, NativeToolHost, NativeToolResult},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::broadcast,
    time::{sleep, timeout},
};

fn call(id: &str) -> ProposedToolCall {
    ProposedToolCall {
        id: id.into(),
        name: "read_file".into(),
        arguments_json: r#"{"path":"a.txt","max_bytes":1024}"#.into(),
    }
}
fn reply(text: &str, calls: Vec<ProposedToolCall>) -> ProviderResponse {
    ProviderResponse {
        text: text.into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: calls,
    }
}
type SeenDefinitions = Arc<Mutex<Vec<(String, Vec<String>)>>>;
struct MockProvider {
    seen: SeenDefinitions,
}
#[async_trait]
impl Provider for MockProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "mock".into(),
            model: "fixture".into(),
        })
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<demi_core::ProviderRequest>,
        _: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let request = request.unwrap();
        self.seen.lock().unwrap().push((
            work.agent.id.clone(),
            request.tools.iter().map(|t| t.name.clone()).collect(),
        ));
        let response = if work.messages.iter().any(|m| m.role == "tool_result") {
            reply("done", vec![])
        } else {
            reply("reading", vec![call(&format!("c:{}", work.agent.id))])
        };
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}
struct MockHost {
    seen: Arc<Mutex<Vec<String>>>,
    entered: Option<Arc<AtomicBool>>,
    release: Option<Arc<AtomicBool>>,
}
impl NativeToolHost for MockHost {
    fn execute(
        &self,
        scope: &str,
        _: &str,
        _: &ProposedToolCall,
        cancelled: &AtomicBool,
    ) -> NativeToolResult {
        self.seen.lock().unwrap().push(scope.into());
        if let Some(entered) = &self.entered {
            entered.store(true, Ordering::Release);
        }
        if let Some(release) = &self.release {
            while !release.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        if cancelled.load(Ordering::Acquire) {
            return NativeToolResult::Error(NativeToolError::Cancelled);
        }
        NativeToolResult::Output(r#"{"kind":"text","text":"untrusted"}"#.into())
    }
}
async fn state(store: &Store, id: &str, wanted: AgentState) {
    timeout(Duration::from_secs(3), async {
        loop {
            if store.snapshot(id).await.unwrap().agent.state == wanted {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 2,
        poll_interval: Duration::from_millis(5),
    }
}

#[tokio::test]
async fn grant_is_explicit_not_inherited_and_host_scope_is_not_model_data() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute("r", Command::CreateRoot { name: "r".into() })
        .await
        .unwrap()
        .agent_id;
    let child = store
        .execute(
            "c",
            Command::Spawn {
                parent_id: root.clone(),
                name: "c".into(),
                prompt: "go".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&root, Some("host-opaque-scope"))
        .await
        .unwrap();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let definitions = Arc::new(Mutex::new(Vec::new()));
    let runtime = Runtime::start_with_tools(
        store.clone(),
        Arc::new(MockProvider {
            seen: definitions.clone(),
        }),
        config(),
        Arc::new(MockHost {
            seen: seen.clone(),
            entered: None,
            release: None,
        }),
    )
    .await
    .unwrap();
    state(&store, &root, AgentState::Idle).await;
    state(&store, &child, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["host-opaque-scope"]);
    let definitions = definitions.lock().unwrap().clone();
    assert!(
        definitions
            .iter()
            .any(|(id, names)| id == &root && names.contains(&"read_file".into()))
    );
    assert!(
        definitions
            .iter()
            .any(|(id, names)| id == &child && !names.contains(&"read_file".into()))
    );
    let child_messages = store.snapshot(&child).await.unwrap().messages;
    assert!(
        child_messages
            .iter()
            .any(|m| m.role == "tool_result" && m.content.contains("denied"))
    );
    let root_messages = store.snapshot(&root).await.unwrap().messages;
    assert!(
        root_messages
            .iter()
            .any(|m| m.role == "tool_result" && m.content.contains("untrusted"))
    );
    assert!(
        store
            .invocations(&root, 0, 20)
            .await
            .unwrap()
            .iter()
            .any(|i| i.intent.class == EffectClass::ReadOnly
                && i.state == InvocationState::Succeeded)
    );
}

#[tokio::test]
async fn revocation_during_blocking_read_fences_data_and_restart_never_replays() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let store = Store::open(&path).await.unwrap();
    let root = store
        .execute("r", Command::CreateRoot { name: "r".into() })
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&root, Some("scope1"))
        .await
        .unwrap();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let runtime = Runtime::start_with_tools(
        store.clone(),
        Arc::new(MockProvider {
            seen: Arc::new(Mutex::new(Vec::new())),
        }),
        config(),
        Arc::new(MockHost {
            seen: seen.clone(),
            entered: Some(entered.clone()),
            release: Some(release.clone()),
        }),
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(3), async {
        while !entered.load(Ordering::Acquire) {
            sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    store.set_workspace_grant(&root, None).await.unwrap();
    release.store(true, Ordering::Release);
    state(&store, &root, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    let result = store
        .snapshot(&root)
        .await
        .unwrap()
        .messages
        .into_iter()
        .find(|m| m.role == "tool_result")
        .unwrap()
        .content;
    assert!(
        result.contains("denied") && !result.contains("untrusted"),
        "{result}"
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    drop(store);
    // Reopen after lock release; completed invocation is never automatically repeated.
    let reopened = timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(db) = Store::open(&path).await {
                break db;
            }
            sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    let idle = Runtime::start_with_tools(
        reopened.clone(),
        Arc::new(MockProvider {
            seen: Arc::new(Mutex::new(Vec::new())),
        }),
        config(),
        Arc::new(MockHost {
            seen: seen.clone(),
            entered: None,
            release: None,
        }),
    )
    .await
    .unwrap();
    sleep(Duration::from_millis(40)).await;
    idle.shutdown().await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn cancellation_fences_blocking_native_completion_without_publishing_data() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute("r", Command::CreateRoot { name: "r".into() })
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&root, Some("scope"))
        .await
        .unwrap();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let runtime = Runtime::start_with_tools(
        store.clone(),
        Arc::new(MockProvider {
            seen: Arc::new(Mutex::new(Vec::new())),
        }),
        config(),
        Arc::new(MockHost {
            seen: Arc::new(Mutex::new(Vec::new())),
            entered: Some(entered.clone()),
            release: Some(release.clone()),
        }),
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(3), async {
        while !entered.load(Ordering::Acquire) {
            sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    store
        .execute(
            "cancel",
            Command::Cancel {
                target_id: root.clone(),
            },
        )
        .await
        .unwrap();
    release.store(true, Ordering::Release);
    state(&store, &root, AgentState::Cancelled).await;
    runtime.shutdown().await.unwrap();
    assert!(
        !store
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.role == "tool_result")
    );
    assert_eq!(
        store
            .invocations(&root, 0, 10)
            .await
            .unwrap()
            .last()
            .unwrap()
            .state,
        InvocationState::Unknown
    );
}

struct PanicHost;
impl NativeToolHost for PanicHost {
    fn execute(&self, _: &str, _: &str, _: &ProposedToolCall, _: &AtomicBool) -> NativeToolResult {
        panic!("fixture host panic: must be isolated from supervisor")
    }
}

#[tokio::test]
async fn host_panic_is_a_paired_error_not_a_supervisor_failure() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute("r", Command::CreateRoot { name: "r".into() })
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&root, Some("scope"))
        .await
        .unwrap();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_tools(
        store.clone(),
        Arc::new(MockProvider {
            seen: Arc::new(Mutex::new(Vec::new())),
        }),
        config(),
        Arc::new(PanicHost),
    )
    .await
    .unwrap();
    state(&store, &root, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    assert!(
        store
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.role == "tool_result" && m.content.contains("unavailable"))
    );
}

#[tokio::test]
async fn start_without_tools_does_not_advertise_or_dispatch_even_if_granted() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute("r", Command::CreateRoot { name: "r".into() })
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&root, Some("scope"))
        .await
        .unwrap();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let runtime = Runtime::start(
        store.clone(),
        Arc::new(MockProvider { seen: seen.clone() }),
        config(),
    )
    .await
    .unwrap();
    state(&store, &root, AgentState::NeedsAttention).await;
    runtime.shutdown().await.unwrap();
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|(_, names): &(String, Vec<String>)| names.contains(&"read_file".into()))
    );
    assert!(
        store
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .all(|m| m.role != "tool_result")
    );
}

#[tokio::test]
async fn prepared_intent_is_single_winner_and_recovery_classifies_started_unknown() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute("r", Command::CreateRoot { name: "r".into() })
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&root, Some("scope"))
        .await
        .unwrap();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(&root).await.unwrap().unwrap();
    let id = format!("provider:{}", work.run_id);
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: id.clone(),
                run_id: work.run_id.clone(),
                agent_id: root.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "1".into(),
                target: "mock".into(),
                scope: root.clone(),
                policy: "test".into(),
                operation_fingerprint: work.run_id.clone(),
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "mock".into(),
                model: "fixture".into(),
            }),
        )
        .await
        .unwrap();
    assert!(store.start_invocation(&id).await.unwrap());
    let response = reply("reading", vec![call("call-1")]);
    assert!(
        store
            .finish_authorized_native_provider_invocation(
                &authority,
                &id,
                "reading",
                false,
                Some(response)
            )
            .await
            .unwrap()
    );
    let tool = store.pending_native(&work.run_id).await.unwrap().unwrap();
    let dispatch = store.start_native(&tool).await.unwrap().unwrap();
    assert!(store.start_native(&tool).await.unwrap().is_none());
    assert_eq!(dispatch.scope, "scope");
    store.recover().await.unwrap();
    assert_eq!(
        store
            .invocations(&root, 0, 10)
            .await
            .unwrap()
            .last()
            .unwrap()
            .state,
        InvocationState::Unknown
    );
    assert!(
        !store
            .finish_native(&dispatch, NativeToolResult::Output("{}".into()))
            .await
            .unwrap()
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
}

async fn propose_on(
    store: &Store,
    work: &Work,
    authority: &demi_core::RunAuthority,
    proposal: ProposedToolCall,
    native: bool,
    waiting: bool,
) {
    let id = format!("provider:{}", work.run_id);
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: id.clone(),
                run_id: work.run_id.clone(),
                agent_id: work.agent.id.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "1".into(),
                target: "mock".into(),
                scope: work.agent.root_id.clone(),
                policy: "test".into(),
                operation_fingerprint: work.run_id.clone(),
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "mock".into(),
                model: "fixture".into(),
            }),
        )
        .await
        .unwrap();
    assert!(store.start_invocation(&id).await.unwrap());
    let response = reply("proposal", vec![proposal]);
    if native {
        assert!(
            store
                .finish_authorized_native_provider_invocation(
                    authority,
                    &id,
                    "proposal",
                    waiting,
                    Some(response)
                )
                .await
                .unwrap()
        );
    } else {
        assert!(
            store
                .finish_authorized_provider_invocation(
                    authority,
                    &id,
                    "proposal",
                    waiting,
                    Some(response)
                )
                .await
                .unwrap()
        );
    }
}

#[tokio::test]
async fn child_notification_and_owner_input_wait_for_native_result_in_causal_order() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: root.clone(),
                name: "child".into(),
                prompt: "work".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&root, Some("scope"))
        .await
        .unwrap();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "read".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(&root).await.unwrap().unwrap();
    propose_on(&store, &work, &authority, call("read-1"), true, false).await;
    let id = store.pending_native(&work.run_id).await.unwrap().unwrap();
    let dispatch = store.start_native(&id).await.unwrap().unwrap();
    let child_work = store.claim(&child).await.unwrap().unwrap();
    store
        .finish(&child_work, "child finished", false)
        .await
        .unwrap();
    store
        .execute(
            "owner",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "owner followup".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .last()
            .unwrap()
            .role,
        "assistant_calls"
    );
    let mails = store.snapshot(&root).await.unwrap().mailbox;
    assert!(
        mails
            .iter()
            .any(|m| m.kind == "child_completed" && m.source_id.as_deref() == Some(&child))
    );
    assert!(
        store
            .finish_native(&dispatch, NativeToolResult::Output("{}".into()))
            .await
            .unwrap()
    );
    let messages = store.snapshot(&root).await.unwrap().messages;
    let roles: Vec<_> = messages.iter().map(|m| m.role.as_str()).collect();
    let pair = roles
        .iter()
        .position(|role| *role == "assistant_calls")
        .unwrap();
    assert_eq!(
        &roles[pair..pair + 4],
        &["assistant_calls", "tool_result", "user", "user"]
    );
    assert!(messages[pair + 2].content.contains("child finished"));
    assert_eq!(messages[pair + 3].content, "owner followup");
    let projected = demi_core::provider::project(
        &Work { messages, ..work },
        ProviderSelection {
            provider: "mock".into(),
            model: "fixture".into(),
        },
    );
    assert!(projected.is_ok(), "{projected:?}");
    let native = store
        .invocations(&root, 0, 10)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.intent.id == id)
        .unwrap();
    assert_eq!(native.native_call.unwrap().status, "output");
}

#[tokio::test]
async fn tool_ids_cannot_cross_native_control_boundary_in_either_direction() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&root, Some("scope"))
        .await
        .unwrap();
    store
        .execute(
            "send1",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "work".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(&root).await.unwrap().unwrap();
    propose_on(&store, &work, &authority, call("shared"), true, false).await;
    let id = store.pending_native(&work.run_id).await.unwrap().unwrap();
    let dispatch = store.start_native(&id).await.unwrap().unwrap();
    store
        .finish_native(&dispatch, NativeToolResult::Error(NativeToolError::Limit))
        .await
        .unwrap();
    let error = store
        .invocations(&root, 0, 10)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.intent.id == id)
        .unwrap()
        .native_call
        .unwrap();
    assert_eq!(
        (error.status.as_str(), error.error.as_deref()),
        ("error", Some("limit"))
    );
    let (work, authority) = store.claim_authorized(&root).await.unwrap().unwrap();
    propose_on(
        &store,
        &work,
        &authority,
        ProposedToolCall {
            id: "shared".into(),
            name: "spawn_agent".into(),
            arguments_json: r#"{"name":"unauthorized","prompt":"go"}"#.into(),
        },
        false,
        false,
    )
    .await;
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert_eq!(store.agents().await.unwrap().len(), 1);
    assert!(
        !store
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.content.contains("unauthorized"))
    );

    let other = store
        .execute(
            "other",
            Command::CreateRoot {
                name: "other".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&other, Some("scope"))
        .await
        .unwrap();
    store
        .execute(
            "send2",
            Command::Send {
                target_id: other.clone(),
                source_id: None,
                text: "work".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(&other).await.unwrap().unwrap();
    propose_on(
        &store,
        &work,
        &authority,
        ProposedToolCall {
            id: "shared".into(),
            name: "request_input".into(),
            arguments_json: r#"{"question":"answer?"}"#.into(),
        },
        false,
        false,
    )
    .await;
    store
        .execute(
            "answer",
            Command::Send {
                target_id: other.clone(),
                source_id: None,
                text: "yes".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(&other).await.unwrap().unwrap();
    propose_on(&store, &work, &authority, call("shared"), true, false).await;
    assert!(store.pending_native(&work.run_id).await.unwrap().is_none());
    assert_eq!(
        store.snapshot(&other).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
}

#[tokio::test]
async fn runtime_passes_durable_invocation_identity_not_provider_call_id() {
    struct IdHost(Arc<Mutex<Vec<(String, String)>>>);
    impl NativeToolHost for IdHost {
        fn execute(
            &self,
            _: &str,
            invocation_id: &str,
            call: &ProposedToolCall,
            _: &AtomicBool,
        ) -> NativeToolResult {
            self.0
                .lock()
                .unwrap()
                .push((invocation_id.into(), call.id.clone()));
            NativeToolResult::Output("{}".into())
        }
    }
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&root, Some("scope"))
        .await
        .unwrap();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let runtime = Runtime::start_with_tools(
        store.clone(),
        Arc::new(MockProvider {
            seen: Arc::new(Mutex::new(Vec::new())),
        }),
        config(),
        Arc::new(IdHost(seen.clone())),
    )
    .await
    .unwrap();
    state(&store, &root, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    let called = seen.lock().unwrap().clone();
    assert_eq!(called.len(), 1);
    let native = store
        .invocations(&root, 0, 10)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.intent.class == EffectClass::ReadOnly)
        .unwrap();
    assert_eq!(called[0].0, native.intent.id);
    assert_eq!(called[0].1, format!("c:{root}"));
    assert_ne!(called[0].0, called[0].1);
}

#[tokio::test]
async fn detached_workers_hold_capacity_across_restart_and_revoked_queued_read_never_enters_host() {
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let child = store
        .execute(
            "child",
            Command::Spawn {
                parent_id: root.clone(),
                name: "child".into(),
                prompt: "go".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    for id in [&root, &child] {
        store.set_workspace_grant(id, Some(id)).await.unwrap();
    }
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let release = Arc::new(AtomicBool::new(false));
    let host = Arc::new(MockHost {
        seen: seen.clone(),
        entered: None,
        release: Some(release.clone()),
    });
    let cfg = RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(5),
    };
    let provider = Arc::new(MockProvider {
        seen: Arc::new(Mutex::new(Vec::new())),
    });
    let runtime =
        Runtime::start_with_tools(store.clone(), provider.clone(), cfg.clone(), host.clone())
            .await
            .unwrap();
    timeout(Duration::from_secs(3), async {
        while seen.lock().unwrap().len() != 2 {
            sleep(Duration::from_millis(5)).await
        }
    })
    .await
    .unwrap();
    timeout(Duration::from_secs(3), runtime.shutdown())
        .await
        .unwrap()
        .unwrap();
    let newcomer = store
        .execute("new", Command::CreateRoot { name: "new".into() })
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&newcomer, Some("newcomer-scope"))
        .await
        .unwrap();
    store
        .execute(
            "new-send",
            Command::Send {
                target_id: newcomer.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    let runtime =
        Runtime::start_with_tools(store.clone(), provider.clone(), cfg.clone(), host.clone())
            .await
            .unwrap();
    timeout(Duration::from_secs(3), async {
        loop {
            if store
                .pending_native(
                    &store
                        .invocations(&newcomer, 0, 10)
                        .await
                        .unwrap()
                        .first()
                        .map(|i| i.intent.run_id.clone())
                        .unwrap_or_default(),
                )
                .await
                .unwrap()
                .is_some()
            {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
    store.set_workspace_grant(&newcomer, None).await.unwrap();
    release.store(true, Ordering::Release);
    state(&store, &newcomer, AgentState::Idle).await;
    assert_eq!(
        seen.lock().unwrap().len(),
        2,
        "revoked queued read entered the host"
    );
    runtime.shutdown().await.unwrap();
    assert!(
        Runtime::start_with_tools(store.clone(), provider, config(), host)
            .await
            .is_err(),
        "changed capacity may bypass old permits"
    );
}

#[tokio::test]
async fn malformed_waiting_native_proposal_is_isolated_to_one_agent() {
    struct Malformed;
    #[async_trait]
    impl Provider for Malformed {
        fn selection(&self) -> Option<ProviderSelection> {
            Some(ProviderSelection {
                provider: "mock".into(),
                model: "fixture".into(),
            })
        }
        async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
            unreachable!()
        }
        async fn turn_request(
            &self,
            work: Work,
            _: Option<demi_core::ProviderRequest>,
            _: broadcast::Sender<ProviderProgress>,
        ) -> Result<TurnResult, ProviderFailure> {
            if work.agent.name == "bad" {
                Ok(TurnResult {
                    outcome: TurnOutcome::RequestInput("proposal".into()),
                    response: Some(reply("proposal", vec![call("bad-id")])),
                })
            } else {
                Ok(TurnResult {
                    outcome: TurnOutcome::Reply("ok".into()),
                    response: Some(reply("ok", vec![])),
                })
            }
        }
    }
    let store = Store::memory().await.unwrap();
    let bad = store
        .execute("bad", Command::CreateRoot { name: "bad".into() })
        .await
        .unwrap()
        .agent_id;
    let good = store
        .execute(
            "good",
            Command::CreateRoot {
                name: "good".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    for (key, id) in [("bad-send", &bad), ("good-send", &good)] {
        store
            .execute(
                key,
                Command::Send {
                    target_id: id.clone(),
                    source_id: None,
                    text: "go".into(),
                },
            )
            .await
            .unwrap();
    }
    let runtime = Runtime::start_with_tools(
        store.clone(),
        Arc::new(Malformed),
        config(),
        Arc::new(PanicHost),
    )
    .await
    .unwrap();
    state(&store, &bad, AgentState::NeedsAttention).await;
    state(&store, &good, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    assert!(
        store
            .snapshot(&bad)
            .await
            .unwrap()
            .messages
            .iter()
            .all(|m| m.role != "assistant_calls")
    );
}
