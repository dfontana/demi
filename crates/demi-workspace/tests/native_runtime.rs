#![cfg(target_os = "linux")]

use async_trait::async_trait;
use demi_core::{
    AgentState, Command, ContextRole, EffectClass, InvocationState, ProposedToolCall, Provider,
    ProviderErrorKind, ProviderFailure, ProviderProgress, ProviderRequest, ProviderResponse,
    ProviderSelection, ProviderUsage, Runtime, RuntimeConfig, Store, ToolResult, TurnOutcome,
    TurnResult, Work,
};
use demi_workspace::{Workspace, host::NativeReadHost, readonly::ReadOnly};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::broadcast,
    time::{sleep, timeout},
};

const SCOPE: &str = "workspace-scope";
const SOURCE_SECRET: &str = "synthetic-workspace-key-do-not-leak";
const PROTECTED_DATA: &str = "PROTECTED_FILE_SENTINEL_DO_NOT_LEAK";
const OUTSIDE_DATA: &str = "OUTSIDE_FILE_SENTINEL_DO_NOT_LEAK";
const GITIGNORE_DENIED_DATA: &str = "GITIGNORE_FILE_SENTINEL_DO_NOT_LEAK";

#[derive(Default)]
struct ProviderObservations {
    requests: Mutex<Vec<ProviderRequest>>,
    steps: Mutex<HashMap<String, usize>>,
}

struct NativeFixtureProvider {
    root_id: String,
    child_id: String,
    observations: Arc<ProviderObservations>,
    registered: bool,
    root_rounds: usize,
}

impl NativeFixtureProvider {
    fn response(text: &str, tool_calls: Vec<ProposedToolCall>) -> TurnResult {
        let response = ProviderResponse {
            text: text.into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls,
        };
        TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        }
    }

    fn call(id: &str, name: &str, arguments: Value) -> ProposedToolCall {
        ProposedToolCall {
            id: id.into(),
            name: name.into(),
            arguments_json: arguments.to_string(),
        }
    }

    fn next_call(&self, agent_id: &str, step: usize) -> Option<ProposedToolCall> {
        if agent_id == self.root_id {
            Some(match step {
                0 => Self::call(
                    "root-read-1",
                    "read_file",
                    json!({"path":"src/lib.rs","max_bytes":1024}),
                ),
                1 => Self::call(
                    "root-list-1",
                    "list_files",
                    json!({"path":"","max_depth":2}),
                ),
                2 => Self::call(
                    "root-search-1",
                    "search",
                    json!({"path":"","query":"needle","max_depth":2,"max_hits":4}),
                ),
                3 => Self::call(
                    "root-scope-injection-1",
                    "read_file",
                    json!({"path":"src/lib.rs","max_bytes":1024,"scope":"forged-scope"}),
                ),
                4 => Self::call(
                    "root-protected-1",
                    "read_file",
                    json!({"path":".env","max_bytes":1024}),
                ),
                5 => Self::call(
                    "root-outside-1",
                    "read_file",
                    json!({"path":"../outside.txt","max_bytes":1024}),
                ),
                6 if self.registered => Self::call(
                    "root-gitignored-1",
                    "read_file",
                    json!({"path":"blocked/sentinel.txt","max_bytes":1024}),
                ),
                _ => return None,
            })
        } else if agent_id == self.child_id {
            match step {
                // The first proposal is made without a workspace grant and must be paired
                // with a denial without reaching the adapter.
                0 => Some(Self::call(
                    "child-ungranted-1",
                    "read_file",
                    json!({"path":"src/lib.rs","max_bytes":1024}),
                )),
                // Allow the denied attempt to finish before the owner explicitly grants access.
                1 => None,
                2 => Some(Self::call(
                    "child-granted-1",
                    "read_file",
                    json!({"path":"src/lib.rs","max_bytes":1024}),
                )),
                _ => None,
            }
        } else {
            None
        }
    }
}

