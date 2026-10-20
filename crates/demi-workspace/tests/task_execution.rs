//! Real delegated file/shell execution, with no network and a cleared fake-home child.
use async_trait::async_trait;
use demi_core::{native_policy::*, tasks::TaskRecord, *};
use demi_workspace::native_tools::OrdinaryNativeHost;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone)]
struct Action(Option<(&'static str, Value)>);
fn call(name: &'static str, args: Value) -> Action {
    Action(Some((name, args)))
}
fn done() -> Action {
    Action(None)
}
#[derive(Default)]
struct Script {
    actions: Mutex<HashMap<String, VecDeque<Action>>>,
    requests: Mutex<Vec<(String, ProviderRequest)>>,
    work: Mutex<Vec<Work>>,
    newer_default: AtomicBool,
    gates: Mutex<HashMap<String, Arc<TurnGate>>>,
}
struct TurnGate {
    entered: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
}
impl Default for TurnGate {
    fn default() -> Self {
        Self {
            entered: tokio::sync::Semaphore::new(0),
            release: tokio::sync::Semaphore::new(0),
        }
    }
}
impl Script {
    fn set(&self, name: &str, actions: Vec<Action>) {
        self.actions
            .lock()
            .unwrap()
            .insert(name.into(), actions.into());
    }
}
#[async_trait]
impl Provider for Script {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: if self.newer_default.load(Ordering::Relaxed) {
                "newer"
            } else {
                "fixed"
            }
            .into(),
        })
    }
    fn validate_task_model(&self, pin: &demi_core::tasks::TaskModel) -> Result<(), String> {
        if pin.selection.provider == "fixture"
            && matches!(pin.selection.model.as_str(), "fixed" | "newer")
            && pin.thinking.is_none()
            && pin.minimum_context_window.is_none()
        {
            Ok(())
        } else {
            Err("unsupported fixture pin".into())
        }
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
        let index = {
            let mut requests = self.requests.lock().unwrap();
            requests.push((work.agent.name.clone(), request));
            requests.len()
        };
        self.work.lock().unwrap().push(work.clone());
        let gate = self.gates.lock().unwrap().remove(&work.agent.name);
        if let Some(gate) = gate {
            gate.entered.add_permits(1);
            gate.release.acquire().await.unwrap().forget();
        }
        let action = self
            .actions
            .lock()
            .unwrap()
            .entry(work.agent.name)
            .or_default()
            .pop_front()
            .unwrap_or_else(done);
        let response = ProviderResponse {
            text: "execution fixture".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: action
                .0
                .map(|(name, args)| ProposedToolCall {
                    id: format!("call-{index}"),
                    name: name.into(),
                    arguments_json: args.to_string(),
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

// These shell fixtures inherit only a disposable HOME/XDG and fixed local PATH.
// Never mutate the test runner's process-wide environment or cwd.
fn isolated(name: &str) -> bool {
    if std::env::var_os("DEMI_EXECUTION_CHILD").is_some() {
        return true;
    }
    let home = tempfile::tempdir().unwrap();
    fs::create_dir(home.path().join("tmp")).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env_clear()
        .current_dir(home.path())
        .env("TMPDIR", home.path().join("tmp"))
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("XDG_CACHE_HOME", home.path().join("cache"))
        .env("DEMI_EXECUTION_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child fixture failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    false
}
async fn reopen(path: &Path) -> Store {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Ok(store) => return store,
                Err(error)
                    if error.chain().any(|cause| {
                        matches!(
                            cause.downcast_ref::<std::fs::TryLockError>(),
                            Some(std::fs::TryLockError::WouldBlock)
                        )
                    }) =>
                {
                    tokio::time::sleep(Duration::from_millis(2)).await
                }
                Err(error) => panic!("unexpected reopen failure: {error:#}"),
            }
        }
    })
    .await
    .unwrap()
}
async fn root(s: &Store) -> String {
    s.execute(
        "root",
        Command::CreateRoot {
            name: "root".into(),
        },
    )
    .await
    .unwrap()
    .agent_id
}
async fn send(s: &Store, id: &str) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    s.execute(
        &format!(
            "input-{}",
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ),
        Command::Send {
            target_id: id.into(),
            source_id: None,
            text: "continue".into(),
        },
    )
    .await
    .unwrap();
}
async fn wait(s: &Store, id: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if s.snapshot(id).await.unwrap().agent.state == AgentState::Idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("not idle: {id}"));
}
async fn worker(s: &Store, name: &str) -> TaskRecord {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(agent) = s.agents().await.unwrap().iter().find(|a| a.name == name) {
                return s.task_record(&agent.id).await.unwrap().unwrap();
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    })
    .await
    .unwrap()
}
async fn start(s: &Store, r: &str, script: Arc<Script>, cwd: &Path) -> (NativePolicy, Runtime) {
    let host = Arc::new(OrdinaryNativeHost::new());
    let policy = s
        .native_policy(
            r,
            host.tools(),
            OrdinaryNativeHost::execution(cwd).await.unwrap(),
        )
        .await
        .unwrap();
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        script,
        RuntimeConfig {
            max_workers: 4,
            poll_interval: Duration::from_millis(2),
        },
        policy.clone(),
        host,
    )
    .await
    .unwrap();
    (policy, rt)
}
async fn results(s: &Store, id: &str) -> Vec<Value> {
    s.snapshot(id)
        .await
        .unwrap()
        .messages
        .iter()
        .filter(|m| m.role == "tool_result")
        .map(|m| {
            let pair: ToolResult = serde_json::from_str(&m.content).unwrap();
            serde_json::from_str(&pair.text).unwrap()
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn delegated_directories_drive_all_files_and_shell_and_nested_inheritance() {
    if !isolated("delegated_directories_drive_all_files_and_shell_and_nested_inheritance") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    for name in ["one", "two"] {
        fs::create_dir(temp.path().join(name)).unwrap();
        fs::write(temp.path().join(name).join("same.txt"), name).unwrap();
    }
    fs::create_dir(temp.path().join("one/sub")).unwrap();
    let script = Arc::new(Script::default());
    script.set(
        "root",
        vec![
            call(
                "delegate_task",
                json!({"tasks":[
                    {"name":"one","prompt":"first","working_directory":"one"},
                    {"name":"two","prompt":"second","working_directory":"two"},
                    {"name":"inherited","prompt":"default directory"}
                ]}),
            ),
            done(),
        ],
    );
    for name in ["one", "two"] {
        script.set(name,vec![
            call("read_file",json!({"path":"same.txt"})),
            call("write_file",json!({"path":"created.txt","content":format!("{name} created"),"encoding":"utf8"})),
            call("edit_file",json!({"path":"same.txt","expected":name,"replacement":format!("{name} edited")})),
            call("read_file",json!({"path":"same.txt"})),
            call("list_files",json!({"path":"."})),
            call("search_text",json!({"path":".","query":name})),
            call("shell",json!({"command":"pwd; cat same.txt; printf shell > shell.txt","timeout_seconds":2})),
        ]);
        if name == "one" {
            script.actions.lock().unwrap().get_mut(name).unwrap().push_back(call("delegate_task",json!({"tasks":[
                {"name":"nested","prompt":"inherit assigning worker"},
                {"name":"nested-relative","prompt":"resolve against assigning worker","working_directory":"sub"}
            ]})));
        }
    }
    script.set(
        "nested",
        vec![
            call(
                "write_file",
                json!({"path":"nested.txt","content":"nested","encoding":"utf8"}),
            ),
            done(),
        ],
    );
    script.set(
        "nested-relative",
        vec![
            call(
                "write_file",
                json!({"path":"relative.txt","content":"relative","encoding":"utf8"}),
            ),
            done(),
        ],
    );
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let (policy, rt) = start(&s, &r, script.clone(), temp.path()).await;
    send(&s, &r).await;
    policy.activate();
    let mut records = Vec::new();
    for name in ["one", "two", "inherited", "nested", "nested-relative"] {
        let record = worker(&s, name).await;
        wait(&s, &record.agent_id).await;
        records.push(record);
    }
    wait(&s, &r).await;
    rt.shutdown().await.unwrap();
    let root_cwd = fs::canonicalize(temp.path()).unwrap();
    for (index, name) in ["one", "two"].iter().enumerate() {
        let cwd = root_cwd.join(name);
        assert_eq!(records[index].execution.cwd, cwd);
        let outputs = results(&s, &records[index].agent_id).await;
        assert_eq!(outputs.len(), if index == 0 { 8 } else { 7 }, "{outputs:?}");
        assert!(outputs.iter().all(|v| v["error"].is_null()), "{outputs:?}");
        assert_eq!(outputs[1]["data"]["created"], true, "{outputs:?}");
        assert_eq!(outputs[2]["data"]["replacements"], 1, "{outputs:?}");
        assert_eq!(
            fs::read_to_string(cwd.join("same.txt")).unwrap(),
            format!("{name} edited"),
            "results: {outputs:?}"
        );
        assert_eq!(fs::read_to_string(cwd.join("shell.txt")).unwrap(), "shell");
        assert_eq!(
            fs::read_to_string(cwd.join("created.txt")).unwrap(),
            format!("{name} created")
        );
        assert_eq!(outputs[0]["data"]["data"]["text"], *name);
        assert_eq!(outputs[3]["data"]["data"]["text"], format!("{name} edited"));
        let entries = outputs[4]["data"]["entries"].as_array().unwrap();
        assert!(entries.iter().any(|e| e["name"] == "same.txt"));
        assert!(entries.iter().any(|e| e["name"] == "created.txt"));
        let hits = outputs[5]["data"]["hits"].as_array().unwrap();
        assert!(
            hits.iter()
                .any(|hit| hit["path"] == "same.txt" && hit["text"] == format!("{name} edited")),
            "{outputs:?}"
        );
        assert!(
            hits.iter()
                .all(|hit| hit["text"].as_str().unwrap().starts_with(name)),
            "{outputs:?}"
        );
        assert_eq!(
            outputs[6]["data"]["stdout"]["excerpt"],
            format!("{}\n{name} edited", cwd.display())
        );
        assert_eq!(outputs[6]["data"]["termination"]["exit_code"], 0);
        assert_eq!(outputs[6]["data"]["capture_complete"], true);
    }
    assert_eq!(records[2].execution.cwd, root_cwd);
    assert_eq!(records[3].execution.cwd, root_cwd.join("one"));
    assert_eq!(records[4].execution.cwd, root_cwd.join("one/sub"));
    assert_eq!(
        fs::read_to_string(temp.path().join("one/nested.txt")).unwrap(),
        "nested"
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("one/sub/relative.txt")).unwrap(),
        "relative"
    );
    assert!(!temp.path().join("nested.txt").exists());
    assert!(!temp.path().join("shell.txt").exists());
    for (name, request) in script.requests.lock().unwrap().iter() {
        let assigned = match name.as_str() {
            "one" | "nested" => root_cwd.join("one"),
            "two" => root_cwd.join("two"),
            "nested-relative" => root_cwd.join("one/sub"),
            _ => root_cwd.clone(),
        };
        assert!(
            request
                .context
                .last()
                .unwrap()
                .text
                .contains(&json!({"cwd":assigned}).to_string())
        );
    }
    // The exact assignment is also present in status, rather than only event metadata.
    script.set(
        "root",
        vec![
            call("task_status", json!({"worker_id":records[0].agent_id})),
            done(),
        ],
    );
    let (policy, rt) = start(&s, &r, script, temp.path()).await;
    send(&s, &r).await;
    policy.activate();
    wait(&s, &r).await;
    rt.shutdown().await.unwrap();
    assert_eq!(
        results(&s, &r).await.last().unwrap()["tasks"][0]["assignment"]["execution"]["cwd"],
        json!(records[0].execution.cwd)
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn reopen_paused_reuse_and_retry_keep_exact_directory() {
    if !isolated("reopen_paused_reuse_and_retry_keep_exact_directory") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let assigned = temp.path().join("assigned");
    fs::create_dir(&assigned).unwrap();
    let other = temp.path().join("other-launch");
    fs::create_dir(&other).unwrap();
    let db = temp.path().join("state.sqlite");
    let script = Arc::new(Script::default());
    script.set("root",vec![call("delegate_task",json!({"tasks":[{"name":"worker","prompt":"first","working_directory":"assigned"}]})),done()]);
    let s = Store::open(&db).await.unwrap();
    let r = root(&s).await;
    let (policy, rt) = start(&s, &r, script.clone(), temp.path()).await;
    send(&s, &r).await;
    policy.activate();
    let original = worker(&s, "worker").await;
    wait(&s, &original.agent_id).await;
    wait(&s, &r).await;
    // Owner input starts a fresh epoch but copies the complete execution pin.
    send(&s, &original.agent_id).await;
    wait(&s, &original.agent_id).await;
    let copied = s.task_record(&original.agent_id).await.unwrap().unwrap();
    assert_eq!(copied.execution, original.execution);
    assert_eq!(copied.task_epoch, 2);
    rt.shutdown().await.unwrap();
    // Leave real Ready work for reopen. Startup must not consume it or rebind cwd.
    send(&s, &r).await;
    assert_eq!(s.snapshot(&r).await.unwrap().agent.state, AgentState::Ready);
    drop(s);
    let s = reopen(&db).await;
    script.set(
        "worker",
        vec![
            call(
                "shell",
                json!({"command":"pwd; printf pinned > same.txt","timeout_seconds":2}),
            ),
            done(),
        ],
    );
    script.set(
        "root",
        vec![
            call(
                "delegate_task",
                json!({"tasks":[{"name":"worker","prompt":"reuse","worker_id":original.agent_id}]}),
            ),
            done(),
        ],
    );
    // A new session default must affect only the foreground/new assignments,
    // never reuse or linked attempts of the previously accepted worker.
    script.newer_default.store(true, Ordering::Relaxed);
    let before = script.requests.lock().unwrap().len();
    let (policy, rt) = start(&s, &r, script.clone(), &other).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(script.requests.lock().unwrap().len(), before);
    assert_eq!(s.snapshot(&r).await.unwrap().agent.state, AgentState::Ready);
    assert_eq!(
        s.task_record(&original.agent_id).await.unwrap().unwrap(),
        copied
    );
    policy.activate();
    wait(&s, &r).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if s.task_record(&original.agent_id)
                .await
                .unwrap()
                .unwrap()
                .task_epoch
                == 3
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    wait(&s, &original.agent_id).await;
    rt.shutdown().await.unwrap();
    let reused = s.task_record(&original.agent_id).await.unwrap().unwrap();
    assert_eq!(reused.execution, original.execution);
    assert_eq!(reused.model, original.model);
    assert_eq!(reused.role, original.role);
    let root_execution = json!({"cwd":fs::canonicalize(temp.path()).unwrap()}).to_string();
    assert!(
        script.requests.lock().unwrap()[before]
            .1
            .context
            .last()
            .unwrap()
            .text
            .contains(&root_execution)
    );
    assert_eq!(
        fs::read_to_string(assigned.join("same.txt")).unwrap(),
        "pinned"
    );
    assert!(!other.join("same.txt").exists());
    let work = script
        .work
        .lock()
        .unwrap()
        .iter()
        .find(|w| w.agent.id == original.agent_id)
        .unwrap()
        .clone();
    assert_eq!(
        s.task_model_for_work(&work).await.unwrap(),
        Some(original.model.clone())
    );
    // Explicit Retry is a new attempt; the old run stays interrupted. There is no
    // tool proposal/effect here to replay or repair.
    send(&s, &original.agent_id).await;
    let (w, authority) = s
        .claim_authorized(&original.agent_id)
        .await
        .unwrap()
        .unwrap();
    let run = s.bind_native_run(&policy, &authority).await.unwrap();
    assert!(
        s.interrupt(&w, "fixture provider interrupted before dispatch")
            .await
            .unwrap()
    );
    s.execute(
        "retry",
        Command::Retry {
            target_id: original.agent_id.clone(),
        },
    )
    .await
    .unwrap();
    script.set(
        "worker",
        vec![
            call(
                "shell",
                json!({"command":"pwd; printf retried > retry.txt","timeout_seconds":2}),
            ),
            done(),
        ],
    );
    let (retry_policy, rt) = start(&s, &r, script.clone(), &other).await;
    retry_policy.activate();
    wait(&s, &original.agent_id).await;
    rt.shutdown().await.unwrap();
    let retry = s.task_record(&original.agent_id).await.unwrap().unwrap();
    assert_eq!(retry.execution, run.context().execution);
    assert_eq!(retry.model, original.model);
    assert_eq!(retry.role, original.role);
    assert_eq!(retry.task_attempt, run.context().task_attempt + 1);
    assert_eq!(
        fs::read_to_string(assigned.join("retry.txt")).unwrap(),
        "retried"
    );
    assert!(!other.join("retry.txt").exists());
    assert_eq!(
        results(&s, &original.agent_id).await.last().unwrap()["data"]["stdout"]["excerpt"],
        format!("{}\n", original.execution.cwd.display())
    );
    assert!(s.bind_native_run(&policy, &authority).await.is_err());
    assert!(!s.finish(&w, "late old attempt", false).await.unwrap());
    assert_eq!(
        s.task_record(&original.agent_id).await.unwrap().unwrap(),
        retry
    );
    for (name, request) in script.requests.lock().unwrap().iter().skip(before) {
        assert_eq!(
            request.selection.model,
            if name == "root" { "newer" } else { "fixed" }
        );
    }
}

#[tokio::test]
async fn invalid_missing_and_pin_conflicts_are_bounded_tool_results_then_continue() {
    if !isolated("invalid_missing_and_pin_conflicts_are_bounded_tool_results_then_continue") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let other = temp.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::write(temp.path().join("file-not-dir"), "not directory").unwrap();
    let escaped = vec!["\u{1}".repeat(100); 6].join("/");
    fs::create_dir_all(temp.path().join(&escaped)).unwrap();
    let script = Arc::new(Script::default());
    script.set(
        "root",
        vec![
            call(
                "delegate_task",
                json!({"tasks":[{"name":"missing","prompt":"no","working_directory":"missing"}]}),
            ),
            call(
                "delegate_task",
                json!({"tasks":[{"name":"file","prompt":"no","working_directory":"file-not-dir"}]}),
            ),
            call(
                "delegate_task",
                json!({"tasks":[{"name":"encoded-budget","prompt":"no","working_directory":escaped}]}),
            ),
            call(
                "delegate_task",
                json!({"tasks":[{"name":"invalid","prompt":"no","working_directory":"\u{0}"}]}),
            ),
            call(
                "delegate_task",
                json!({"tasks":[{"name":"worker","prompt":"yes"}]}),
            ),
            done(),
        ],
    );
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let (policy, rt) = start(&s, &r, script.clone(), temp.path()).await;
    send(&s, &r).await;
    policy.activate();
    let original = worker(&s, "worker").await;
    wait(&s, &original.agent_id).await;
    wait(&s, &r).await;
    rt.shutdown().await.unwrap();
    assert_eq!(s.agents().await.unwrap().len(), 2);
    let output = results(&s, &r).await;
    assert_eq!(output[0]["error"], "execution_unavailable");
    assert_eq!(output[1]["error"], "execution_unavailable");
    assert_eq!(output[2]["error"], "execution_unavailable");
    assert_eq!(output[3]["error"], "invalid_arguments");
    script.newer_default.store(true, Ordering::Relaxed);
    script.set("root",vec![
        call("delegate_task",json!({"tasks":[{"name":"retarget","prompt":"no","worker_id":original.agent_id,"working_directory":"other"}]})),
        call("consult_advisor",json!({"name":"role-change","prompt":"no","worker_id":original.agent_id})),
        call("delegate_task",json!({"tasks":[{"name":"model-change","prompt":"no","worker_id":original.agent_id,"model":{"model":"fixture/newer"}}]})),
        done()
    ]);
    let (policy, rt) = start(&s, &r, script.clone(), temp.path()).await;
    send(&s, &r).await;
    policy.activate();
    wait(&s, &r).await;
    rt.shutdown().await.unwrap();
    let denied = results(&s, &r).await;
    assert_eq!(denied.len(), 8);
    assert!(
        denied[5..]
            .iter()
            .all(|v| v["error"] == "worker_pin_conflict")
    );
    assert_eq!(
        s.task_record(&original.agent_id).await.unwrap().unwrap(),
        original
    );
    assert!(
        script
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|(_, r)| valid_context(&r.context))
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn removed_or_retargeted_directory_never_falls_back_at_dispatch() {
    if !isolated("removed_or_retargeted_directory_never_falls_back_at_dispatch") {
        return;
    }
    for shell in [false, true] {
        for replacement in ["removed", "symlink", "file"] {
            let temp = tempfile::tempdir().unwrap();
            let assigned = temp.path().join("assigned");
            let fallback = temp.path().join("fallback");
            fs::create_dir(&assigned).unwrap();
            fs::create_dir(&fallback).unwrap();
            let s = Store::memory().await.unwrap();
            let r = root(&s).await;
            let script = Arc::new(Script::default());
            let host = Arc::new(OrdinaryNativeHost::new());
            let policy = s
                .native_policy(
                    &r,
                    host.tools(),
                    OrdinaryNativeHost::execution(&assigned).await.unwrap(),
                )
                .await
                .unwrap();
            policy.set_direct_work(true);
            fs::remove_dir(&assigned).unwrap();
            match replacement {
                "symlink" => std::os::unix::fs::symlink(&fallback, &assigned).unwrap(),
                "file" => fs::write(&assigned, "not a directory").unwrap(),
                _ => {}
            }
            let (tool, args) = if shell {
                (
                    "shell",
                    json!({"command":"printf WRONG > should-not-exist","timeout_seconds":2}),
                )
            } else {
                (
                    "write_file",
                    json!({"path":"should-not-exist","content":"WRONG","encoding":"utf8"}),
                )
            };
            script.set("root", vec![call(tool, args), done()]);
            send(&s, &r).await;
            let rt = Runtime::start_with_native_policy(
                s.clone(),
                script.clone(),
                RuntimeConfig::default(),
                policy.clone(),
                host,
            )
            .await
            .unwrap();
            policy.activate();
            wait(&s, &r).await;
            rt.shutdown().await.unwrap();
            let outputs = results(&s, &r).await;
            assert_eq!(outputs.len(), 1);
            assert!(!outputs[0]["error"].is_null(), "{outputs:?}");
            assert!(!fallback.join("should-not-exist").exists());
            assert!(!temp.path().join("should-not-exist").exists());
            assert_eq!(script.requests.lock().unwrap().len(), 2);
        }
    }
}

#[tokio::test]
async fn canonical_target_is_pinned_not_alias_and_cwd_is_not_confinement() {
    if !isolated("canonical_target_is_pinned_not_alias_and_cwd_is_not_confinement") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let assigned = temp.path().join("assigned");
    let alternate = temp.path().join("alternate");
    let alias = temp.path().join("alias");
    fs::create_dir(&assigned).unwrap();
    fs::create_dir(&alternate).unwrap();
    std::os::unix::fs::symlink(&assigned, &alias).unwrap();
    let script = Arc::new(Script::default());
    script.set("root", vec![call("delegate_task", json!({"tasks":[{"name":"worker","prompt":"pin canonical target","working_directory":"alias"}]})), done()]);
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let (policy, rt) = start(&s, &r, script.clone(), temp.path()).await;
    send(&s, &r).await;
    policy.activate();
    let original = worker(&s, "worker").await;
    wait(&s, &original.agent_id).await;
    wait(&s, &r).await;
    rt.shutdown().await.unwrap();
    assert_eq!(original.execution.cwd, fs::canonicalize(&assigned).unwrap());
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&alternate, &alias).unwrap();
    script.set("root", vec![
        call("delegate_task", json!({"tasks":[{"name":"retarget","prompt":"must fail","worker_id":original.agent_id,"working_directory":"alias"}]})),
        call("delegate_task", json!({"tasks":[{"name":"worker","prompt":"retain original canonical pin","worker_id":original.agent_id}]})),
        done()
    ]);
    let absolute = temp.path().join("absolute.txt");
    script.set("worker", vec![
        call("write_file", json!({"path":"same.txt","content":"pinned","encoding":"utf8"})),
        call("write_file", json!({"path":"../outside.txt","content":"ordinary user authority","encoding":"utf8"})),
        call("write_file", json!({"path":absolute,"content":"absolute access","encoding":"utf8"})),
        done()
    ]);
    let (policy, rt) = start(&s, &r, script, temp.path()).await;
    send(&s, &r).await;
    policy.activate();
    wait(&s, &r).await;
    wait(&s, &original.agent_id).await;
    rt.shutdown().await.unwrap();
    assert_eq!(results(&s, &r).await[1]["error"], "worker_pin_conflict");
    let reused = s.task_record(&original.agent_id).await.unwrap().unwrap();
    assert_eq!(reused.execution, original.execution);
    assert_eq!(
        fs::read_to_string(assigned.join("same.txt")).unwrap(),
        "pinned"
    );
    assert!(!alternate.join("same.txt").exists());
    assert_eq!(
        fs::read_to_string(temp.path().join("outside.txt")).unwrap(),
        "ordinary user authority"
    );
    assert_eq!(fs::read_to_string(absolute).unwrap(), "absolute access");
    assert!(
        results(&s, &original.agent_id)
            .await
            .iter()
            .all(|v| v["error"].is_null())
    );
}

struct PreparingHost {
    ordinary: OrdinaryNativeHost,
    entered: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
}
#[async_trait]
impl NativeTaskHost for PreparingHost {
    async fn prepare_execution(
        &self,
        requested: Option<&str>,
        inherited: &demi_core::tasks::TaskExecution,
    ) -> Result<demi_core::tasks::TaskExecution, demi_core::native::NativeToolError> {
        self.entered.add_permits(1);
        self.release.acquire().await.unwrap().forget();
        self.ordinary.prepare_execution(requested, inherited).await
    }
    async fn execute(
        &self,
        store: &Store,
        dispatch: &NativeToolDispatch,
        stop: NativeStop,
    ) -> anyhow::Result<demi_core::native::NativeToolResult> {
        self.ordinary.execute(store, dispatch, stop).await
    }
}

#[tokio::test]
async fn preparation_wait_holds_no_sqlite_transaction_and_cannot_accept_after_fence() {
    if !isolated("preparation_wait_holds_no_sqlite_transaction_and_cannot_accept_after_fence") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let script = Arc::new(Script::default());
    script.set("root", vec![call("delegate_task",json!({"tasks":[{"name":"must-not-start","prompt":"cancelled during directory preparation"}]})),done()]);
    let host = Arc::new(PreparingHost {
        ordinary: OrdinaryNativeHost::new(),
        entered: tokio::sync::Semaphore::new(0),
        release: tokio::sync::Semaphore::new(0),
    });
    let policy = s
        .native_policy(
            &r,
            host.ordinary.tools(),
            OrdinaryNativeHost::execution(temp.path()).await.unwrap(),
        )
        .await
        .unwrap();
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        script.clone(),
        RuntimeConfig::default(),
        policy.clone(),
        host.clone(),
    )
    .await
    .unwrap();
    send(&s, &r).await;
    policy.activate();
    tokio::time::timeout(Duration::from_secs(5), host.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    // Provider intent/start is durable before host-side directory observation.
    let invocations = s.invocations(&r, 0, 100).await.unwrap();
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].state, InvocationState::Started);
    // An unrelated Store transaction must finish while the host is still waiting.
    let cancel = tokio::time::timeout(
        Duration::from_secs(5),
        s.execute(
            "cancel",
            Command::Cancel {
                target_id: r.clone(),
            },
        ),
    )
    .await;
    host.release.add_permits(1);
    cancel.unwrap().unwrap();
    rt.shutdown().await.unwrap();
    assert_eq!(
        s.snapshot(&r).await.unwrap().agent.state,
        AgentState::Cancelled
    );
    assert_eq!(s.agents().await.unwrap().len(), 1);
    assert_eq!(script.requests.lock().unwrap().len(), 1);
    assert!(results(&s, &r).await.is_empty());
    assert_eq!(
        s.invocations(&r, 0, 100).await.unwrap()[0].state,
        InvocationState::Unknown
    );
}

// This gate owns an actual native thread, like an uninterruptible filesystem
// lookup. Dropping its future joins that thread: aborting it is NOT safe on the
// supervisor. Every assertion is deferred until after release and runtime join.
#[derive(Default)]
struct PreparationGate {
    entered: tokio::sync::Notify,
    open: Mutex<bool>,
    changed: std::sync::Condvar,
    joined: AtomicBool,
}
impl PreparationGate {
    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.changed.notify_all();
    }
}
struct PreparationRelease(Arc<PreparationGate>);
impl Drop for PreparationRelease {
    fn drop(&mut self) {
        self.0.release();
    }
}
fn preparation_gate() -> (Arc<PreparationGate>, PreparationRelease) {
    let gate = Arc::new(PreparationGate::default());
    (gate.clone(), PreparationRelease(gate))
}
struct PreparationThread(Option<std::thread::JoinHandle<()>>);
impl Drop for PreparationThread {
    fn drop(&mut self) {
        self.0.take().unwrap().join().unwrap();
    }
}
struct ThreadPreparingHost(Arc<PreparationGate>);
#[async_trait]
impl NativeTaskHost for ThreadPreparingHost {
    async fn prepare_execution(
        &self,
        requested: Option<&str>,
        inherited: &demi_core::tasks::TaskExecution,
    ) -> Result<demi_core::tasks::TaskExecution, demi_core::native::NativeToolError> {
        if requested == Some("blocked") {
            let gate = self.0.clone();
            let (done, joined) = tokio::sync::oneshot::channel();
            let thread = PreparationThread(Some(std::thread::spawn(move || {
                gate.entered.notify_one();
                let mut open = gate.open.lock().unwrap();
                while !*open {
                    open = gate.changed.wait(open).unwrap();
                }
                gate.joined.store(true, Ordering::Release);
                let _ = done.send(());
            })));
            joined.await.unwrap();
            drop(thread);
            return Ok(inherited.clone());
        }
        OrdinaryNativeHost::new()
            .prepare_execution(requested, inherited)
            .await
    }
    async fn execute(
        &self,
        store: &Store,
        dispatch: &NativeToolDispatch,
        stop: NativeStop,
    ) -> anyhow::Result<demi_core::native::NativeToolResult> {
        OrdinaryNativeHost::new()
            .execute(store, dispatch, stop)
            .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_background_preparation_keeps_foreground_and_other_completion_available() {
    if !isolated("blocked_background_preparation_keeps_foreground_and_other_completion_available") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    fs::write(
        temp.path().join("independent.txt"),
        "independent completion",
    )
    .unwrap();
    let script = Arc::new(Script::default());
    script.set(
        "independent",
        vec![call("read_file", json!({"path":"independent.txt"})), done()],
    );
    script.set(
        "root",
        vec![
            call(
                "delegate_task",
                json!({"tasks":[
                    {"name":"preparer","prompt":"prepare nested assignment"},
                    {"name":"independent","prompt":"complete independently"}
                ]}),
            ),
            done(),
        ],
    );
    script.set(
        "preparer",
        vec![
            call(
                "delegate_task",
                json!({"tasks":[
                    {"name":"nested","prompt":"only after join","working_directory":"blocked"}
                ]}),
            ),
            done(),
        ],
    );
    let preparer = Arc::new(TurnGate::default());
    let independent = Arc::new(TurnGate::default());
    script.gates.lock().unwrap().extend([
        ("preparer".into(), preparer.clone()),
        ("independent".into(), independent.clone()),
    ]);
    let (gate, _release_on_failure) = preparation_gate();
    let host = Arc::new(ThreadPreparingHost(gate.clone()));
    let policy = s
        .native_policy(
            &r,
            OrdinaryNativeHost::new().tools(),
            OrdinaryNativeHost::execution(temp.path()).await.unwrap(),
        )
        .await
        .unwrap();
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        script.clone(),
        RuntimeConfig {
            max_workers: 4,
            poll_interval: Duration::from_millis(2),
        },
        policy.clone(),
        host,
    )
    .await
    .unwrap();
    send(&s, &r).await;
    policy.activate();
    wait(&s, &r).await;
    tokio::time::timeout(Duration::from_secs(5), preparer.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    tokio::time::timeout(Duration::from_secs(5), independent.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    let other = worker(&s, "independent").await;
    preparer.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .unwrap();
    send(&s, &r).await;
    independent.release.add_permits(1);
    let available = tokio::time::timeout(Duration::from_secs(2), async {
        wait(&s, &r).await;
        wait(&s, &other.agent_id).await;
    })
    .await
    .is_ok();
    let independent_finalized = s
        .snapshot(&other.agent_id)
        .await
        .unwrap()
        .messages
        .iter()
        .any(|m| m.role == "assistant" && m.content == "execution fixture");
    let independent_outputs = results(&s, &other.agent_id).await;
    let still_preparing = !gate.joined.load(Ordering::Acquire);
    let assigning = worker(&s, "preparer").await;
    let pending = s.invocations(&assigning.agent_id, 0, 100).await.unwrap();
    let proposals = s.events(0, 1000).await.unwrap();
    let outputs = results(&s, &assigning.agent_id).await;
    let early_spawn = s.agents().await.unwrap().iter().any(|a| a.name == "nested");
    gate.release();
    rt.shutdown().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].state, InvocationState::Started);
    assert!(
        proposals
            .iter()
            .any(|e| e.kind == "task_preparation_started"
                && e.payload["origin"]["agent_id"] == assigning.agent_id
                && e.payload["proposal"]["tool_calls"][0]["name"] == "delegate_task")
    );
    assert!(
        pending[0]
            .provider_turn
            .as_ref()
            .unwrap()
            .response
            .is_none()
    );
    assert!(outputs.is_empty());
    assert!(!early_spawn);
    assert!(
        still_preparing,
        "gate opened before the availability observation"
    );
    assert!(
        available && independent_finalized,
        "preparation stranded foreground admission or independent finalization"
    );
    assert!(gate.joined.load(Ordering::Acquire));
    assert_eq!(independent_outputs.len(), 1);
    assert_eq!(
        independent_outputs[0]["data"]["data"]["text"],
        "independent completion"
    );
}

async fn state_is(s: &Store, id: &str, state: AgentState) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while s.snapshot(id).await.unwrap().agent.state != state {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_preparation_retains_slot_but_not_foreground_until_join() {
    if !isolated("cancelled_preparation_retains_slot_but_not_foreground_until_join") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let s = Store::memory().await.unwrap();
    let r = root(&s).await;
    let script = Arc::new(Script::default());
    script.set(
        "root",
        vec![
            call(
                "delegate_task",
                json!({"tasks":[
                    {"name":"preparer","prompt":"prepare nested assignment"}
                ]}),
            ),
            done(),
        ],
    );
    script.set(
        "preparer",
        vec![
            call(
                "delegate_task",
                json!({"tasks":[
                    {"name":"must-not-start","prompt":"fenced","working_directory":"blocked"}
                ]}),
            ),
            done(),
        ],
    );
    let turn = Arc::new(TurnGate::default());
    script
        .gates
        .lock()
        .unwrap()
        .insert("preparer".into(), turn.clone());
    let (gate, _release_on_failure) = preparation_gate();
    let host = Arc::new(ThreadPreparingHost(gate.clone()));
    let policy = s
        .native_policy(
            &r,
            OrdinaryNativeHost::new().tools(),
            OrdinaryNativeHost::execution(temp.path()).await.unwrap(),
        )
        .await
        .unwrap();
    s.configure_worker_limits(
        &policy,
        demi_core::tasks::WorkerLimits {
            concurrent: 1,
            fanout: 1,
        },
    )
    .await
    .unwrap();
    let rt = Runtime::start_with_native_policy(
        s.clone(),
        script.clone(),
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(2),
        },
        policy.clone(),
        host,
    )
    .await
    .unwrap();
    send(&s, &r).await;
    policy.activate();
    wait(&s, &r).await;
    turn.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
        .await
        .unwrap();
    let assigning = worker(&s, "preparer").await;
    // Both the cancellation transaction and another whole foreground turn must
    // finish with the actual OS preparation worker still blocked.
    tokio::time::timeout(
        Duration::from_secs(5),
        s.execute(
            "cancel-preparer",
            Command::Cancel {
                target_id: assigning.agent_id.clone(),
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    send(&s, &r).await;
    let available = tokio::time::timeout(Duration::from_secs(2), wait(&s, &r))
        .await
        .is_ok();
    let next = s
        .execute(
            "next",
            Command::Spawn {
                parent_id: r.clone(),
                name: "next".into(),
                prompt: "queued".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let held = s.claim(&next).await.unwrap().is_none();
    let shutdown = tokio::spawn(rt.shutdown());
    let pending = !shutdown.is_finished() && !gate.joined.load(Ordering::Acquire);
    gate.release();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(available, "cancelled preparation blocked foreground");
    assert!(held, "cancel freed an unjoined preparation's capacity");
    assert!(pending, "shutdown returned before the OS worker joined");
    assert!(gate.joined.load(Ordering::Acquire));
    assert_eq!(
        s.snapshot(&assigning.agent_id).await.unwrap().agent.state,
        AgentState::Cancelled
    );
    assert!(results(&s, &assigning.agent_id).await.is_empty());
    assert!(
        !s.agents()
            .await
            .unwrap()
            .iter()
            .any(|a| a.name == "must-not-start")
    );
    assert!(
        s.claim(&next).await.unwrap().is_some(),
        "joined preparation leaked capacity"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_and_drop_fence_preparation_before_join_and_never_accept_late_assignment() {
    if !isolated("shutdown_and_drop_fence_preparation_before_join_and_never_accept_late_assignment")
    {
        return;
    }
    for dropped in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let s = Store::memory().await.unwrap();
        let r = root(&s).await;
        let script = Arc::new(Script::default());
        script.set(
            "root",
            vec![
                call(
                    "delegate_task",
                    json!({"tasks":[
                        {"name":"must-not-start","prompt":"fenced","working_directory":"blocked"}
                    ]}),
                ),
                done(),
            ],
        );
        let (gate, _release_on_failure) = preparation_gate();
        let host = Arc::new(ThreadPreparingHost(gate.clone()));
        let policy = s
            .native_policy(
                &r,
                OrdinaryNativeHost::new().tools(),
                OrdinaryNativeHost::execution(temp.path()).await.unwrap(),
            )
            .await
            .unwrap();
        let rt = Runtime::start_with_native_policy(
            s.clone(),
            script.clone(),
            RuntimeConfig {
                max_workers: 1,
                poll_interval: Duration::from_millis(2),
            },
            policy.clone(),
            host.clone(),
        )
        .await
        .unwrap();
        send(&s, &r).await;
        policy.activate();
        tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
            .await
            .unwrap();
        let shutdown = if dropped {
            drop(rt);
            None
        } else {
            Some(tokio::spawn(rt.shutdown()))
        };
        // Durable state is the supervisor's acknowledgement of stop, not a sleep
        // or an assumption that the shutdown task was polled.
        let fenced = tokio::time::timeout(
            Duration::from_secs(2),
            state_is(&s, &r, AgentState::NeedsAttention),
        )
        .await
        .is_ok();
        let pending = shutdown.as_ref().is_none_or(|s| !s.is_finished());
        let joined_early = gate.joined.load(Ordering::Acquire);
        let lease_held = Runtime::start_with_native_policy(
            s.clone(),
            script.clone(),
            RuntimeConfig::default(),
            policy.clone(),
            host.clone(),
        )
        .await
        .is_err();
        gate.release();
        if let Some(shutdown) = shutdown {
            tokio::time::timeout(Duration::from_secs(5), shutdown)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        } else {
            // A dropped Runtime still owns a draining supervisor. Wait for its
            // lease via the normal constructor, then explicitly join that idle runtime.
            let next = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    match Runtime::start_with_native_policy(
                        s.clone(),
                        script.clone(),
                        RuntimeConfig::default(),
                        policy.clone(),
                        host.clone(),
                    )
                    .await
                    {
                        Ok(rt) => break rt,
                        Err(_) => tokio::task::yield_now().await,
                    }
                }
            })
            .await
            .unwrap();
            next.shutdown().await.unwrap();
        }
        assert!(
            fenced,
            "supervisor did not acknowledge stop before OS preparation release"
        );
        assert!(pending && !joined_early && lease_held);
        assert!(gate.joined.load(Ordering::Acquire));
        assert_eq!(s.agents().await.unwrap().len(), 1);
        assert!(results(&s, &r).await.is_empty());
        assert_eq!(script.requests.lock().unwrap().len(), 1);
        assert_eq!(
            s.invocations(&r, 0, 100).await.unwrap()[0].state,
            InvocationState::Unknown
        );
    }
}
