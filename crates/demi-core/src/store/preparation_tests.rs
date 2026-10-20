//! Fault injection for retained directory preparation; fake paths never do OS I/O.
use super::*;
use crate::{
    Command, InvocationState,
    native::*,
    native_policy::*,
    provider::*,
    runtime::*,
    tasks::{TaskExecution, WorkerLimits},
};
use async_trait::async_trait;
use serde_json::json;
use std::sync::Mutex;
use tokio::sync::broadcast;
use tokio::{
    sync::{Notify, Semaphore},
    time::{sleep, timeout},
};

struct Host {
    preparing: Notify,
    preparation_release: Semaphore,
    executing: Notify,
    execution_release: Semaphore,
    stop: Mutex<Option<NativeStop>>,
}
impl Host {
    fn new() -> Self {
        Self {
            preparing: Notify::new(),
            preparation_release: Semaphore::new(0),
            executing: Notify::new(),
            execution_release: Semaphore::new(0),
            stop: Mutex::new(None),
        }
    }
    async fn stopped(&self) {
        timeout(Duration::from_secs(5), async {
            while !self
                .stop
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(NativeStop::is_requested)
            {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
    }
}
#[async_trait]
impl NativeTaskHost for Host {
    async fn prepare_execution(
        &self,
        _: Option<&str>,
        inherited: &TaskExecution,
    ) -> std::result::Result<TaskExecution, NativeToolError> {
        self.preparing.notify_one();
        self.preparation_release.acquire().await.unwrap().forget();
        Ok(inherited.clone())
    }
    async fn execute(
        &self,
        _: &Store,
        _: &NativeToolDispatch,
        stop: NativeStop,
    ) -> Result<NativeToolResult> {
        *self.stop.lock().unwrap() = Some(stop);
        self.executing.notify_one();
        self.execution_release.acquire().await.unwrap().forget();
        Ok(NativeToolResult::Output(
            json!({"observed": true}).to_string(),
        ))
    }
}
struct FixtureProvider;
#[async_trait]
impl Provider for FixtureProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "fixed".into(),
        })
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        work: Work,
        _: Option<ProviderRequest>,
        _: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        let (name, args) = if work.agent.parent_id.is_none() {
            ("shell", json!({"command":"fixture never executes"}))
        } else {
            (
                "delegate_task",
                json!({"tasks":[{"name":"must-not-start","prompt":"nested","working_directory":"blocked"}]}),
            )
        };
        let response = ProviderResponse {
            text: "fixture".into(),
            response_id: None,
            usage: crate::ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![crate::ProposedToolCall {
                id: format!("call-{}", work.run_id),
                name: name.into(),
                arguments_json: args.to_string(),
            }],
        };
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}

async fn setup() -> (Store, String, String, Arc<Host>, Runtime) {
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
        .execute(
            "input",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "go".into(),
            },
        )
        .await
        .unwrap();
    let child = spawn(&store, &root, "preparer").await;
    let policy = store
        .native_policy(
            &root,
            vec![NativeTool {
                definition: ToolDefinition {
                    name: "shell".into(),
                    description: "fixture".into(),
                    parameters_json: r#"{"type":"object"}"#.into(),
                },
                access: NativeAccess::Work,
            }],
            TaskExecution {
                cwd: "/fixture/assigned".into(),
            },
        )
        .await
        .unwrap();
    policy.set_direct_work(true);
    store
        .configure_worker_limits(
            &policy,
            WorkerLimits {
                concurrent: 1,
                fanout: 1,
            },
        )
        .await
        .unwrap();
    let host = Arc::new(Host::new());
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        Arc::new(FixtureProvider),
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(2),
        },
        policy.clone(),
        host.clone(),
    )
    .await
    .unwrap();
    policy.activate();
    timeout(Duration::from_secs(5), host.preparing.notified())
        .await
        .unwrap();
    timeout(Duration::from_secs(5), host.executing.notified())
        .await
        .unwrap();
    (store, root, child, host, runtime)
}
async fn spawn(s: &Store, root: &str, name: &str) -> String {
    s.execute(
        name,
        Command::Spawn {
            parent_id: root.into(),
            name: name.into(),
            prompt: "fixture".into(),
        },
    )
    .await
    .unwrap()
    .agent_id
}
async fn no_publication(s: &Store, id: &str) {
    assert!(
        !s.snapshot(id)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| matches!(m.role.as_str(), "assistant_calls" | "tool_result"))
    );
    assert!(
        !s.agents()
            .await
            .unwrap()
            .iter()
            .any(|a| a.name == "must-not-start")
    );
}

