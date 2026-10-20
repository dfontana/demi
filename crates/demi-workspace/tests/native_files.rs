use async_trait::async_trait;
use demi_core::{
    AgentState, Command, Provider, ProviderErrorKind, ProviderFailure, ProviderProgress,
    ProviderRequest, ProviderResponse, ProviderSelection, ProviderUsage, Runtime, RuntimeConfig,
    Store, TurnOutcome, TurnResult, Work,
    native::NativeToolResult,
    native_policy::{NativeStop, NativeTaskHost, NativeToolDispatch},
};
use demi_workspace::{
    native_files::{NativeFileHost, tool_definitions},
    native_tools::OrdinaryNativeHost,
};
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, oneshot},
    time::{sleep, timeout},
};

struct ScriptProvider {
    calls: Vec<Option<(&'static str, Value)>>,
    index: AtomicUsize,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl ScriptProvider {
    fn new(calls: Vec<Option<(&'static str, Value)>>) -> Self {
        Self {
            calls,
            index: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn response(call: Option<(&'static str, Value)>, id: usize) -> TurnResult {
        let tool_calls = call
            .map(|(name, arguments)| demi_core::ProposedToolCall {
                id: format!("file-call-{id}"),
                name: name.into(),
                arguments_json: arguments.to_string(),
            })
            .into_iter()
            .collect();
        let response = ProviderResponse {
            text: "offline native file fixture".into(),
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
}

#[async_trait]
impl Provider for ScriptProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "offline-native-files".into(),
            model: "fixture".into(),
        })
    }

    async fn turn(&self, _work: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("fixture requires the projected provider request")
    }

    async fn turn_request(
        &self,
        _work: Work,
        request: Option<ProviderRequest>,
        _progress: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let Some(request) = request else {
            return Err(ProviderFailure::new(ProviderErrorKind::InvalidRequest));
        };
        self.requests.lock().unwrap().push(request);
        let index = self.index.fetch_add(1, Ordering::SeqCst);
        Ok(Self::response(
            self.calls.get(index).cloned().flatten(),
            index,
        ))
    }
}

fn call(name: &'static str, arguments: Value) -> Option<(&'static str, Value)> {
    Some((name, arguments))
}

async fn wait_for_state(store: &Store, agent: &str, expected: AgentState) {
    let result = timeout(Duration::from_secs(8), async {
        loop {
            if store.snapshot(agent).await.unwrap().agent.state == expected {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    if result.is_err() {
        let snapshot = store.snapshot(agent).await.unwrap();
        panic!(
            "runtime did not reach {expected:?}: state={:?}, messages={:?}, invocations={:?}",
            snapshot.agent.state,
            snapshot
                .messages
                .iter()
                .map(|message| (&message.role, &message.content))
                .collect::<Vec<_>>(),
            store.invocations(agent, 0, 100).await.unwrap(),
        );
    }
}

static TEMP_ID: AtomicUsize = AtomicUsize::new(1);

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        for _ in 0..32 {
            let path = env::temp_dir().join(format!(
                "demi-native-files-it-{}-{}",
                std::process::id(),
                TEMP_ID.fetch_add(1, Ordering::Relaxed),
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create disposable test directory: {error}"),
            }
        }
        panic!("could not allocate disposable test directory");
    }
    fn path(&self) -> &PathBuf {
        &self.0
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn result_pairs(messages: &[demi_core::Message]) -> Vec<(String, Value)> {
    messages
        .iter()
        .filter(|message| message.role == "tool_result")
        .map(|message| {
            let pair: demi_core::ToolResult = serde_json::from_str(&message.content).unwrap();
            (pair.call_id, serde_json::from_str(&pair.text).unwrap())
        })
        .collect()
}

fn payload(results: &[(String, Value)], id: &str) -> Value {
    let wrapper = &results.iter().find(|(call_id, _)| call_id == id).unwrap().1;
    assert_eq!(wrapper["untrusted"], true);
    assert_eq!(wrapper["native_task"], true);
    wrapper["data"].clone()
}

#[tokio::test]
async fn runtime_files_create_edit_read_list_search_binary_empty_large_and_outside_cwd() {
    let temp = Scratch::new();
    let cwd = temp.path().join("assigned-cwd");
    fs::create_dir_all(&cwd).unwrap();
    let outside = temp.path().join("outside.bin");
    let large = vec![b'x'; 20_000];
    fs::write(cwd.join("large.bin"), &large).unwrap();

    let calls = vec![
        call(
            "write_file",
            json!({"path":"nested/deep/file.txt","content":"héllo needle\n","encoding":"utf8"}),
        ),
        call(
            "edit_file",
            json!({"path":"nested/deep/file.txt","expected":"héllo","replacement":"world"}),
        ),
        call(
            "read_file",
            json!({"path":"nested/deep/file.txt","offset":0,"max_bytes":128}),
        ),
        call(
            "write_file",
            json!({"path":outside.to_string_lossy(),"content":"AP8B","encoding":"base64"}),
        ),
        call(
            "read_file",
            json!({"path":outside.to_string_lossy(),"offset":0,"max_bytes":16}),
        ),
        call(
            "write_file",
            json!({"path":"nested/empty","content":"","encoding":"utf8"}),
        ),
        call(
            "read_file",
            json!({"path":"nested/empty","offset":0,"max_bytes":8}),
        ),
        None,
        call(
            "read_file",
            json!({"path":"large.bin","offset":0,"max_bytes":8192}),
        ),
        call(
            "read_file",
            json!({"path":"large.bin","offset":8192,"max_bytes":8192}),
        ),
        call(
            "read_file",
            json!({"path":"large.bin","offset":16384,"max_bytes":8192}),
        ),
        call("list_files", json!({"path":"nested","max_entries":1})),
        call(
            "search_text",
            json!({"path":"nested","query":"world","max_hits":5}),
        ),
        call(
            "edit_file",
            json!({"path":"nested/deep/file.txt","expected":"needle","expected_file":"old stale contents","replacement":"clobber"}),
        ),
        None,
    ];
    let provider = Arc::new(ScriptProvider::new(calls));
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "create",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let policy = store
        .native_policy(
            &root,
            tool_definitions(),
            OrdinaryNativeHost::execution(&cwd).await.unwrap(),
        )
        .await
        .unwrap();
    policy.set_direct_work(true);
    policy.activate();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "edit fixture".into(),
            },
        )
        .await
        .unwrap();
    let host = Arc::new(NativeFileHost::new());
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider.clone(),
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(5),
        },
        policy,
        host,
    )
    .await
    .unwrap();
    wait_for_state(&store, &root, AgentState::Idle).await;
    store
        .execute(
            "continue-large-inspection",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "inspect the rest of the fixture".into(),
            },
        )
        .await
        .unwrap();
    wait_for_state(&store, &root, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();

    assert_eq!(
        fs::read_to_string(cwd.join("nested/deep/file.txt")).unwrap(),
        "world needle\n"
    );
    assert_eq!(fs::read(&outside).unwrap(), [0, 255, 1]);
    assert_eq!(
        fs::metadata(&outside).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::read(cwd.join("nested/empty")).unwrap(), b"");
    let snapshot = store.snapshot(&root).await.unwrap();
    let results = result_pairs(&snapshot.messages);
    assert_eq!(results.len(), 13);
    assert_eq!(payload(&results, "file-call-0")["created"], true);
    assert_eq!(payload(&results, "file-call-0")["mode"], "0600");
    assert_eq!(payload(&results, "file-call-1")["replacements"], 1);
    assert_eq!(
        payload(&results, "file-call-2")["data"]["text"],
        "world needle\n"
    );
    assert_eq!(
        payload(&results, "file-call-4")["data"]["data_base64"],
        "AP8B"
    );
    assert_eq!(payload(&results, "file-call-6")["bytes_returned"], 0);
    for id in ["file-call-8", "file-call-9", "file-call-10"] {
        let output = &results.iter().find(|(call_id, _)| call_id == id).unwrap().1;
        assert!(output.to_string().len() < demi_core::native::MAX_OUTPUT_BYTES);
        assert_eq!(output["data"]["truncated"], id != "file-call-10");
    }
    assert_eq!(payload(&results, "file-call-8")["next_offset"], 8192);
    assert_eq!(payload(&results, "file-call-9")["next_offset"], 16384);
    assert_eq!(payload(&results, "file-call-10")["bytes_returned"], 3616);
    assert_eq!(payload(&results, "file-call-11")["has_more"], true);
    assert_eq!(
        payload(&results, "file-call-12")["hits"][0]["text"],
        "world needle"
    );
    assert_eq!(
        payload(&results, "file-call-13")["error"]["code"],
        "stale_target"
    );
    assert_eq!(payload(&results, "file-call-13")["effect_applied"], false);
    let first_request = provider.requests.lock().unwrap().first().unwrap().clone();
    let offered: Vec<_> = first_request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    for name in [
        "read_file",
        "list_files",
        "search_text",
        "write_file",
        "edit_file",
    ] {
        assert!(offered.contains(&name));
    }
}

#[tokio::test]
async fn emissary_only_receives_inspection_tools_and_nonregular_reads_fail() {
    let temp = Scratch::new();
    let cwd = temp.path().join("cwd");
    fs::create_dir(&cwd).unwrap();
    fs::write(cwd.join("directory"), "not a directory").unwrap();
    let provider = Arc::new(ScriptProvider::new(vec![
        call(
            "write_file",
            json!({"path":"forged","content":"no","encoding":"utf8","scope":"not authority"}),
        ),
        call("list_files", json!({"path":"directory","max_entries":10})),
        None,
    ]));
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "create",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let policy = store
        .native_policy(
            &root,
            tool_definitions(),
            OrdinaryNativeHost::execution(&cwd).await.unwrap(),
        )
        .await
        .unwrap();
    policy.activate();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "inspect".into(),
            },
        )
        .await
        .unwrap();
    let host = Arc::new(NativeFileHost::new());
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider.clone(),
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(5),
        },
        policy,
        host,
    )
    .await
    .unwrap();
    wait_for_state(&store, &root, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    let names: Vec<String> = {
        let requests = provider.requests.lock().unwrap();
        requests[0]
            .tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect()
    };
    assert!(names.iter().any(|name| name == "read_file"));
    assert!(names.iter().any(|name| name == "search_text"));
    assert!(!names.iter().any(|name| name == "write_file"));
    assert!(!names.iter().any(|name| name == "edit_file"));
    let results = result_pairs(&store.snapshot(&root).await.unwrap().messages);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].1["error"], "invalid_arguments");
    assert_eq!(results[1].1["error"], "io");
}

