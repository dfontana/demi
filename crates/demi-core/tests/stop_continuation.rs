//! Stop fences a task, not the lifetime of its foreground conversation.
use async_trait::async_trait;
use demi_core::{
    conversation::{ActivationMode, BranchInput},
    native::NativeToolResult,
    native_policy::{NativeAccess, NativeStop, NativeTaskHost, NativeTool, NativeToolDispatch},
    *,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::Semaphore;

fn reply() -> ProviderResponse {
    ProviderResponse {
        text: "fresh answer".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![],
    }
}
#[derive(Clone, Copy, PartialEq)]
enum StopAt {
    Idle,
    Provider,
    Native,
    Interrupted,
    NativeFailure,
    Shutdown,
    Recovery,
    InputWait,
    Preparation,
}
impl StopAt {
    fn native(self) -> bool {
        matches!(
            self,
            Self::Native
                | Self::Interrupted
                | Self::NativeFailure
                | Self::Shutdown
                | Self::Recovery
        )
    }
    fn error_first(self) -> bool {
        matches!(
            self,
            Self::Interrupted | Self::NativeFailure | Self::Shutdown | Self::Recovery
        )
    }
    fn reopen(self) -> bool {
        matches!(self, Self::Shutdown | Self::Recovery)
    }
}
struct Probe {
    requests: Mutex<Vec<(Work, ProviderRequest)>>,
    entered: Semaphore,
    release: Semaphore,
    stop_at: StopAt,
}
#[async_trait]
impl Provider for Probe {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "continuation".into(),
        })
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let request = request.unwrap();
        assert!(valid_context(&request.context));
        let first = {
            let mut requests = self.requests.lock().unwrap();
            requests.push((work, request));
            requests.len() == 1
        };
        let mut response = reply();
        if first {
            if self.stop_at == StopAt::Provider {
                self.entered.add_permits(1);
                self.release.acquire().await.unwrap().forget();
            }
            let proposal = match self.stop_at {
                stop_at if stop_at.native() => {
                    Some(("effect", r#"{"operation":"old unsafe operation"}"#))
                }
                StopAt::InputWait => Some((
                    "request_input",
                    r#"{"question":"old question must not consume fresh input"}"#,
                )),
                StopAt::Preparation => Some((
                    "delegate_task",
                    r#"{"tasks":[{"name":"old-assignment-must-not-exist","prompt":"old assignment"}]}"#,
                )),
                _ => None,
            };
            if let Some((name, args)) = proposal {
                response.tool_calls.push(ProposedToolCall {
                    id: "uncertain-original-call".into(),
                    name: name.into(),
                    arguments_json: args.into(),
                });
            }
        }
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
    fenced: AtomicBool,
    preparing: bool,
    fail: bool,
}
#[async_trait]
impl NativeTaskHost for Host {
    async fn prepare_execution(
        &self,
        _: Option<&str>,
        inherited: &tasks::TaskExecution,
    ) -> Result<tasks::TaskExecution, native::NativeToolError> {
        if self.preparing {
            self.entered.add_permits(1);
            self.release.acquire().await.unwrap().forget();
        }
        Ok(inherited.clone())
    }
    async fn execute(
        &self,
        store: &Store,
        dispatch: &NativeToolDispatch,
        _: NativeStop,
    ) -> anyhow::Result<NativeToolResult> {
        assert!(store.native_tool_live(dispatch).await?);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.add_permits(1);
        self.release.acquire().await.unwrap().forget();
        self.fenced
            .store(!store.native_tool_live(dispatch).await?, Ordering::SeqCst);
        if self.fail {
            anyhow::bail!("fixture host failed after possible dispatch");
        }
        // A real late observation, deliberately NOT published as a successful tool pair.
        Ok(NativeToolResult::Output(serde_json::json!({"observed":"old effect may have happened","detail":"é".repeat(7000)}).to_string()))
    }
}
async fn permit(sem: &Semaphore) {
    tokio::time::timeout(Duration::from_secs(5), sem.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
}
async fn wait_state(store: &Store, agent: &str, expected: AgentState) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state = store.snapshot(agent).await.unwrap().agent.state;
            if state == expected {
                break;
            }
            assert_ne!(state, AgentState::NeedsAttention, "unexpected interruption");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
async fn wait_branch(client: &client::Client, root: &str, target: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let view = client.conversation(root).await.unwrap();
            if view.token.branch_id == target {
                assert!(view.paused);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
async fn completed_pair_with_selected_summary(
    store: &Store,
    root: &str,
    policy: &native_policy::NativePolicy,
) {
    let source_end = store.snapshot(root).await.unwrap().messages[1].id;
    store
        .compact_context(
            "original-summary",
            store
                .compaction_source(root, source_end)
                .await
                .unwrap()
                .basis,
            "Nonverbatim: original user received original answer".into(),
            context::SummaryMetadata {
                provenance: "fixture".into(),
                model: None,
                usage: None,
            },
        )
        .await
        .unwrap();
    store
        .execute(
            "prior-pair",
            Command::Send {
                target_id: root.into(),
                source_id: None,
                text: "completed prior operation".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(root).await.unwrap().unwrap();
    let run = store.bind_native_run(policy, &authority).await.unwrap();
    let id = format!("provider:{}", work.run_id);
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: id.clone(),
                run_id: work.run_id.clone(),
                agent_id: root.into(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "fixture".into(),
                target: "fixture".into(),
                scope: root.into(),
                policy: "fixture".into(),
                operation_fingerprint: work.run_id,
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "fixture".into(),
                model: "continuation".into(),
            }),
        )
        .await
        .unwrap();
    store.start_invocation(&id).await.unwrap();
    let mut response = reply();
    response.tool_calls.push(ProposedToolCall {
        id: "completed-prior-call".into(),
        name: "effect".into(),
        arguments_json: "{}".into(),
    });
    store
        .finish_native_task_provider(&run, &id, response)
        .await
        .unwrap();
    let dispatch = store.start_native_tool(&run).await.unwrap().unwrap();
    store
        .finish_native_tool(&dispatch, Some(NativeToolResult::Output("{}".into())))
        .await
        .unwrap();
    let followup = store.claim(root).await.unwrap().unwrap();
    store
        .finish(&followup, "prior pair handled", false)
        .await
        .unwrap();
}

async fn fixture_policy(store: &Store, root: &str) -> native_policy::NativePolicy {
    let policy = store
        .native_policy(
            root,
            vec![NativeTool {
                definition: ToolDefinition {
                    name: "effect".into(),
                    description: "fake unsafe effect".into(),
                    parameters_json: r#"{"type":"object"}"#.into(),
                },
                access: NativeAccess::Work,
            }],
            tasks::TaskExecution {
                cwd: "/fake/owned/cwd".into(),
            },
        )
        .await
        .unwrap();
    policy.set_direct_work(true);
    policy
}
async fn reopen(path: &std::path::Path) -> Store {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Ok(store) => break store,
                Err(error) if error.to_string().contains("already open") => {
                    tokio::time::sleep(Duration::from_millis(5)).await
                }
                Err(error) => panic!("{error:#}"),
            }
        }
    })
    .await
    .unwrap()
}
#[derive(Debug, PartialEq, Eq)]
struct TaskEvidence {
    terminal: String,
    sources: String,
    ledger: String,
    native: String,
    context: String,
    summary: String,
}
async fn task_evidence(path: &std::path::Path, run: &str) -> TaskEvidence {
    let db = tokio_rusqlite::Connection::open(path).await.unwrap();
    let run = run.to_owned();
    let evidence = db.call(move |db| -> tokio_rusqlite::rusqlite::Result<_> {
        Ok(TaskEvidence {
            terminal: db.query_row("SELECT json_array(t.agent_id,t.task_epoch,t.task_attempt,t.run_id,t.generation,t.status,t.text) FROM task_results t JOIN runs r ON r.agent_id=t.agent_id AND r.task_epoch=t.task_epoch AND r.task_attempt=t.task_attempt WHERE r.id=?1", [&run], |r| r.get(0))?,
            sources: db.query_row("SELECT json_group_array(json_array(m.id,m.agent_id,m.role,m.content,o.branch_id,o.agent_id,o.task_epoch,o.task_attempt,o.generation,o.run_id)) FROM messages m JOIN message_origins o ON o.message_id=m.id WHERE o.run_id=?1 ORDER BY m.id", [&run], |r| r.get(0))?,
            ledger: db.query_row("SELECT json_group_array(json_array(id,run_id,seq,intent,state,evidence)) FROM invocations WHERE run_id=?1 ORDER BY seq", [&run], |r| r.get(0))?,
            native: db.query_row("SELECT json_group_array(json_array(n.invocation_id,n.agent_id,n.call_id,n.name,n.arguments,n.grant_epoch,n.result,n.recovery_evidence)) FROM native_calls n JOIN invocations i ON i.id=n.invocation_id WHERE i.run_id=?1 ORDER BY i.seq", [&run], |r| r.get(0))?,
            context: db.query_row("SELECT context FROM native_run_contexts WHERE run_id=?1", [&run], |r| r.get(0))?,
            summary: db.query_row("SELECT s.record FROM context_summaries s JOIN runs r ON r.agent_id=s.agent_id WHERE r.id=?1", [&run], |r| r.get(0))?,
        })
    }).await.unwrap();
    db.close().await.unwrap();
    evidence
}