#[tokio::test]
async fn preparation_shutdown_fence_failure_never_accepts_and_releases_only_after_join() {
    for reject_all in [false, true] {
        let (s, root, child, host, runtime) = setup().await;
        let next = spawn(&s, &root, "next").await;
        s.db.call_raw(move |db| {
            db.execute_batch(if reject_all {
            "CREATE TRIGGER reject_fence BEFORE UPDATE ON agents WHEN NEW.state='needs_attention'
             BEGIN SELECT RAISE(ABORT,'injected preparation fence failure'); END;"
        } else {
            "CREATE TRIGGER reject_fence BEFORE INSERT ON events WHEN NEW.kind='interrupted'
             AND json_extract(NEW.payload,'$.reason')='runtime shutdown interrupted provider turn'
             BEGIN SELECT RAISE(ABORT,'injected preparation fence failure'); END;"
        })
        })
        .await
        .unwrap()
        .unwrap();
        let shutdown = tokio::spawn(runtime.shutdown());
        // An independent native stage exposes the supervisor's cooperative stop
        // acknowledgement even when EVERY durable run fence is rejected.
        host.stopped().await;
        let pending = !shutdown.is_finished();
        let held = s.claim(&next).await.unwrap().is_none();
        host.execution_release.add_permits(1);
        host.preparation_release.add_permits(1);
        let error = timeout(Duration::from_secs(5), shutdown)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(pending && held);
        assert!(format!("{error:#}").contains("injected preparation fence failure"));
        no_publication(&s, &child).await;
        s.db.call_raw(|db| db.execute_batch("DROP TRIGGER reject_fence"))
            .await
            .unwrap()
            .unwrap();
        s.recover().await.unwrap();
        assert!(
            s.claim(&next).await.unwrap().is_some(),
            "joined preparation leaked its hold"
        );
    }
}

#[tokio::test]
async fn preparation_result_failure_releases_joined_hold_while_other_stage_is_still_draining() {
    let (s, root, child, host, runtime) = setup().await;
    let next = spawn(&s, &root, "next").await;
    s.db.call_raw(|db| {
        db.execute_batch(
            "CREATE TRIGGER reject_result BEFORE INSERT ON messages WHEN NEW.role='tool_result'
         BEGIN SELECT RAISE(ABORT,'injected preparation result failure'); END;",
        )
    })
    .await
    .unwrap()
    .unwrap();
    host.preparation_release.add_permits(1);
    host.stopped().await; // Result failure caused supervisor cleanup, not a manual stop.
    let shutdown = tokio::spawn(runtime.shutdown());
    let released = s.claim(&next).await.unwrap().is_some();
    let pending = !shutdown.is_finished();
    host.execution_release.add_permits(1);
    let error = timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(
        released,
        "failed result recording leaked a joined preparation hold"
    );
    assert!(pending, "unjoined independent native stage was discarded");
    assert!(format!("{error:#}").contains("injected preparation result failure"));
    assert_eq!(
        s.snapshot(&child).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    no_publication(&s, &child).await;
}

#[tokio::test]
async fn preparation_acceptance_rechecks_exact_task_attempt_even_without_generation_change() {
    let (s, _, child, host, runtime) = setup().await;
    let id = child.clone();
    // Fault-only impossible partial transition: same generation/run, different
    // attempt. Acceptance must use the NativeRun's exact durable context too.
    s.db.call_raw(move |db| {
        db.execute(
            "UPDATE agents SET task_attempt=task_attempt+1 WHERE id=?1",
            [id],
        )
    })
    .await
    .unwrap()
    .unwrap();
    host.preparation_release.add_permits(1);
    timeout(Duration::from_secs(5), async {
        loop {
            let held = s.db.call_raw(|db| db.query_row("SELECT EXISTS(SELECT 1 FROM temp.effect_worker_holds h JOIN agents a ON a.id=h.agent_id WHERE a.parent_id IS NOT NULL)", [], |r| r.get::<_, bool>(0))).await.unwrap().unwrap();
            if !held { break; }
            sleep(Duration::from_millis(1)).await;
        }
    }).await.unwrap();
    no_publication(&s, &child).await;
    let shutdown = tokio::spawn(runtime.shutdown());
    host.stopped().await;
    host.execution_release.add_permits(1);
    timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn preparation_recovery_retry_retains_old_attempt_until_join_without_overlap() {
    let (s, _, child, host, runtime) = setup().await;
    // Spare global capacity must not let Store admission overlap two attempts
    // of this same agent while its old preparation stage is unjoined.
    s.db.call_raw(|db| db.execute("UPDATE temp.session_worker_limits SET concurrent=4", []))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.recover().await.unwrap(), 2);
    s.execute(
        "retry",
        Command::Retry {
            target_id: child.clone(),
        },
    )
    .await
    .unwrap();
    host.stopped().await; // The supervisor has reconciled the old run's fence.
    assert_eq!(s.invocations(&child, 0, 100).await.unwrap().len(), 1);
    assert!(
        s.claim(&child).await.unwrap().is_none(),
        "new attempt overlapped old preparation"
    );
    host.preparation_release.add_permits(1);
    timeout(Duration::from_secs(5), host.preparing.notified())
        .await
        .unwrap();
    let turns = s.invocations(&child, 0, 100).await.unwrap();
    assert_eq!(turns.len(), 2);
    assert_ne!(turns[0].intent.run_id, turns[1].intent.run_id);
    assert_eq!(turns[0].state, InvocationState::Unknown);
    no_publication(&s, &child).await;
    let shutdown = tokio::spawn(runtime.shutdown());
    timeout(Duration::from_secs(5), async {
        while s.snapshot(&child).await.unwrap().agent.state != AgentState::NeedsAttention {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap();
    host.preparation_release.add_permits(1);
    host.execution_release.add_permits(1);
    timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    no_publication(&s, &child).await;
}
