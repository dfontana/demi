use async_trait::async_trait;
use demi_core::{
    client::Client,
    conversation::*,
    native::NativeToolResult,
    native_policy::{NativeAccess, NativeStop, NativeTaskHost, NativeTool, NativeToolDispatch},
    *,
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;

async fn root(s: &Store) -> String {
    s.execute(
        "root",
        Command::CreateRoot {
            name: "tree".into(),
        },
    )
    .await
    .unwrap()
    .agent_id
}
async fn input(s: &Store, a: &str, key: &str, text: &str) {
    s.execute(
        key,
        Command::Send {
            target_id: a.into(),
            source_id: None,
            text: text.into(),
        },
    )
    .await
    .unwrap();
}
async fn answer(s: &Store, a: &str, key: &str, text: &str) -> i64 {
    input(s, a, key, text).await;
    let w = s.claim(a).await.unwrap().unwrap();
    s.finish(&w, "answer", false).await.unwrap();
    s.snapshot(a).await.unwrap().messages.last().unwrap().id
}
fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: "fixture".into(),
        model: "tree".into(),
    }
}
fn metadata() -> context::SummaryMetadata {
    context::SummaryMetadata {
        provenance: "fixture".into(),
        model: None,
        usage: None,
    }
}
async fn switch(s: &Store, c: &Client, v: &ConversationView, target: &str, key: &str) {
    c.activate_conversation(key, v.token.clone(), target, ActivationMode::Wait)
        .await
        .unwrap();
    assert_eq!(s.progress_conversation_activation().await.unwrap(), 1);
}