#[tokio::test]
async fn worker_invalid_arguments_are_rejected_before_filesystem_access() {
    let temp = Scratch::new();
    let cwd = temp.path().join("cwd");
    fs::create_dir(&cwd).unwrap();
    let provider = Arc::new(ScriptProvider::new(vec![call(
        "write_file",
        json!({"path":"file","content":"no","encoding":"utf8","scope":"forged"}),
    )]));
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "create",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let policy = store
        .native_policy(
            &root,
            tool_definitions(),
            OrdinaryNativeHost::execution(&cwd).await.unwrap(),
        )
        .await
        .unwrap();
    policy.set_direct_work(true);
    policy.activate();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "invalid request".into(),
            },
        )
        .await
        .unwrap();
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider,
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(5),
        },
        policy,
        Arc::new(NativeFileHost::new()),
    )
    .await
    .unwrap();
    wait_for_state(&store, &root, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    assert!(!cwd.join("file").exists());
    let results = result_pairs(&store.snapshot(&root).await.unwrap().messages);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].1["error"], "invalid_arguments");
}

struct GatedHost {
    inner: NativeFileHost,
    entered: Arc<Notify>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait]
impl NativeTaskHost for GatedHost {
    async fn execute(
        &self,
        store: &Store,
        dispatch: &NativeToolDispatch,
        stop: NativeStop,
    ) -> anyhow::Result<NativeToolResult> {
        let output = self.inner.execute(store, dispatch, stop).await?;
        self.entered.notify_one();
        let release = self.release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
        }
        Ok(output)
    }
}