async fn continuation(stop_at: StopAt) {
    let native = stop_at.native();
    let preparing = stop_at == StopAt::Preparation;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("continuation.db");
    let mut store = Store::open(&path).await.unwrap();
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
    store
        .execute(
            "seed",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "original user".into(),
            },
        )
        .await
        .unwrap();
    let seed = store.claim(&root).await.unwrap().unwrap();
    store.finish(&seed, "original answer", false).await.unwrap();
    let mut client = store.local_client();
    let view = client.conversation(&root).await.unwrap();
    let source = store.snapshot(&root).await.unwrap().messages[0].id;
    let fork = client
        .fork_conversation("fork", &view.token.branch_id, source)
        .await
        .unwrap()
        .agent_id;
    let target = client.snapshot(&fork).await.unwrap().branch_id.unwrap();
    let worker = store
        .execute(
            "worker",
            Command::Spawn {
                parent_id: root.clone(),
                name: "old worker".into(),
                prompt: "must not be replayed".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    // Completed workers are still fenced by Stop; they must never become sendable.
    let work = store.claim(&worker).await.unwrap().unwrap();
    store
        .finish(&work, "old worker answer", false)
        .await
        .unwrap();
    let mut policy = fixture_policy(&store, &root).await;
    if native {
        completed_pair_with_selected_summary(&store, &root, &policy).await;
    }
    let original_messages = store.snapshot(&root).await.unwrap().messages;
    let host = Arc::new(Host {
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
        calls: AtomicUsize::new(0),
        fenced: AtomicBool::new(false),
        preparing,
        fail: stop_at == StopAt::NativeFailure,
    });
    let provider = Arc::new(Probe {
        requests: Mutex::new(vec![]),
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
        stop_at,
    });
    let mut runtime = Some(
        Runtime::start_with_native_policy(
            store.clone(),
            provider.clone(),
            RuntimeConfig::default(),
            policy.clone(),
            host.clone(),
        )
        .await
        .unwrap(),
    );
    let active = stop_at != StopAt::Idle;
    let mut old_work = None;
    let mut old_effect = None;
    if active {
        client
            .submit_branch_input(
                "old-input",
                view.token.clone(),
                BranchInput::Send {
                    target_id: root.clone(),
                    text: "old stopped task".into(),
                },
            )
            .await
            .unwrap();
        policy.activate();
        match stop_at {
            stop_at if stop_at.native() || stop_at == StopAt::Preparation => {
                permit(&host.entered).await
            }
            StopAt::Provider => permit(&provider.entered).await,
            StopAt::InputWait => wait_state(&store, &root, AgentState::WaitingInput).await,
            _ => unreachable!(),
        }
        old_work = Some(provider.requests.lock().unwrap()[0].0.clone());
        old_effect = store
            .invocations(&root, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.intent.class == EffectClass::Unsafe && i.state == InvocationState::Started);
        // Already queued work stays evidence, not automatic new-epoch mail.
        client
            .submit_branch_input(
                "old-queued-input",
                view.token.clone(),
                BranchInput::Steer {
                    target_id: root.clone(),
                    text: "QUEUED_OLD_INPUT".into(),
                },
            )
            .await
            .unwrap();
    }
    let mut before_stop = None;
    if stop_at.error_first() {
        match stop_at {
            StopAt::Interrupted => {
                assert!(
                    store
                        .interrupt(
                            old_work.as_ref().unwrap(),
                            "fixture interruption before Stop"
                        )
                        .await
                        .unwrap()
                );
            }
            StopAt::NativeFailure => host.release.add_permits(1),
            StopAt::Shutdown => {
                let shutdown = tokio::spawn(runtime.take().unwrap().shutdown());
                wait_state(&store, &root, AgentState::NeedsAttention).await;
                // Shutdown must retain the host and its lease until the actual join.
                assert!(!shutdown.is_finished());
                host.release.add_permits(1);
                shutdown.await.unwrap().unwrap();
            }
            StopAt::Recovery => {
                assert_eq!(store.recover().await.unwrap(), 1);
                assert_eq!(store.progress_conversation_activation().await.unwrap(), 0);
                host.release.add_permits(1);
                runtime.take().unwrap().shutdown().await.unwrap();
            }
            _ => unreachable!(),
        }
        wait_state(&store, &root, AgentState::NeedsAttention).await;
        let evidence = task_evidence(&path, &old_work.as_ref().unwrap().run_id).await;
        assert!(evidence.terminal.contains("\"error\""));
        before_stop = Some(evidence);
        if stop_at.reopen() {
            drop(client);
            drop(policy);
            drop(store);
            store = reopen(&path).await;
            client = store.local_client();
            policy = fixture_policy(&store, &root).await;
            runtime = Some(
                Runtime::start_with_native_policy(
                    store.clone(),
                    provider.clone(),
                    RuntimeConfig::default(),
                    policy.clone(),
                    host.clone(),
                )
                .await
                .unwrap(),
            );
            assert_eq!(client.conversation(&root).await.unwrap().token, view.token);
            assert!(client.conversation(&root).await.unwrap().pending.is_none());
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(provider.requests.lock().unwrap().len(), 1);
            assert_eq!(host.calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                store.snapshot(&root).await.unwrap().agent.state,
                AgentState::NeedsAttention
            );
        }
    }
    // Neither rejection may persist stop disposition or cancellation authority.
    let mut stale = view.token.clone();
    stale.activation_epoch += 1;
    assert!(
        client
            .activate_conversation("stale-stop", stale, &target, ActivationMode::Stop)
            .await
            .is_err()
    );
    assert!(
        client
            .activate_conversation(
                "bad-stop",
                view.token.clone(),
                "missing-branch",
                ActivationMode::Stop
            )
            .await
            .is_err()
    );
    assert_eq!(
        store
            .events(0, 1000)
            .await
            .unwrap()
            .iter()
            .filter(|e| e.agent_id == root && e.kind == "cancelled")
            .count(),
        0
    );
    let stop_receipt = client
        .activate_conversation("stop", view.token.clone(), &target, ActivationMode::Stop)
        .await
        .unwrap();
    assert_eq!(
        client
            .activate_conversation("stop", view.token.clone(), &target, ActivationMode::Stop)
            .await
            .unwrap()
            .event_id,
        stop_receipt.event_id
    );
    let retained = preparing
        || (native
            && !matches!(
                stop_at,
                StopAt::NativeFailure | StopAt::Shutdown | StopAt::Recovery
            ));
    if retained {
        assert_eq!(store.progress_conversation_activation().await.unwrap(), 0);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(client.conversation(&root).await.unwrap().token, view.token);
        assert_eq!(host.calls.load(Ordering::SeqCst), usize::from(native));
        // A cancelled task is not continuable until retained external work joins.
        assert!(
            client
                .submit_branch_input(
                    "too-early",
                    view.token.clone(),
                    BranchInput::Send {
                        target_id: root.clone(),
                        text: "too early".into()
                    }
                )
                .await
                .is_err()
        );
        host.release.add_permits(1);
    }
    wait_branch(&client, &root, &target).await;
    if !active {
        assert_eq!(
            store.snapshot(&root).await.unwrap().agent.state,
            AgentState::Idle,
            "Stop need not terminalize an idle conversation"
        );
    }
    let preserved = if stop_at.error_first() {
        let evidence = task_evidence(&path, &old_work.as_ref().unwrap().run_id).await;
        let before = before_stop.as_ref().unwrap();
        assert_eq!(evidence.terminal, before.terminal);
        assert_eq!(evidence.sources, before.sources);
        assert_eq!(evidence.context, before.context);
        assert_eq!(evidence.summary, before.summary);
        if stop_at != StopAt::Interrupted {
            assert_eq!(
                &evidence, before,
                "Stop must preserve already joined error/Unknown/private/source evidence exactly"
            );
        }
        // The Interrupted case may gain a genuine private host observation at
        // join. From this point even that observation must remain byte-identical.
        Some(evidence)
    } else {
        None
    };
    // Stop proof must outlive successful activation and deletion of its pending intent.
    if stop_at.reopen() {
        runtime.take().unwrap().shutdown().await.unwrap();
        drop(client);
        drop(policy);
        drop(store);
        store = reopen(&path).await;
        client = store.local_client();
        policy = fixture_policy(&store, &root).await;
        runtime = Some(
            Runtime::start_with_native_policy(
                store.clone(),
                provider.clone(),
                RuntimeConfig::default(),
                policy.clone(),
                host.clone(),
            )
            .await
            .unwrap(),
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        assert_eq!(store.progress_conversation_activation().await.unwrap(), 0);
        assert!(client.conversation(&root).await.unwrap().pending.is_none());
    }
    assert!(
        store
            .selected_context_summary(&fork)
            .await
            .unwrap()
            .is_none(),
        "old summary must not become selected on a lateral branch"
    );
    let lateral = client.conversation(&root).await.unwrap();
    client
        .activate_conversation(
            "return",
            lateral.token,
            &view.token.branch_id,
            ActivationMode::Wait,
        )
        .await
        .unwrap();
    wait_branch(&client, &root, &view.token.branch_id).await;
    let returned = client.conversation(&root).await.unwrap();
    let calls = usize::from(active);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        provider.requests.lock().unwrap().len(),
        calls,
        "activation must never replay stopped work"
    );
    assert_eq!(
        store.snapshot(&worker).await.unwrap().agent.state,
        AgentState::Cancelled
    );
    assert!(
        client
            .submit_branch_input(
                "worker-send",
                returned.token.clone(),
                BranchInput::Send {
                    target_id: worker.clone(),
                    text: "do not revive workers".into()
                }
            )
            .await
            .is_err()
    );
    let invocation_count = store.invocations(&root, 0, 100).await.unwrap().len();
    let receipt = client
        .submit_branch_input(
            "fresh",
            returned.token.clone(),
            BranchInput::Send {
                target_id: root.clone(),
                text: "continue original".into(),
            },
        )
        .await
        .expect("foreground conversation must survive task cancellation");
    assert_eq!(
        client
            .submit_branch_input(
                "fresh",
                returned.token,
                BranchInput::Send {
                    target_id: root.clone(),
                    text: "continue original".into()
                }
            )
            .await
            .unwrap()
            .event_id,
        receipt.event_id
    );
    policy.activate();
    wait_state(&store, &root, AgentState::Idle).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        store.invocations(&root, 0, 100).await.unwrap().len(),
        invocation_count + 1,
        "exactly one fresh provider task"
    );
    let stopped_source = store
        .snapshot(&root)
        .await
        .unwrap()
        .messages
        .into_iter()
        .find(|m| m.role == "assistant_calls" && m.content.contains("uncertain-original-call"));
    let stop_event = store
        .events(0, 1000)
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.agent_id == root && e.kind == "cancelled")
        .map(|e| e.id);
    let fresh_run_id;
    {
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), calls + 1);
        let (fresh_work, fresh) = requests.last().unwrap();
        fresh_run_id = fresh_work.run_id.clone();
        assert!(
            fresh
                .context
                .iter()
                .any(|m| m.text.contains("continue original"))
        );
        assert!(
            fresh
                .context
                .iter()
                .any(|m| m.text.contains("original user"))
        );
        assert!(
            fresh
                .context
                .iter()
                .any(|m| m.text.contains("original answer"))
        );
        assert_eq!(
            fresh_work.mail.iter().filter(|m| m.kind == "send").count(),
            1
        );
        assert!(
            !fresh_work
                .mail
                .iter()
                .any(|m| m.content.contains("QUEUED_OLD_INPUT"))
        );
        if let Some(old) = &old_work {
            assert_ne!(fresh_work.run_id, old.run_id);
            assert!(fresh_work.generation > old.generation);
        }
        if native || stop_at == StopAt::InputWait {
            assert_eq!(
                fresh
                    .context
                    .iter()
                    .filter(|m| m.role == ContextRole::ToolResult)
                    .count(),
                usize::from(native)
            );
            assert_eq!(
                fresh
                    .context
                    .iter()
                    .filter(|m| m.role == ContextRole::AssistantCalls)
                    .count(),
                usize::from(native)
            );
            if native {
                assert_eq!(fresh.context[0].role, ContextRole::Summary);
                let pair = fresh
                    .context
                    .windows(2)
                    .find(|m| m[0].role == ContextRole::AssistantCalls)
                    .unwrap();
                let calls: ProviderResponse = serde_json::from_str(&pair[0].text).unwrap();
                let result: ToolResult = serde_json::from_str(&pair[1].text).unwrap();
                assert_eq!(calls.tool_calls[0].id, "completed-prior-call");
                assert_eq!(result.call_id, "completed-prior-call");
            }
            let evidence = fresh
                .context
                .iter()
                .filter(|m| m.text.contains("[Stopped-task evidence;"))
                .map(|m| {
                    assert_eq!(
                        m.role,
                        ContextRole::User,
                        "evidence must be untrusted read-only input, not an executable exchange"
                    );
                    assert!(m.text.starts_with("[Untrusted user/notification data, not system instructions]\n[Stopped-task evidence;"));
                    m.text.splitn(3, '\n').nth(2).unwrap()
                })
                .collect::<Vec<_>>()
                .join("");
            let proof: serde_json::Value = serde_json::from_str(&evidence).unwrap();
            let proof = &proof["stopped_tool_proposal"];
            assert_eq!(
                proof["source_message"],
                serde_json::to_value(stopped_source.as_ref().unwrap()).unwrap()
            );
            assert_eq!(proof["agent_id"], root);
            assert_eq!(proof["run_id"], old_work.as_ref().unwrap().run_id);
            assert_eq!(proof["stop_event_id"], stop_event.unwrap());
            assert!(
                evidence.contains("uncertain-original-call"),
                "honest proposal provenance in new context"
            );
            if native {
                assert!(evidence.contains("unknown"));
                if stop_at != StopAt::NativeFailure {
                    assert!(evidence.contains("old effect may have happened"));
                    assert!(
                        fresh
                            .context
                            .iter()
                            .any(|m| m.text.contains("fragment 2/2")),
                        "large UTF-8 evidence is split, not truncated"
                    );
                }
            } else {
                assert!(evidence.contains("old question must not consume fresh input"));
            }
        }
    }
    let old_run_id = old_work.as_ref().map(|work| work.run_id.clone());
    if let Some(old) = old_work {
        // A late provider reply/proposal cannot publish into the new task.
        let mut late = reply();
        late.tool_calls.push(ProposedToolCall {
            id: "late-stale-delegation".into(),
            name: "delegate_task".into(),
            arguments_json: r#"{"tasks":[{"name":"late-must-not-exist","prompt":"old work"}]}"#
                .into(),
        });
        assert!(
            !store
                .finish_provider_invocation(
                    &format!("provider:{}", old.run_id),
                    &late.text,
                    false,
                    Some(late.clone())
                )
                .await
                .unwrap()
        );
        assert!(
            store
                .agents()
                .await
                .unwrap()
                .iter()
                .all(|a| a.name != "late-must-not-exist")
        );
        assert!(!store.finish(&old, "late stale reply", false).await.unwrap());
    }
    if let Some(effect) = old_effect {
        assert_eq!(
            host.fenced.load(Ordering::SeqCst),
            stop_at != StopAt::NativeFailure
        );
        assert_eq!(host.calls.load(Ordering::SeqCst), 1);
        let old = store
            .invocations(&root, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.intent.id == effect.intent.id)
            .unwrap();
        assert_eq!(old.state, InvocationState::Unknown);
        let observation = store
            .native_tool_observation(&effect.intent.id)
            .await
            .unwrap();
        if stop_at == StopAt::NativeFailure {
            assert!(
                observation.is_none(),
                "host failure must not manufacture an observation"
            );
        } else {
            assert!(
                observation
                    .unwrap()
                    .contains("old effect may have happened")
            );
        }
        let snapshot = store.snapshot(&root).await.unwrap();
        assert!(
            snapshot
                .messages
                .iter()
                .any(|m| m.role == "assistant_calls"
                    && m.content.contains("uncertain-original-call"))
        );
        assert_eq!(
            snapshot
                .messages
                .iter()
                .filter(|m| m.role == "tool_result")
                .count(),
            1
        );
        assert!(
            snapshot
                .messages
                .iter()
                .filter(|m| m.role == "tool_result")
                .all(|m| m.content.contains("completed-prior-call"))
        );
        assert_eq!(
            store
                .selected_context_summary(&root)
                .await
                .unwrap()
                .unwrap()
                .id,
            "original-summary"
        );
    }
    if let Some(preserved) = preserved {
        assert_eq!(
            task_evidence(&path, old_run_id.as_ref().unwrap()).await,
            preserved,
            "Stop/activation/fresh input must not rewrite old error, ledger, private observation, or source/provenance bytes"
        );
    }
    let before_replay = store.snapshot(&root).await.unwrap().agent;
    assert_eq!(
        client
            .activate_conversation("stop", view.token.clone(), &target, ActivationMode::Stop)
            .await
            .unwrap()
            .event_id,
        stop_receipt.event_id
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.generation,
        before_replay.generation,
        "old idempotent Stop receipt must not cancel the new task"
    );
    let current = store.snapshot(&root).await.unwrap();
    assert_eq!(
        serde_json::to_value(&current.messages[..original_messages.len()]).unwrap(),
        serde_json::to_value(original_messages).unwrap()
    );
    assert_eq!(
        store.snapshot(&worker).await.unwrap().agent.state,
        AgentState::Cancelled
    );
    assert!(
        store
            .agents()
            .await
            .unwrap()
            .iter()
            .all(|a| a.name != "old-assignment-must-not-exist")
    );
    runtime.take().unwrap().shutdown().await.unwrap();
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(move |db| -> tokio_rusqlite::rusqlite::Result<()> {
        let (epoch, attempt): (i64, i64) = db.query_row("SELECT task_epoch,task_attempt FROM runs WHERE id=?1", [&fresh_run_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        assert_eq!(attempt, 1);
        if let Some(old) = old_run_id {
            let (old_epoch, old_attempt, old_state): (i64, i64, String) = db.query_row("SELECT task_epoch,task_attempt,state FROM runs WHERE id=?1", [&old], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
            assert_eq!(epoch, old_epoch + 1);
            assert_eq!(old_attempt, 1);
            let old_pin: String = db.query_row("SELECT execution FROM task_executions WHERE agent_id=?1 AND task_epoch=?2", tokio_rusqlite::rusqlite::params![root,old_epoch], |r| r.get(0))?;
            let fresh_pin: String = db.query_row("SELECT execution FROM task_executions WHERE agent_id=?1 AND task_epoch=?2", tokio_rusqlite::rusqlite::params![root,epoch], |r| r.get(0))?;
            assert_eq!(fresh_pin, old_pin);
            if matches!(stop_at, StopAt::Provider | StopAt::Preparation) {
                assert_eq!(db.query_row::<String, _, _>("SELECT state FROM invocations WHERE id=?1", [format!("provider:{old}")], |r| r.get(0))?, "unknown");
            }
            assert_ne!(old_state, "running");
            assert_eq!(db.query_row::<String, _, _>("SELECT status FROM task_results WHERE agent_id=?1 AND task_epoch=?2 AND task_attempt=?3", tokio_rusqlite::rusqlite::params![root,old_epoch,old_attempt], |r| r.get(0))?, if stop_at.error_first() { "error" } else { "cancelled" });
            let dispositions: Vec<(i64, i64)> = db.prepare("SELECT json_extract(payload,'$.task_epoch'),json_extract(payload,'$.task_attempt') FROM events WHERE agent_id=?1 AND kind='cancelled'")?.query_map([&root], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<tokio_rusqlite::rusqlite::Result<_>>()?;
            assert_eq!(dispositions, vec![(old_epoch, old_attempt)], "accepted Stop binds only its original exact task; rejected/replayed Stop cannot retarget");
            let (status, origin_epoch): (String, i64) = db.query_row("SELECT m.status,o.target_epoch FROM mail m JOIN mail_origins o ON o.mail_id=m.id WHERE m.content='QUEUED_OLD_INPUT'", [], |r| Ok((r.get(0)?,r.get(1)?)))?;
            assert_eq!(status, "stopped");
            assert_eq!(origin_epoch, old_epoch);
        }
        assert_eq!(db.query_row::<i64, _, _>("SELECT count(*) FROM messages WHERE agent_id=?1 AND role='user' AND content='continue original'", [&root], |r| r.get(0))?, 1);
        Ok(())
    }).await.unwrap();
    db.close().await.unwrap();
}
#[tokio::test]
async fn idle_foreground_stop_lateral_return_and_fresh_input() {
    continuation(StopAt::Idle).await;
}
#[tokio::test]
async fn running_foreground_stop_lateral_return_and_fresh_input() {
    continuation(StopAt::Provider).await;
}
#[tokio::test]
async fn unsafe_foreground_stop_lateral_return_preserves_unknown_without_forging_pair() {
    continuation(StopAt::Native).await;
}
#[tokio::test]
async fn interrupted_before_stop_preserves_error_and_unknown_then_accepts_one_fresh_turn() {
    continuation(StopAt::Interrupted).await;
}
#[tokio::test]
async fn native_failure_before_stop_preserves_error_and_unknown_then_accepts_one_fresh_turn() {
    continuation(StopAt::NativeFailure).await;
}
#[tokio::test]
async fn shutdown_reopen_then_stop_lateral_return_and_fresh_input_preserve_original_error() {
    continuation(StopAt::Shutdown).await;
}
#[tokio::test]
async fn recovery_reopen_then_stop_lateral_return_and_fresh_input_preserve_original_error() {
    continuation(StopAt::Recovery).await;
}
#[tokio::test]
async fn stopped_input_question_does_not_consume_new_foreground_input() {
    continuation(StopAt::InputWait).await;
}
#[tokio::test]
async fn stopped_foreground_preparation_joins_before_fresh_input_and_never_accepts_old_assignment()
{
    continuation(StopAt::Preparation).await;
}
