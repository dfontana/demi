//! Public Runtime regression: a valid fork can inherit an exactly stopped proposal.
use async_trait::async_trait;
use demi_core::{
    conversation::{ActivationMode, BranchInput},
    native::NativeToolResult,
    native_policy::{NativeAccess, NativeStop, NativeTaskHost, NativeTool, NativeToolDispatch},
    *,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::Semaphore;

struct Probe {
    root: String,
    root_turns: AtomicUsize,
    requests: Mutex<Vec<ProviderRequest>>,
    summaries: AtomicUsize,
}
#[async_trait]
impl Provider for Probe {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "ancestor".into(),
        })
    }
    async fn summarize(
        &self,
        _: Work,
        request: ProviderRequest,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<ProviderResponse, ProviderFailure> {
        assert!(valid_context(&request.context));
        assert!(request.tools.is_empty());
        assert!(
            request
                .context
                .iter()
                .any(|m| m.text.contains("Stopped-task evidence"))
        );
        self.summaries.fetch_add(1, Ordering::SeqCst);
        Ok(ProviderResponse{text:"The original task was explicitly stopped; its question was not completed, old effects remain uncertain, and the new branch continues independently. Inspect the immutable original evidence.".into(),tool_calls:vec![],response_id:None,usage:ProviderUsage{input_tokens:Some(300),output_tokens:Some(40),total_tokens:Some(340)}})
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
        assert!(valid_context(&request.context));
        self.requests.lock().unwrap().push(request);
        let call = if w.agent.id == self.root {
            match self.root_turns.fetch_add(1, Ordering::SeqCst) {
                0 => Some((
                    "delegate_task",
                    r#"{"tasks":[{"name":"one","prompt":"gated one"},{"name":"two","prompt":"gated two"}]}"#,
                )),
                1 => Some(("request_input", r#"{"question":"Stop this question"}"#)),
                _ => panic!("old source must never resume"),
            }
        } else if w.agent.parent_id.is_some() {
            Some(("effect", "{}"))
        } else {
            None
        };
        let response = ProviderResponse {
            text: "answer".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: call
                .into_iter()
                .map(|(name, args)| ProposedToolCall {
                    id: format!("{}:{}", w.agent.id, name),
                    name: name.into(),
                    arguments_json: args.into(),
                })
                .collect(),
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
        Ok(NativeToolResult::Output("{\"observed\":true}".into()))
    }
}
async fn until(mut test: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !test().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
async fn old_rows(path: &std::path::Path, root: &str) -> String {
    let db = tokio_rusqlite::Connection::open(path).await.unwrap();
    let root = root.to_owned();
    let out=db.call(move |db| db.query_row("SELECT json_array((SELECT json_group_array(json_array(m.id,m.agent_id,m.role,m.content,o.branch_id,o.task_epoch,o.task_attempt,o.generation,o.run_id)) FROM messages m JOIN message_origins o ON o.message_id=m.id WHERE m.agent_id=?1),(SELECT json_group_array(json_array(task_epoch,task_attempt,run_id,generation,status,text)) FROM task_results WHERE agent_id=?1),(SELECT json_group_array(json_array(id,run_id,intent,state,evidence)) FROM invocations WHERE agent_id=?1))",[root],|r|r.get::<_,String>(0))).await.unwrap();
    db.close().await.unwrap();
    out
}
#[tokio::test]
async fn fork_before_second_stop_notice_accepts_one_fresh_turn_without_replaying_ancestor() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("owned.db");
    let store = Store::open(&path).await.unwrap();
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
    let policy = store
        .native_policy(
            &root,
            vec![NativeTool {
                access: NativeAccess::Work,
                definition: ToolDefinition {
                    name: "effect".into(),
                    description: "fake gated effect".into(),
                    parameters_json: r#"{"type":"object"}"#.into(),
                },
            }],
            tasks::TaskExecution {
                cwd: "/fake/cwd".into(),
            },
        )
        .await
        .unwrap();
    let host = Arc::new(Host {
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
        calls: AtomicUsize::new(0),
    });
    let provider = Arc::new(Probe {
        root: root.clone(),
        root_turns: AtomicUsize::new(0),
        requests: Mutex::new(vec![]),
        summaries: AtomicUsize::new(0),
    });
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider.clone(),
        RuntimeConfig::default(),
        policy.clone(),
        host.clone(),
    )
    .await
    .unwrap();
    let client = store.local_client();
    let original = client.conversation(&root).await.unwrap();
    client
        .submit_branch_input(
            "start",
            original.token.clone(),
            BranchInput::Send {
                target_id: root.clone(),
                text: "delegate two and ask".into(),
            },
        )
        .await
        .unwrap();
    policy.activate();
    tokio::time::timeout(Duration::from_secs(5), host.entered.acquire_many(2))
        .await
        .unwrap()
        .unwrap()
        .forget();
    until(async || store.snapshot(&root).await.unwrap().agent.state == AgentState::WaitingInput)
        .await;
    client
        .activate_conversation(
            "stop",
            original.token.clone(),
            &original.token.branch_id,
            ActivationMode::Stop,
        )
        .await
        .unwrap();
    assert_eq!(store.progress_conversation_activation().await.unwrap(), 0);
    host.release.add_permits(2);
    until(async || client.conversation(&root).await.unwrap().pending.is_none()).await;
    let stopped = store.snapshot(&root).await.unwrap();
    let proposal = stopped
        .messages
        .iter()
        .position(|m| m.role == "assistant_calls" && m.content.contains("request_input"))
        .unwrap();
    let notices: Vec<_> = stopped.messages[proposal + 1..]
        .iter()
        .filter(|m| m.role == "user")
        .collect();
    assert_eq!(notices.len(), 2);
    let preserved = old_rows(&path, &root).await;
    let calls = provider.requests.lock().unwrap().len();
    assert_eq!(calls, 4);
    let view = client.conversation(&root).await.unwrap();
    let fork = client
        .fork_conversation("fork", &view.token.branch_id, notices[1].id)
        .await
        .unwrap()
        .agent_id;
    let branch = client.snapshot(&fork).await.unwrap().branch_id.unwrap();
    client
        .activate_conversation("activate", view.token, &branch, ActivationMode::Wait)
        .await
        .unwrap();
    until(async || client.conversation(&root).await.unwrap().token.branch_id == branch).await;
    assert_eq!(provider.requests.lock().unwrap().len(), calls);
    let view = client.conversation(&root).await.unwrap();
    client
        .submit_branch_input(
            "fresh",
            view.token,
            BranchInput::Send {
                target_id: fork.clone(),
                text: "fresh branch only".into(),
            },
        )
        .await
        .unwrap();
    policy.activate();
    until(async || store.snapshot(&fork).await.unwrap().agent.state == AgentState::Idle).await;
    assert_eq!(old_rows(&path, &root).await, preserved);
    assert_eq!(host.calls.load(Ordering::SeqCst), 2);
    {
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), calls + 1);
        let fresh = requests.last().unwrap();
        assert!(
            fresh
                .context
                .iter()
                .any(|m| m.text.contains("Stopped-task evidence"))
        );
        assert!(
            fresh
                .context
                .iter()
                .any(|m| m.text.contains("fresh branch only"))
        );
        let pairs: Vec<_> = fresh
            .context
            .windows(2)
            .filter(|m| m[0].role == ContextRole::AssistantCalls)
            .collect();
        assert_eq!(pairs.len(), 1);
        let call: ProviderResponse = serde_json::from_str(&pairs[0][0].text).unwrap();
        let result: ToolResult = serde_json::from_str(&pairs[0][1].text).unwrap();
        assert_eq!(call.tool_calls[0].id, result.call_id);
        assert_eq!(call.tool_calls[0].name, "delegate_task");
        assert_eq!(
            fresh
                .context
                .iter()
                .filter(|m| m.role == ContextRole::ToolResult)
                .count(),
            1
        );
    }
    // The same proven ancestral proposal can be summarized without inventing a
    // ToolResult or changing its source identity. The latest fresh exchange stays
    // verbatim, and maintenance never calls the ordinary turn/effect again.
    let token = client.conversation(&root).await.unwrap().token;
    client
        .compact_conversation(
            "compact-stopped-source",
            token,
            &fork,
            "Preserve exact Stop uncertainty and the fresh task",
        )
        .await
        .unwrap();
    until(async || store.snapshot(&fork).await.unwrap().agent.state == AgentState::Idle).await;
    let summary = store
        .selected_context_summary(&fork)
        .await
        .unwrap()
        .unwrap();
    assert!(
        summary
            .basis
            .source_ids
            .contains(&stopped.messages[proposal].id)
    );
    assert_eq!(provider.summaries.load(Ordering::SeqCst), 1);
    assert_eq!(provider.requests.lock().unwrap().len(), calls + 1);
    assert_eq!(host.calls.load(Ordering::SeqCst), 2);
    assert_eq!(old_rows(&path, &root).await, preserved);
    let db = tokio_rusqlite::Connection::open(&path).await.unwrap();
    db.call(move |db| -> tokio_rusqlite::rusqlite::Result<()> {
        assert_eq!(
            db.query_row::<i64, _, _>("SELECT task_epoch FROM agents WHERE id=?1", [root], |r| r
                .get(0))?,
            1
        );
        Ok(())
    })
    .await
    .unwrap();
    db.close().await.unwrap();
    runtime.shutdown().await.unwrap();
}