#[tokio::test]
async fn cancellation_after_file_effect_fences_the_result_and_joins_host_work() {
    let temp = Scratch::new();
    let cwd = temp.path().join("cwd");
    fs::create_dir(&cwd).unwrap();
    let provider = Arc::new(ScriptProvider::new(vec![call(
        "write_file",
        json!({"path":"nested/cancelled.txt","content":"effect happened","encoding":"utf8"}),
    )]));
    let store = Store::memory().await.unwrap();
    let root = store
        .execute(
            "create",
            Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let policy = store
        .native_policy(
            &root,
            tool_definitions(),
            OrdinaryNativeHost::execution(&cwd).await.unwrap(),
        )
        .await
        .unwrap();
    policy.set_direct_work(true);
    policy.activate();
    store
        .execute(
            "send",
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "write".into(),
            },
        )
        .await
        .unwrap();
    let entered = Arc::new(Notify::new());
    let (release_tx, release_rx) = oneshot::channel();
    let host = Arc::new(GatedHost {
        inner: NativeFileHost::new(),
        entered: entered.clone(),
        release: Mutex::new(Some(release_rx)),
    });
    let runtime = Runtime::start_with_native_policy(
        store.clone(),
        provider,
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(5),
        },
        policy,
        host,
    )
    .await
    .unwrap();
    timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    assert_eq!(
        fs::read_to_string(cwd.join("nested/cancelled.txt")).unwrap(),
        "effect happened"
    );
    store
        .execute(
            "cancel",
            Command::Cancel {
                target_id: root.clone(),
            },
        )
        .await
        .unwrap();
    release_tx.send(()).unwrap();
    wait_for_state(&store, &root, AgentState::Cancelled).await;
    runtime.shutdown().await.unwrap();
    let snapshot = store.snapshot(&root).await.unwrap();
    assert!(
        !snapshot
            .messages
            .iter()
            .any(|message| message.role == "tool_result")
    );
    let invocation = store
        .invocations(&root, 0, 20)
        .await
        .unwrap()
        .into_iter()
        .find(|invocation| invocation.intent.target == "write_file")
        .unwrap();
    assert_eq!(invocation.state, demi_core::InvocationState::Unknown);
    assert!(
        store
            .native_tool_observation(&invocation.intent.id)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn ordinary_file_host_requires_absolute_assigned_cwd() {
    assert!(
        OrdinaryNativeHost::execution(PathBuf::from("relative"))
            .await
            .is_err()
    );
}

#[test]
fn combined_native_host_keeps_file_tools_and_platform_shell_policy() {
    let host = OrdinaryNativeHost::new();
    let tools = host.tools();
    let names: Vec<_> = tools
        .iter()
        .map(|tool| tool.definition.name.as_str())
        .collect();
    assert!(names.contains(&"read_file"));
    assert!(names.contains(&"write_file"));
    #[cfg(target_os = "linux")]
    {
        assert!(names.contains(&"shell"));
        assert_eq!(
            tools
                .iter()
                .filter(|tool| tool.definition.name == "shell")
                .count(),
            1
        );
    }
    #[cfg(target_os = "macos")]
    {
        assert!(!names.contains(&"shell"));
        assert_eq!(
            tools
                .iter()
                .filter(|tool| tool.definition.name == "shell")
                .count(),
            0
        );
    }
    assert!(
        tools
            .iter()
            .filter(|tool| tool.access == demi_core::native_policy::NativeAccess::Inspect)
            .all(|tool| demi_core::native_policy::NativeRole::Emissary.allows(tool.access))
    );
    assert!(
        tools
            .iter()
            .filter(|tool| tool.access == demi_core::native_policy::NativeAccess::Work)
            .all(|tool| !demi_core::native_policy::NativeRole::Emissary.allows(tool.access))
    );
}
