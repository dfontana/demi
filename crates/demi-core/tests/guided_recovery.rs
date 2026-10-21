use async_trait::async_trait;
use demi_core::{native::NativeToolResult, native_policy::*, recovery::RecoveryChoice, *};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;
struct Probe {
    root: String,
    requests: Mutex<Vec<(Work, ProviderRequest)>>,
}
#[async_trait]
impl Provider for Probe {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "pinned".into(),
        })
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        w: Work,
        r: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let r = r.unwrap();
        assert!(valid_context(&r.context));
        let old = w.agent.id == self.root;
        self.requests.lock().unwrap().push((w, r));
        let response = ProviderResponse {
            text: if old {
                "proposing uncertain effect"
            } else {
                "investigation/fresh retry reported; old uncertainty remains"
            }
            .into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: Some(10),
                output_tokens: Some(10),
                total_tokens: Some(20),
            },
            tool_calls: if old {
                vec![ProposedToolCall {
                    id: "old-effect".into(),
                    name: "effect".into(),
                    arguments_json: r#"{"exact_operation":"fixture mutation"}"#.into(),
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
struct Host {
    entered: Semaphore,
    release: Semaphore,
    calls: AtomicUsize,
}
#[async_trait]
impl NativeTaskHost for Host {
    async fn execute(
        &self,
        _: &Store,
        _: &NativeToolDispatch,
        _: NativeStop,
    ) -> anyhow::Result<NativeToolResult> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.add_permits(1);
        self.release.acquire().await.unwrap().forget();
        anyhow::bail!("possible effect, failed observation")
    }
}
fn tools() -> Vec<NativeTool> {
    vec![NativeTool {
        access: NativeAccess::Work,
        definition: ToolDefinition {
            name: "effect".into(),
            description: "fake effect".into(),
            parameters_json: r#"{"type":"object"}"#.into(),
        },
    }]
}
async fn wait(store: &Store, id: &str, state: AgentState) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if store.snapshot(id).await.unwrap().agent.state == state {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
async fn exercise(choice: RecoveryChoice) {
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
    let client = store.local_client();
    let policy = store
        .native_policy(
            &root,
            tools(),
            tasks::TaskExecution {
                cwd: "/fake/cwd".into(),
            },
        )
        .await
        .unwrap();
    policy.set_direct_work(true);
    let probe = Arc::new(Probe {
        root: root.clone(),
        requests: Mutex::new(vec![]),
    });
    let host = Arc::new(Host {
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        probe.clone(),
        RuntimeConfig::default(),
        policy.clone(),
        host.clone(),
    )
    .await
    .unwrap();
    let token = client.conversation(&root).await.unwrap().token;
    client
        .submit_branch_input(
            "send",
            token.clone(),
            conversation::BranchInput::Send {
                target_id: root.clone(),
                text: "original bounded goal".into(),
            },
        )
        .await
        .unwrap();
    policy.activate();
    tokio::time::timeout(Duration::from_secs(5), host.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let live = client.recovery_view(&root).await.unwrap();
    let operation = live
        .operations
        .iter()
        .find(|o| o.invocation.intent.class == EffectClass::Unsafe)
        .unwrap()
        .invocation
        .intent
        .id
        .clone();
    assert!(
        client
            .recover_operation(
                "too-early",
                token.clone(),
                &root,
                &operation,
                RecoveryChoice::Retry
            )
            .await
            .is_err()
    );
    host.release.add_permits(1);
    wait(&store, &root, AgentState::NeedsAttention).await;
    let before = store.invocations(&root, 0, 100).await.unwrap();
    let original = store.snapshot(&root).await.unwrap().messages;
    let view = client.recovery_view(&root).await.unwrap();
    assert!(view.warning.contains("billing"));
    assert!(
        view.operations
            .iter()
            .any(|o| o.invocation.state == InvocationState::Unknown)
    );
    let receipt = client
        .recover_operation("choice", token.clone(), &root, &operation, choice)
        .await
        .unwrap();
    assert_eq!(
        client
            .recover_operation("choice", token.clone(), &root, &operation, choice)
            .await
            .unwrap()
            .event_id,
        receipt.event_id
    );
    if choice == RecoveryChoice::Stop {
        assert_eq!(receipt.agent_id, root);
        wait(&store, &root, AgentState::Cancelled).await;
        assert_eq!(probe.requests.lock().unwrap().len(), 1);
    } else {
        assert_ne!(receipt.agent_id, root);
        wait(&store, &receipt.agent_id, AgentState::Idle).await;
        let record = store.task_record(&receipt.agent_id).await.unwrap().unwrap();
        assert_eq!(record.task_epoch, 1);
        assert_eq!(record.task_attempt, 1);
        assert_eq!(record.model.selection, probe.selection().unwrap());
        assert_eq!(record.execution.cwd, std::path::PathBuf::from("/fake/cwd"));
        assert_eq!(record.origin.agent_id, root);
        {
            let requests = probe.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            let fresh = &requests[1];
            assert_ne!(fresh.0.run_id, requests[0].0.run_id);
            assert!(fresh.1.context.iter().all(
                |m| m.role != ContextRole::AssistantCalls && m.role != ContextRole::ToolResult
            ));
            let text = fresh
                .1
                .context
                .iter()
                .map(|m| m.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                text.contains("fixture mutation")
                    && text.contains("original bounded goal")
                    && text.contains("source_sha256")
                    && text.contains("unknown")
            );
        }
        assert!(
            store
                .events(0, 1000)
                .await
                .unwrap()
                .iter()
                .any(|e| e.kind == "recovery_linked_attempt"
                    && e.payload["source_invocation"] == operation)
        );
    }
    assert_eq!(host.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        serde_json::to_value(store.invocations(&root, 0, 100).await.unwrap()).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&store.snapshot(&root).await.unwrap().messages[..original.len()])
            .unwrap(),
        serde_json::to_value(original).unwrap()
    );
    let mut stale = token;
    stale.activation_epoch += 1;
    assert!(
        client
            .recover_operation(
                "stale",
                stale,
                &root,
                &operation,
                RecoveryChoice::Investigate
            )
            .await
            .is_err()
    );
    runtime.shutdown().await.unwrap();
}
#[tokio::test]
async fn pre_intent_stop_is_generation_fenced_and_idempotent_without_stopping_fresh_work() {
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
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "goal".into(),
            },
        )
        .await
        .unwrap();
    let work = store.claim(&root).await.unwrap().unwrap();
    store
        .interrupt(&work, "pre-intent interruption")
        .await
        .unwrap();
    let client = store.local_client();
    let token = client.conversation(&root).await.unwrap().token;
    let generation = store.snapshot(&root).await.unwrap().agent.generation;
    assert!(
        client
            .stop_recovery_task("stale", token.clone(), &root, generation - 1)
            .await
            .is_err()
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    let receipt = client
        .stop_recovery_task("stop", token.clone(), &root, generation)
        .await
        .unwrap();
    assert_eq!(
        client
            .stop_recovery_task("stop", token.clone(), &root, generation)
            .await
            .unwrap()
            .event_id,
        receipt.event_id
    );
    client
        .submit_branch_input(
            "fresh",
            token.clone(),
            demi_core::conversation::BranchInput::Send {
                target_id: root.clone(),
                text: "fresh task".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        client
            .stop_recovery_task("stop", token.clone(), &root, generation)
            .await
            .unwrap()
            .event_id,
        receipt.event_id
    );
    assert!(
        client
            .stop_recovery_task("stale-fresh", token, &root, generation)
            .await
            .is_err()
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert!(store.invocations(&root, 0, 100).await.unwrap().is_empty());
}
#[tokio::test]
async fn explicit_retry_is_fresh_linked_work_and_preserves_old_unknown() {
    exercise(RecoveryChoice::Retry).await
}
#[tokio::test]
async fn agent_investigation_receives_provenance_without_replaying_old_effect() {
    exercise(RecoveryChoice::Investigate).await
}
#[tokio::test]
async fn stop_preserves_old_unknown_without_claiming_rollback() {
    exercise(RecoveryChoice::Stop).await
}