#[async_trait]
impl Provider for NativeFixtureProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "native-runtime-fixture".into(),
            model: "offline".into(),
        })
    }

    async fn turn(&self, _work: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("native runtime fixture requires the projected provider request")
    }

    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        _progress: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let Some(request) = request else {
            return Err(ProviderFailure::new(ProviderErrorKind::InvalidRequest));
        };
        self.observations
            .requests
            .lock()
            .expect("request observations lock")
            .push(request);
        let step = {
            let mut steps = self.observations.steps.lock().expect("provider step lock");
            let step = steps.entry(work.agent.id.clone()).or_default();
            let current = *step;
            *step += 1;
            current
        };
        if work.agent.id == self.child_id && step == 1 {
            // Keep the child-completion notification out of the middle of the root's
            // assistant-call/tool-result pair; the child remains ungranted either way.
            let root_id = self.root_id.clone();
            let root_rounds = self.root_rounds;
            let observations = self.observations.clone();
            if timeout(Duration::from_secs(6), async move {
                loop {
                    let root_finished = observations
                        .steps
                        .lock()
                        .expect("provider step lock")
                        .get(&root_id)
                        .is_some_and(|step| *step >= root_rounds);
                    if root_finished {
                        break;
                    }
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .is_err()
            {
                return Err(ProviderFailure::new(ProviderErrorKind::Deadline));
            }
        }
        let calls = self.next_call(&work.agent.id, step).into_iter().collect();
        Ok(Self::response("fixture turn complete", calls))
    }
}

fn create_workspace(root: &Path, outside: &Path) {
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/lib.rs"),
        format!("pub fn needle() {{}}\nTOKEN={SOURCE_SECRET}\n"),
    )
    .unwrap();
    fs::write(root.join(".env"), PROTECTED_DATA).unwrap();
    fs::write(outside, OUTSIDE_DATA).unwrap();
}

fn tool_result_ids(messages: &[demi_core::Message]) -> (Vec<String>, HashMap<String, ToolResult>) {
    let mut calls = Vec::new();
    let mut results = HashMap::new();
    for message in messages {
        match message.role.as_str() {
            "assistant_calls" => {
                let response: ProviderResponse = serde_json::from_str(&message.content).unwrap();
                calls.extend(response.tool_calls.into_iter().map(|call| call.id));
            }
            "tool_result" => {
                let result: ToolResult = serde_json::from_str(&message.content).unwrap();
                results.insert(result.call_id.clone(), result);
            }
            _ => {}
        }
    }
    (calls, results)
}

fn assert_native_reply_invocation_id(result: &ToolResult, invocations: &[demi_core::Invocation]) {
    let wrapper: Value = serde_json::from_str(&result.text).unwrap();
    let host_id = wrapper["data"]["invocation_id"]
        .as_str()
        .expect("successful native reply includes its host invocation ID");
    let invocation = invocations
        .iter()
        .find(|entry| entry.intent.id == host_id)
        .expect("reply invocation ID exists in the durable invocation ledger");
    assert_eq!(host_id, format!("native:{}", invocation.intent.run_id));
    assert_ne!(host_id, result.call_id.as_str());
}

fn result_in_provider_context(
    requests: &[ProviderRequest],
    agent_id: &str,
    call_id: &str,
) -> Option<String> {
    requests
        .iter()
        .filter(|request| request.agent_id == agent_id)
        .flat_map(|request| request.context.iter())
        .filter(|message| message.role == ContextRole::ToolResult)
        .find_map(|message| {
            let result: ToolResult = serde_json::from_str(&message.text).ok()?;
            (result.call_id == call_id).then_some(result.text)
        })
}