#[tokio::test]
async fn fork_edit_lateral_restore_preserves_immutable_ids_summaries_and_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("workspace");
    std::fs::write(&file, "unchanged").unwrap();
    let s = Store::memory().await.unwrap();
    let a = root(&s).await;
    let c = s.local_client().for_root(&a).await.unwrap();
    let end = answer(&s, &a, "one", "original one").await;
    let basis = s.compaction_source(&a, end).await.unwrap().basis;
    s.compact_context(
        "main-summary",
        basis,
        "source-bound main".into(),
        metadata(),
    )
    .await
    .unwrap();
    answer(&s, &a, "two", "original two").await;
    let original = s.snapshot(&a).await.unwrap().messages;
    let v = c.conversation(&a).await.unwrap();
    let fork = c
        .fork_conversation("fork", &v.token.branch_id, original[2].id)
        .await
        .unwrap();
    assert_eq!(
        c.fork_conversation("fork", &v.token.branch_id, original[2].id)
            .await
            .unwrap()
            .agent_id,
        fork.agent_id
    );
    let fv = c.snapshot(&fork.agent_id).await.unwrap();
    let id = fv.branch_id.unwrap();
    assert_eq!(
        fv.snapshot
            .messages
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
        original[..2].iter().map(|m| m.id).collect::<Vec<_>>()
    );
    assert!(
        s.selected_context_summary(&fork.agent_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        s.select_context_summary("wrong-summary", &fork.agent_id, 0, Some("main-summary"))
            .await
            .is_err()
    );
    switch(&s, &c, &v, &id, "activate-fork").await;
    assert!(s.claim(&fork.agent_id).await.unwrap().is_none());
    let active = c.conversation(&a).await.unwrap();
    assert!(active.paused);
    assert!(
        c.submit_branch_input(
            "stale",
            v.token.clone(),
            BranchInput::Send {
                target_id: fork.agent_id.clone(),
                text: "must not land".into()
            }
        )
        .await
        .is_err()
    );
    c.submit_branch_input(
        "edit",
        active.token.clone(),
        BranchInput::Send {
            target_id: fork.agent_id.clone(),
            text: "edited TWO".into(),
        },
    )
    .await
    .unwrap();
    let w = s.claim(&fork.agent_id).await.unwrap().unwrap();
    let p = s.project_context(&w, selection()).await.unwrap();
    assert_eq!(p.context.len(), 3);
    assert!(p.context[2].text.ends_with("edited TWO"));
    assert!(!p.context.iter().any(|m| m.text.contains("original two")));
    s.finish(&w, "fork answer", false).await.unwrap();
    let end = s
        .snapshot(&fork.agent_id)
        .await
        .unwrap()
        .messages
        .last()
        .unwrap()
        .id;
    let source = s.compaction_source(&fork.agent_id, end).await.unwrap();
    assert_eq!(
        source.basis.branch_ancestry,
        vec![v.token.branch_id.clone(), id]
    );
    s.compact_context(
        "fork-summary",
        source.basis,
        "fork-only summary".into(),
        metadata(),
    )
    .await
    .unwrap();
    switch(&s, &c, &active, &v.token.branch_id, "return").await;
    assert_eq!(
        s.selected_context_summary(&a).await.unwrap().unwrap().id,
        "main-summary"
    );
    assert_eq!(
        serde_json::to_value(s.snapshot(&a).await.unwrap().messages).unwrap(),
        serde_json::to_value(original).unwrap()
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "unchanged");
    assert!(
        s.invocations(&fork.agent_id, 0, 100)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn full_path_over_sixteen_is_projected_or_explicitly_rejected_never_tail_selected() {
    let s = Store::memory().await.unwrap();
    let a = root(&s).await;
    for i in 0..12 {
        answer(&s, &a, &format!("a{i}"), &format!("source-{i}")).await;
    }
    input(&s, &a, "last", "last").await;
    let w = s.claim(&a).await.unwrap().unwrap();
    let p = s.project_context(&w, selection()).await.unwrap();
    assert_eq!(p.context.len(), 25);
    assert!(p.context[0].text.contains("source-0"));
    s.finish(&w, "answer", false).await.unwrap();
    for i in 0..20 {
        answer(&s, &a, &format!("more{i}"), "more").await;
    }
    input(&s, &a, "over", "over").await;
    let w = s.claim(&a).await.unwrap().unwrap();
    assert_eq!(
        s.project_context(&w, selection()).await.unwrap_err().kind,
        ProviderErrorKind::Limit
    );
    assert_eq!(w.messages.len(), 67);
}

fn tools() -> Vec<NativeTool> {
    vec![NativeTool {
        definition: ToolDefinition {
            name: "observe".into(),
            description: "fixture gate".into(),
            parameters_json: r#"{"type":"object"}"#.into(),
        },
        access: NativeAccess::Work,
    }]
}
fn response(call: &str, name: &str, args: &str) -> ProviderResponse {
    ProviderResponse {
        text: "fixture proposal".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: call.into(),
            name: name.into(),
            arguments_json: args.into(),
        }],
    }
}
async fn policy(s: &Store, a: &str) -> native_policy::NativePolicy {
    s.native_policy(
        a,
        tools(),
        tasks::TaskExecution {
            cwd: "/owned/fake/cwd".into(),
        },
    )
    .await
    .unwrap()
}
async fn proposal(
    s: &Store,
    p: &native_policy::NativePolicy,
    a: &str,
    call: &str,
) -> native_policy::NativeRun {
    let (w, auth) = s.claim_authorized(a).await.unwrap().unwrap();
    let run = s.bind_native_run(p, &auth).await.unwrap();
    let id = format!("provider:{}", w.run_id);
    s.prepare_provider_invocation(
        InvocationIntent {
            id: id.clone(),
            run_id: w.run_id,
            agent_id: a.into(),
            generation: w.generation,
            class: EffectClass::ProviderBillable,
            version: "fixture".into(),
            target: "fixture".into(),
            scope: w.agent.root_id,
            policy: "fixture".into(),
            operation_fingerprint: call.into(),
            recipient_key: None,
            retry_of: None,
        },
        Some(selection()),
    )
    .await
    .unwrap();
    s.start_invocation(&id).await.unwrap();
    s.finish_native_task_provider(&run, &id, response(call, "observe", "{}"))
        .await
        .unwrap();
    run
}
#[tokio::test]
async fn inherited_tool_pairs_keep_exact_identity_and_unknown_reopen_never_replays_pending_activation()
 {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("tree.db");
    let s = Store::open(&path).await.unwrap();
    let a = root(&s).await;
    let c = s.local_client();
    answer(&s, &a, "seed", "seed").await;
    let p = policy(&s, &a).await;
    p.set_direct_work(true);
    input(&s, &a, "tool", "tool").await;
    let run = proposal(&s, &p, &a, "exact/call:one").await;
    let dispatch = s.start_native_tool(&run).await.unwrap().unwrap();
    s.finish_native_tool(&dispatch, Some(NativeToolResult::Output("{}".into())))
        .await
        .unwrap();
    let w = s.claim(&a).await.unwrap().unwrap();
    s.finish(&w, "handled", false).await.unwrap();
    input(&s, &a, "fork-boundary", "fork this").await;
    let user = s.snapshot(&a).await.unwrap().messages.last().unwrap().id;
    let v = c.conversation(&a).await.unwrap();
    let fork = c
        .fork_conversation("fork", &v.token.branch_id, user)
        .await
        .unwrap();
    let snapshot = c.snapshot(&fork.agent_id).await.unwrap();
    let pair = snapshot
        .snapshot
        .messages
        .windows(2)
        .find(|m| m[0].role == "assistant_calls")
        .unwrap();
    let call: ProviderResponse = serde_json::from_str(&pair[0].content).unwrap();
    let result: ToolResult = serde_json::from_str(&pair[1].content).unwrap();
    assert_eq!(call.tool_calls[0].id, "exact/call:one");
    assert_eq!(result.call_id, call.tool_calls[0].id);
    let run = proposal(&s, &p, &a, "unknown-call").await;
    let dispatch = s.start_native_tool(&run).await.unwrap().unwrap();
    let effect = dispatch.invocation_id().to_owned();
    c.activate_conversation(
        "pending",
        v.token,
        &snapshot.branch_id.unwrap(),
        ActivationMode::Stop,
    )
    .await
    .unwrap();
    assert_eq!(s.progress_conversation_activation().await.unwrap(), 0);
    assert_eq!(
        s.invocations(&a, 0, 100)
            .await
            .unwrap()
            .iter()
            .find(|i| i.intent.id == effect)
            .unwrap()
            .state,
        InvocationState::Unknown
    );
    drop(dispatch);
    drop(run);
    drop(p);
    drop(c);
    drop(s);
    let s = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(&path).await {
                Ok(s) => break s,
                Err(e) if e.to_string().contains("already open") => {
                    tokio::time::sleep(Duration::from_millis(5)).await
                }
                Err(e) => panic!("{e:#}"),
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(s.progress_conversation_activation().await.unwrap(), 0);
    assert!(
        s.local_client()
            .conversation(&a)
            .await
            .unwrap()
            .pending
            .is_some()
    );
    assert_eq!(
        s.invocations(&a, 0, 100)
            .await
            .unwrap()
            .iter()
            .find(|i| i.intent.id == effect)
            .unwrap()
            .state,
        InvocationState::Unknown
    );
    let provider = Arc::new(GateProvider::new(false));
    let p = policy(&s, &a).await;
    let host = Arc::new(GateHost::new());
    let runtime = Runtime::start_with_native_policy(
        s.clone(),
        provider.clone(),
        RuntimeConfig::default(),
        p,
        host,
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn exact_worker_import_never_clones_runnable_workers_and_concurrent_input_cannot_retarget() {
    let s = Store::memory().await.unwrap();
    let a = root(&s).await;
    answer(&s, &a, "seed", "seed").await;
    let c = s.local_client();
    let worker = s
        .execute(
            "old-worker",
            Command::Spawn {
                parent_id: a.clone(),
                name: "old-worker".into(),
                prompt: "original worker task".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let w = s.claim(&worker).await.unwrap().unwrap();
    s.finish(&w, "EXACT_FINDING", false).await.unwrap();
    answer(&s, &worker, "new-worker-input", "different task").await;
    let v = c.conversation(&a).await.unwrap();
    let user = s.snapshot(&a).await.unwrap().messages[0].id;
    let f = c
        .fork_conversation("fork", &v.token.branch_id, user)
        .await
        .unwrap();
    let target = c.snapshot(&f.agent_id).await.unwrap().branch_id.unwrap();
    let (activation, input) = tokio::join!(
        c.activate_conversation(
            "switch-race",
            v.token.clone(),
            &target,
            ActivationMode::Wait
        ),
        c.submit_branch_input(
            "input-race",
            v.token.clone(),
            BranchInput::Send {
                target_id: a.clone(),
                text: "origin-only-input".into()
            }
        )
    );
    activation.unwrap();
    if input.is_ok() {
        let w = s.claim(&a).await.unwrap().unwrap();
        s.finish(&w, "drained", false).await.unwrap();
    }
    assert_eq!(s.progress_conversation_activation().await.unwrap(), 1);
    let active = c.conversation(&a).await.unwrap();
    assert!(s.snapshot(&f.agent_id).await.unwrap().messages.is_empty());
    assert!(
        c.submit_branch_input(
            "stale-steer",
            v.token.clone(),
            BranchInput::Steer {
                target_id: a.clone(),
                text: "old steering".into()
            }
        )
        .await
        .is_err()
    );
    assert!(
        c.activate_conversation("stale-activation", v.token, &target, ActivationMode::Wait)
            .await
            .is_err()
    );
    let count = s.agents().await.unwrap().len();
    let receipt = c
        .import_worker_findings("import", active.token.clone(), &worker, 1, 1)
        .await
        .unwrap();
    assert_eq!(
        c.import_worker_findings("import", active.token, &worker, 1, 1)
            .await
            .unwrap()
            .event_id,
        receipt.event_id
    );
    assert_eq!(s.agents().await.unwrap().len(), count);
    let messages = s.snapshot(&f.agent_id).await.unwrap().messages;
    let value: serde_json::Value = serde_json::from_str(&messages[0].content).unwrap();
    let source = &value["imported_worker_findings"];
    assert_eq!(source["worker_id"], worker);
    assert_eq!(source["task_epoch"], 1);
    assert_eq!(source["task_attempt"], 1);
    assert_eq!(source["result"]["run_id"], w.run_id);
    assert_eq!(source["result"]["text"], "EXACT_FINDING");
    assert!(
        source["messages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["task_epoch"] == 1 && m["task_attempt"] == 1 && m["message_id"].is_i64())
    );
    assert!(!messages[0].content.contains("different task"));
    assert!(
        s.claim(&f.agent_id).await.unwrap().is_none(),
        "import must not unpause activation"
    );
}

struct BranchProbe {
    old_worker: String,
    requests: Mutex<Vec<(String, bool, ProviderRequest)>>,
}
#[async_trait]
impl Provider for BranchProbe {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        w: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let request = request.unwrap();
        self.requests.lock().unwrap().push((
            w.agent.id.clone(),
            w.agent.parent_id.is_none(),
            request,
        ));
        let text = w.mail.last().map(|m| m.content.as_str()).unwrap_or("");
        let r = if w.messages.last().is_some_and(|m| m.role == "tool_result")
            || w.agent.parent_id.is_some()
        {
            None
        } else {
            match text{
            "reuse"=>Some(response(&format!("reuse-{}",w.run_id),"delegate_task",&serde_json::json!({"tasks":[{"name":"bad reuse","prompt":"must not reuse","worker_id":self.old_worker}]}).to_string())),
            "list"=>Some(response(&format!("list-{}",w.run_id),"task_status","{}")),
            "mail"=>Some(response(&format!("mail-{}",w.run_id),"message_agent",&serde_json::json!({"target_id":self.old_worker,"text":"cannot cross branches"}).to_string())),
            "new"=>Some(response(&format!("new-{}",w.run_id),"delegate_task",r#"{"tasks":[{"name":"fresh-branch-worker","prompt":"fresh context only"}]}"#)),_=>None}
        };
        let r = r.unwrap_or(ProviderResponse {
            text: "probe answer".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![],
        });
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(r.text.clone()),
            response: Some(r),
        })
    }
}
async fn idle(s: &Store, a: &str) {
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let state = s.snapshot(a).await.unwrap().agent.state;
            if state == AgentState::Idle {
                break;
            }
            assert_ne!(
                state,
                AgentState::NeedsAttention,
                "events: {:?}",
                s.events(0, 100).await.unwrap()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn fresh_foreground_keeps_reserved_role_and_branch_scoped_workers_tasks_mail_and_context() {
    let s = Store::memory().await.unwrap();
    let a = root(&s).await;
    answer(&s, &a, "seed", "seed").await;
    let old = s
        .execute(
            "old",
            Command::Spawn {
                parent_id: a.clone(),
                name: "old-worker".into(),
                prompt: "ABANDONED_WORKER_PROMPT".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let w = s.claim(&old).await.unwrap().unwrap();
    s.finish(&w, "ABANDONED_FINDING", false).await.unwrap();
    let c = s.local_client();
    let v = c.conversation(&a).await.unwrap();
    let f = c
        .fork_conversation(
            "fork",
            &v.token.branch_id,
            s.snapshot(&a).await.unwrap().messages[0].id,
        )
        .await
        .unwrap();
    let branch = c.snapshot(&f.agent_id).await.unwrap().branch_id.unwrap();
    switch(&s, &c, &v, &branch, "switch").await;
    let p = policy(&s, &a).await;
    let provider = Arc::new(BranchProbe {
        old_worker: old.clone(),
        requests: Mutex::new(vec![]),
    });
    let host = Arc::new(GateHost::new());
    let runtime = Runtime::start_with_native_policy(
        s.clone(),
        provider.clone(),
        RuntimeConfig::default(),
        p.clone(),
        host.clone(),
    )
    .await
    .unwrap();
    for (n, text) in ["reuse", "list", "mail", "new"].iter().enumerate() {
        let view = c.conversation(&a).await.unwrap();
        c.submit_branch_input(
            &format!("input-{n}"),
            view.token,
            BranchInput::Send {
                target_id: f.agent_id.clone(),
                text: (*text).into(),
            },
        )
        .await
        .unwrap();
        p.activate();
        idle(&s, &f.agent_id).await;
        let messages = s.snapshot(&f.agent_id).await.unwrap().messages;
        let wire: ToolResult = serde_json::from_str(
            &messages
                .iter()
                .rev()
                .find(|m| m.role == "tool_result")
                .unwrap()
                .content,
        )
        .unwrap();
        let result: serde_json::Value = serde_json::from_str(&wire.text).unwrap();
        match *text {
            "reuse" | "mail" => assert!(result["error"].is_string()),
            "list" => assert!(result["tasks"].as_array().unwrap().is_empty()),
            "new" => assert_eq!(result["receipts"].as_array().unwrap().len(), 1),
            _ => unreachable!(),
        }
    }
    let fresh = s
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "fresh-branch-worker")
        .unwrap();
    idle(&s, &fresh.id).await;
    assert_eq!(fresh.parent_id.as_deref(), Some(f.agent_id.as_str()));
    let record = s.task_record(&fresh.id).await.unwrap().unwrap();
    assert_eq!(record.branch_id, branch);
    assert_eq!(record.origin.branch_id, branch);
    assert!(
        s.snapshot(&old)
            .await
            .unwrap()
            .mailbox
            .iter()
            .all(|m| !m.content.contains("cannot cross branches"))
    );
    assert_eq!(host.effects.load(Ordering::SeqCst), 0);
    {
        let requests = provider.requests.lock().unwrap();
        for (_, foreground, request) in requests.iter() {
            if *foreground {
                assert!(request.tools.iter().all(|t| t.name != "observe"));
            }
            assert!(
                request
                    .context
                    .iter()
                    .all(|m| !m.text.contains("ABANDONED_WORKER_PROMPT")
                        && !m.text.contains("ABANDONED_FINDING"))
            );
        }
    }
    runtime.shutdown().await.unwrap();
}

struct GateHost {
    entered: Semaphore,
    release: Semaphore,
    preparing: bool,
    effects: AtomicUsize,
}
impl GateHost {
    fn new() -> Self {
        Self {
            entered: Semaphore::new(0),
            release: Semaphore::new(0),
            preparing: false,
            effects: AtomicUsize::new(0),
        }
    }
    async fn entered(&self) {
        tokio::time::timeout(Duration::from_secs(3), self.entered.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
    }
}
#[async_trait]
impl NativeTaskHost for GateHost {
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
        _: &Store,
        _: &NativeToolDispatch,
        _: NativeStop,
    ) -> anyhow::Result<NativeToolResult> {
        self.effects.fetch_add(1, Ordering::SeqCst);
        self.entered.add_permits(1);
        self.release.acquire().await.unwrap().forget();
        Ok(NativeToolResult::Output("{}".into()))
    }
}
struct GateProvider {
    calls: AtomicUsize,
    per_agent: Mutex<std::collections::HashMap<String, usize>>,
    delegate: bool,
}
impl GateProvider {
    fn new(delegate: bool) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            per_agent: Mutex::new(Default::default()),
            delegate,
        }
    }
}
#[async_trait]
impl Provider for GateProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        w: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(valid_context(&request.unwrap().context));
        let n = {
            let mut seen = self.per_agent.lock().unwrap();
            let n = seen.entry(w.agent.id.clone()).or_default();
            *n += 1;
            *n
        };
        let r = if n == 1 {
            if self.delegate {
                response(
                    "delegate",
                    "delegate_task",
                    r#"{"tasks":[{"name":"must-not-be-created","prompt":"new task"}]}"#,
                )
            } else {
                response("gate-call", "observe", "{}")
            }
        } else {
            ProviderResponse {
                text: "worker done".into(),
                response_id: None,
                usage: ProviderUsage {
                    input_tokens: None,
                    output_tokens: None,
                    total_tokens: None,
                },
                tool_calls: vec![],
            }
        };
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(r.text.clone()),
            response: Some(r),
        })
    }
}
async fn wait_activation(c: &Client, a: &str, target: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if c.conversation(a).await.unwrap().token.branch_id == target {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn wait_and_stop_browse_during_native_work_never_activate_until_retained_host_join() {
    for mode in [ActivationMode::Wait, ActivationMode::Stop] {
        let s = Store::memory().await.unwrap();
        let a = root(&s).await;
        answer(&s, &a, "seed", "seed").await;
        let c = s.local_client();
        let v = c.conversation(&a).await.unwrap();
        let user = s.snapshot(&a).await.unwrap().messages[0].id;
        let f = c
            .fork_conversation("fork", &v.token.branch_id, user)
            .await
            .unwrap();
        let target = c.snapshot(&f.agent_id).await.unwrap().branch_id.unwrap();
        let worker = s
            .execute(
                "worker",
                Command::Spawn {
                    parent_id: a.clone(),
                    name: "worker".into(),
                    prompt: "work".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        let p = policy(&s, &a).await;
        let host = Arc::new(GateHost::new());
        let provider = Arc::new(GateProvider::new(false));
        let runtime = Runtime::start_with_native_policy(
            s.clone(),
            provider.clone(),
            RuntimeConfig::default(),
            p.clone(),
            host.clone(),
        )
        .await
        .unwrap();
        p.activate();
        host.entered().await;
        let before = s.snapshot(&worker).await.unwrap();
        for _ in 0..5 {
            c.snapshot(&f.agent_id).await.unwrap();
            c.snapshot(&worker).await.unwrap();
        }
        assert_eq!(
            s.snapshot(&worker).await.unwrap().agent.state,
            before.agent.state
        );
        assert_eq!(host.effects.load(Ordering::SeqCst), 1);
        c.activate_conversation("switch", v.token.clone(), &target, mode)
            .await
            .unwrap();
        assert!(
            c.submit_branch_input(
                "queued",
                v.token.clone(),
                BranchInput::Steer {
                    target_id: a.clone(),
                    text: "cannot move".into()
                }
            )
            .await
            .is_err()
        );
        assert_eq!(s.progress_conversation_activation().await.unwrap(), 0);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(c.conversation(&a).await.unwrap().token, v.token);
        if mode == ActivationMode::Stop {
            assert_eq!(
                s.snapshot(&worker).await.unwrap().agent.state,
                AgentState::Cancelled
            );
        }
        host.release.add_permits(1);
        wait_activation(&c, &a, &target).await;
        let calls = provider.calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(provider.calls.load(Ordering::SeqCst), calls);
        assert!(c.conversation(&a).await.unwrap().paused);
        assert!(s.snapshot(&f.agent_id).await.unwrap().messages.is_empty());
        let events = c.replay(client::Cursor(0), 128).await.unwrap();
        assert!(
            events
                .events
                .iter()
                .filter(|e| e.agent_id == worker)
                .all(|e| e.branch_id.as_deref() == Some(&v.token.branch_id))
        );
        runtime.shutdown().await.unwrap();
    }
}
#[tokio::test]
async fn wait_drain_rejects_new_delegation_and_stop_preparation_gate_waits_for_join() {
    for mode in [ActivationMode::Wait, ActivationMode::Stop] {
        let s = Store::memory().await.unwrap();
        let a = root(&s).await;
        answer(&s, &a, "seed", "seed").await;
        input(&s, &a, "go", "go").await;
        let c = s.local_client();
        let v = c.conversation(&a).await.unwrap();
        let user = s.snapshot(&a).await.unwrap().messages[0].id;
        let f = c
            .fork_conversation("fork", &v.token.branch_id, user)
            .await
            .unwrap();
        let target = c.snapshot(&f.agent_id).await.unwrap().branch_id.unwrap();
        let p = policy(&s, &a).await;
        let host = Arc::new(GateHost {
            preparing: true,
            ..GateHost::new()
        });
        let provider = Arc::new(GateProvider::new(true));
        let runtime = Runtime::start_with_native_policy(
            s.clone(),
            provider,
            RuntimeConfig::default(),
            p.clone(),
            host.clone(),
        )
        .await
        .unwrap();
        p.activate();
        host.entered().await;
        c.activate_conversation("switch", v.token, &target, mode)
            .await
            .unwrap();
        assert_eq!(s.progress_conversation_activation().await.unwrap(), 0);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(c.conversation(&a).await.unwrap().pending.is_some());
        host.release.add_permits(1);
        wait_activation(&c, &a, &target).await;
        assert!(
            s.agents()
                .await
                .unwrap()
                .iter()
                .all(|a| a.name != "must-not-be-created")
        );
        runtime.shutdown().await.unwrap();
    }
}