async fn wait_until_quiet(
    store: &Store,
    root_id: &str,
    child_id: &str,
    observations: &ProviderObservations,
    min_root_requests: usize,
    min_child_requests: usize,
) {
    let completed = timeout(Duration::from_secs(8), async {
        loop {
            let root_idle = store.snapshot(root_id).await.unwrap().agent.state == AgentState::Idle;
            let child_idle =
                store.snapshot(child_id).await.unwrap().agent.state == AgentState::Idle;
            let (root_requests, child_requests) = {
                let requests = observations
                    .requests
                    .lock()
                    .expect("request observations lock");
                (
                    requests
                        .iter()
                        .filter(|request| request.agent_id == root_id)
                        .count(),
                    requests
                        .iter()
                        .filter(|request| request.agent_id == child_id)
                        .count(),
                )
            };
            if root_idle
                && child_idle
                && root_requests >= min_root_requests
                && child_requests >= min_child_requests
            {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    if completed.is_err() {
        let root = store.snapshot(root_id).await.unwrap();
        let child = store.snapshot(child_id).await.unwrap();
        let requests = observations.requests.lock().unwrap();
        panic!(
            "runtime did not finish: root={:?} child={:?}; root requests={} child requests={}; root messages={:?}; child messages={:?}",
            root.agent.state,
            child.agent.state,
            requests
                .iter()
                .filter(|request| request.agent_id == root_id)
                .count(),
            requests
                .iter()
                .filter(|request| request.agent_id == child_id)
                .count(),
            root.messages
                .iter()
                .map(|message| (&message.role, &message.content))
                .collect::<Vec<_>>(),
            child
                .messages
                .iter()
                .map(|message| (&message.role, &message.content))
                .collect::<Vec<_>>(),
        );
    }
}

#[tokio::test]
async fn native_reads_are_granted_confined_audited_and_paired_end_to_end() {
    native_reads_end_to_end(false).await;
}

#[tokio::test]
async fn registered_native_reads_use_persisted_grants_and_exact_result_pairs() {
    native_reads_end_to_end(true).await;
}

struct LargeResultProvider {
    calls: Vec<ProposedToolCall>,
    requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl Provider for LargeResultProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "offline".into(),
            model: "budget-fixture".into(),
        })
    }

    async fn turn(&self, _work: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("fixture requires typed context")
    }

    async fn turn_request(
        &self,
        _work: Work,
        request: Option<ProviderRequest>,
        _progress: broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let mut requests = self.requests.lock().unwrap();
        let call = self.calls.get(requests.len()).cloned();
        requests.push(request.expect("selected fixture receives projected context"));
        Ok(NativeFixtureProvider::response(
            "fixture response",
            call.into_iter().collect(),
        ))
    }
}

#[tokio::test]
async fn registered_large_read_list_search_results_reach_provider_and_survive_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    fs::create_dir_all(root.join("files")).unwrap();
    let content = "let x = \"é\\\\\";\n".repeat(500);
    fs::write(root.join("large.rs"), &content).unwrap();
    let line = format!("needle {}", "x".repeat(100));
    let paths: Vec<_> = (0..40)
        .map(|i| format!("files/{i:02}-{}.rs", "a".repeat(100)))
        .collect();
    for path in &paths {
        fs::write(root.join(path), &line).unwrap();
    }
    let database = temp.path().join("state.sqlite");
    let store = Store::open(&database).await.unwrap();
    let registration = demi_workspace::registration::register(&store, &root, vec![])
        .await
        .unwrap();
    let agent = store
        .execute(
            "root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    demi_workspace::registration::grant(&store, &agent, &registration.scope)
        .await
        .unwrap();
    let host = demi_workspace::registration::read_host(&store, &registration.scope)
        .await
        .unwrap();
    let ids: Vec<_> = ["r", "l", "s"].into_iter().map(|s| s.repeat(128)).collect();
    let provider = Arc::new(LargeResultProvider {
        calls: vec![
            NativeFixtureProvider::call(
                &ids[0],
                "read_file",
                json!({"path":"large.rs","max_bytes":16384}),
            ),
            NativeFixtureProvider::call(
                &ids[1],
                "list_files",
                json!({"path":"files","max_depth":0}),
            ),
            NativeFixtureProvider::call(
                &ids[2],
                "search",
                json!({"path":"files","query":"needle","max_depth":0,"max_hits":64}),
            ),
        ],
        requests: Mutex::new(vec![]),
    });
    store
        .execute(
            "task",
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "inspect fixture".into(),
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_tools(
        store.clone(),
        provider.clone(),
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(5),
        },
        Arc::new(host),
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(8), async {
        loop {
            let state = store.snapshot(&agent).await.unwrap().agent.state;
            assert_ne!(state, AgentState::NeedsAttention);
            if state == AgentState::Idle {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    runtime.shutdown().await.unwrap();
    drop(store);
    let store = timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(store) = Store::open(&database).await {
                break store;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let messages = store.snapshot(&agent).await.unwrap().messages;
    let (calls, results) = tool_result_ids(&messages);
    assert_eq!(calls, ids);
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    for (index, id) in ids.iter().enumerate() {
        let request = &requests[index + 1];
        assert!(demi_core::provider::valid_context(&request.context));
        let pair = request
            .context
            .windows(2)
            .find(|pair| {
                pair[0].role == ContextRole::AssistantCalls
                    && pair[1].role == ContextRole::ToolResult
                    && serde_json::from_str::<ToolResult>(&pair[1].text)
                        .unwrap()
                        .call_id
                        == *id
            })
            .unwrap();
        let proposal: ProviderResponse = serde_json::from_str(&pair[0].text).unwrap();
        assert_eq!(proposal.tool_calls[0].id, *id);
        let result: ToolResult = serde_json::from_str(&pair[1].text).unwrap();
        assert_eq!(result, results[id]);
        assert!(pair[1].text.len() > 4096, "exercise the former hidden cap");
        let wrapped: Value = serde_json::from_str(&result.text).unwrap();
        assert_eq!(wrapped["untrusted"], true);
        assert_eq!(wrapped["data"]["untrusted"], true);
        let data = &wrapped["data"]["data"];
        match index {
            0 => assert_eq!(data["text"], content),
            1 => assert_eq!(data["paths"], json!(paths)),
            2 => {
                let hits = data["hits"].as_array().unwrap();
                assert_eq!(hits.len(), paths.len());
                for (hit, path) in hits.iter().zip(&paths) {
                    assert_eq!(hit, &json!({"path":path,"line":1,"text":line}));
                }
                assert_eq!(data["skipped_files"], 0);
            }
            _ => unreachable!(),
        }
    }
}

async fn native_reads_end_to_end(registered: bool) {
    let temp = tempfile::tempdir().unwrap();
    let workspace_root = temp.path().join("workspace");
    let outside_file = temp.path().join("outside.txt");
    let database = temp.path().join("state.sqlite");
    create_workspace(&workspace_root, &outside_file);
    if registered {
        fs::write(workspace_root.join(".gitignore"), "*.txt\nblocked/\n").unwrap();
        fs::write(workspace_root.join("src/.gitignore"), "!allowed.txt\n").unwrap();
        fs::write(
            workspace_root.join("src/allowed.txt"),
            "needle allowed by nested negation\n",
        )
        .unwrap();
        fs::create_dir_all(workspace_root.join("blocked")).unwrap();
        fs::write(workspace_root.join("blocked/.gitignore"), "!sentinel.txt\n").unwrap();
        fs::write(
            workspace_root.join("blocked/sentinel.txt"),
            format!("needle {GITIGNORE_DENIED_DATA}\n"),
        )
        .unwrap();
    }

    let store = Store::open(&database).await.unwrap();
    let (scope, host) = if registered {
        let registration = demi_workspace::registration::register(&store, &workspace_root, vec![])
            .await
            .unwrap();
        let host = demi_workspace::registration::read_host(&store, &registration.scope)
            .await
            .unwrap();
        (registration.scope, Arc::new(host))
    } else {
        let read_only = ReadOnly::new(
            Workspace::open(&workspace_root).unwrap(),
            Vec::new(),
            vec![SOURCE_SECRET.into()],
        )
        .unwrap();
        (
            SCOPE.to_owned(),
            Arc::new(NativeReadHost::new(SCOPE, read_only).unwrap()),
        )
    };
    let root_id = store
        .execute(
            "create-root",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let child_id = store
        .execute(
            "spawn-child",
            Command::Spawn {
                parent_id: root_id.clone(),
                name: "child".into(),
                prompt: "inspect the fixture workspace".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    if registered {
        demi_workspace::registration::grant(&store, &root_id, &scope)
            .await
            .unwrap();
    } else {
        store
            .set_workspace_grant(&root_id, Some(&scope))
            .await
            .unwrap();
    }
    // Deliberately do not inherit the root grant to the child.
    store
        .execute(
            "start-root",
            Command::Send {
                target_id: root_id.clone(),
                source_id: None,
                text: "inspect the fixture workspace".into(),
            },
        )
        .await
        .unwrap();

    let expected_root_rounds = if registered { 8 } else { 7 };
    let observations = Arc::new(ProviderObservations::default());
    let provider = Arc::new(NativeFixtureProvider {
        root_id: root_id.clone(),
        child_id: child_id.clone(),
        observations: observations.clone(),
        registered,
        root_rounds: expected_root_rounds,
    });
    let runtime = Runtime::start_with_tools(
        store.clone(),
        provider,
        RuntimeConfig {
            max_workers: 2,
            poll_interval: Duration::from_millis(5),
        },
        host,
    )
    .await
    .unwrap();

    // Root performs read/list/search, then exercises malformed authority injection and both
    // protected and outside paths. Registered coverage also probes a gitignored file beneath an
    // ignored parent. The child first receives a paired grant denial.
    wait_until_quiet(
        &store,
        &root_id,
        &child_id,
        &observations,
        expected_root_rounds,
        2,
    )
    .await;
    if registered {
        demi_workspace::registration::grant(&store, &child_id, &scope)
            .await
            .unwrap();
    } else {
        store
            .set_workspace_grant(&child_id, Some(&scope))
            .await
            .unwrap();
    }
    store
        .execute(
            "owner-grants-child-task",
            Command::Send {
                target_id: child_id.clone(),
                source_id: None,
                text: "owner granted workspace access; read the source".into(),
            },
        )
        .await
        .unwrap();
    wait_until_quiet(
        &store,
        &root_id,
        &child_id,
        &observations,
        expected_root_rounds,
        4,
    )
    .await;
    runtime.shutdown().await.unwrap();

    // Close and reopen the database to prove the invocation ledger and exact tool pairs are
    // persisted, not merely present in the in-memory supervisor state.
    drop(store);
    let store = timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(store) = Store::open(&database).await {
                break store;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("database lock was not released after runtime shutdown");

    let root_messages = store.snapshot(&root_id).await.unwrap().messages;
    let child_messages = store.snapshot(&child_id).await.unwrap().messages;
    for messages in [&root_messages, &child_messages] {
        let (calls, results) = tool_result_ids(messages);
        let result_ids: Vec<_> = messages
            .iter()
            .filter(|message| message.role == "tool_result")
            .map(|message| {
                serde_json::from_str::<ToolResult>(&message.content)
                    .unwrap()
                    .call_id
            })
            .collect();
        assert_eq!(
            calls, result_ids,
            "every tool call has its exact paired result"
        );
        assert_eq!(calls.len(), results.len());
    }

    let root_results = tool_result_ids(&root_messages).1;
    let child_results = tool_result_ids(&child_messages).1;
    let expected_root_tool_calls = if registered { 7 } else { 6 };
    assert_eq!(root_results.len(), expected_root_tool_calls);
    assert_eq!(child_results.len(), 2);
    for call_id in ["root-read-1", "root-list-1", "root-search-1"] {
        assert!(
            root_results.contains_key(call_id),
            "missing result for {call_id}"
        );
        let wrapped: Value = serde_json::from_str(&root_results[call_id].text).unwrap();
        assert!(wrapped["untrusted"].as_bool().unwrap());
    }
    let expected_visible_paths = if registered {
        vec!["src/allowed.txt", "src/lib.rs"]
    } else {
        vec!["src/lib.rs"]
    };
    let listed: Value = serde_json::from_str(&root_results["root-list-1"].text).unwrap();
    assert_eq!(
        listed["data"]["data"]["paths"],
        json!(expected_visible_paths),
        "listing filters ignored files and never exposes .gitignore files"
    );
    let searched: Value = serde_json::from_str(&root_results["root-search-1"].text).unwrap();
    let expected_search_hits = if registered {
        json!([
            {"path":"src/allowed.txt","line":1,"text":"needle allowed by nested negation"},
            {"path":"src/lib.rs","line":1,"text":"pub fn needle() {}"}
        ])
    } else {
        json!([{"path":"src/lib.rs","line":1,"text":"pub fn needle() {}"}])
    };
    assert_eq!(
        searched["data"]["data"]["hits"], expected_search_hits,
        "search honors nested negation while pruning ignored parents"
    );
    assert_eq!(searched["data"]["data"]["skipped_files"], 0);
    assert_eq!(
        serde_json::from_str::<Value>(&root_results["root-scope-injection-1"].text).unwrap()["error"],
        "invalid_arguments"
    );
    for call_id in ["root-protected-1", "root-outside-1", "child-ungranted-1"] {
        let result = if call_id.starts_with("child-") {
            &child_results[call_id]
        } else {
            &root_results[call_id]
        };
        assert_eq!(
            serde_json::from_str::<Value>(&result.text).unwrap()["error"],
            "denied"
        );
    }
    if registered {
        assert_eq!(
            serde_json::from_str::<Value>(&root_results["root-gitignored-1"].text).unwrap()["error"],
            "denied"
        );
    }

    let observations = observations.requests.lock().unwrap().clone();
    let root_requests: Vec<_> = observations
        .iter()
        .filter(|request| request.agent_id == root_id)
        .collect();
    let child_requests: Vec<_> = observations
        .iter()
        .filter(|request| request.agent_id == child_id)
        .collect();
    assert_eq!(
        root_requests.len(),
        expected_root_rounds,
        "failures must not stop the supervisor"
    );
    assert_eq!(child_requests.len(), 4);
    let root_tools: Vec<_> = root_requests[0]
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    for expected in ["read_file", "list_files", "search"] {
        assert!(root_tools.contains(&expected));
    }
    assert!(
        !child_requests[0]
            .tools
            .iter()
            .any(|tool| tool.name == "read_file"),
        "a child must not inherit the root's read grant"
    );
    assert!(
        child_requests[2]
            .tools
            .iter()
            .any(|tool| tool.name == "read_file")
    );

    let read_context = result_in_provider_context(&observations, &root_id, "root-read-1")
        .expect("sanitized read result should be sent back to the provider");
    let wrapped: Value = serde_json::from_str(&read_context).unwrap();
    assert!(wrapped["untrusted"].as_bool().unwrap());
    assert!(wrapped["data"]["untrusted"].as_bool().unwrap());
    let read_text = wrapped["data"]["data"]["text"].as_str().unwrap();
    assert!(read_text.contains("needle"));
    assert!(read_text.contains("REDACTED"));
    assert!(!read_text.contains(SOURCE_SECRET));
    let child_read = result_in_provider_context(&observations, &child_id, "child-granted-1")
        .expect("owner-granted child result should reach provider context");
    assert!(
        serde_json::from_str::<Value>(&child_read).unwrap()["untrusted"]
            .as_bool()
            .unwrap()
    );
    for call_id in [
        "root-scope-injection-1",
        "root-protected-1",
        "root-outside-1",
        "child-ungranted-1",
    ] {
        assert!(
            result_in_provider_context(&observations, &root_id, call_id).is_some()
                || (call_id.starts_with("child-")
                    && result_in_provider_context(&observations, &child_id, call_id).is_some()),
            "paired failure {call_id} should be present in later provider context"
        );
    }
    if registered {
        assert!(
            result_in_provider_context(&observations, &root_id, "root-gitignored-1").is_some(),
            "gitignore denial should be paired in provider context"
        );
    }

    let all_provider_data = serde_json::to_string(&observations).unwrap();
    let all_transcript_data = serde_json::to_string(&[root_messages, child_messages]).unwrap();
    for denied_data in [
        SOURCE_SECRET,
        PROTECTED_DATA,
        OUTSIDE_DATA,
        GITIGNORE_DENIED_DATA,
    ] {
        assert!(!all_provider_data.contains(denied_data));
        assert!(!all_transcript_data.contains(denied_data));
    }

    let root_invocations = store.invocations(&root_id, 0, 100).await.unwrap();
    let child_invocations = store.invocations(&child_id, 0, 100).await.unwrap();
    let root_native: Vec<_> = root_invocations
        .iter()
        .filter(|entry| entry.intent.class == EffectClass::ReadOnly)
        .collect();
    let child_native: Vec<_> = child_invocations
        .iter()
        .filter(|entry| entry.intent.class == EffectClass::ReadOnly)
        .collect();
    for call_id in ["root-read-1", "root-list-1", "root-search-1"] {
        assert_native_reply_invocation_id(&root_results[call_id], &root_invocations);
    }
    assert_native_reply_invocation_id(&child_results["child-granted-1"], &child_invocations);
    if registered {
        let ignored_invocation = root_native
            .iter()
            .find(|entry| {
                entry
                    .native_call
                    .as_ref()
                    .is_some_and(|call| call.call_id == "root-gitignored-1")
            })
            .expect("gitignored read is recorded in the reopened native ledger");
        assert_eq!(ignored_invocation.state, InvocationState::Succeeded);
        let outcome = ignored_invocation.native_call.as_ref().unwrap();
        assert_eq!(outcome.status, "error");
        assert_eq!(outcome.error.as_deref(), Some("denied"));
    }
    assert_eq!(root_native.len(), expected_root_tool_calls);
    for (target, count) in [
        ("read_file", if registered { 5 } else { 4 }),
        ("list_files", 1),
        ("search", 1),
    ] {
        assert_eq!(
            root_native
                .iter()
                .filter(|entry| entry.intent.target == target)
                .count(),
            count,
            "durable native invocation target {target}"
        );
    }
    assert_eq!(
        root_native
            .iter()
            .filter(|entry| entry.state == InvocationState::Succeeded)
            .count(),
        if registered { 6 } else { 5 }
    );
    assert_eq!(
        root_native
            .iter()
            .filter(|entry| entry.state == InvocationState::NotStarted)
            .count(),
        1,
        "scope injection is rejected before host dispatch"
    );
    assert_eq!(child_native.len(), 2);
    assert_eq!(
        child_native
            .iter()
            .filter(|entry| entry.state == InvocationState::NotStarted)
            .count(),
        1,
        "ungranted child receives a durable denial without host dispatch"
    );
    assert_eq!(
        child_native
            .iter()
            .filter(|entry| entry.state == InvocationState::Succeeded)
            .count(),
        1,
        "the owner-granted child can read through the same confined host"
    );
    assert!(
        child_native
            .iter()
            .any(|entry| entry.intent.scope == "ungranted")
    );
    assert!(child_native.iter().any(|entry| entry.intent.scope == scope));
    if registered {
        assert_eq!(store.native_tools(&root_id).await.unwrap().len(), 3);
        assert!(
            demi_workspace::registration::read_host(&store, &scope)
                .await
                .is_ok()
        );
        store.revoke_registered_workspace(&root_id).await.unwrap();
        assert!(store.native_tools(&root_id).await.unwrap().is_empty());
    }
}
