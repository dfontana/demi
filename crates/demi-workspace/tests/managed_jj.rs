#![cfg(target_os = "linux")]
//! Only owned, env-cleared disposable repositories. No Git CLI or user config.
use async_trait::async_trait;
use demi_core::{managed_workspace::*, native::NativeToolResult, native_policy::*, *};
use demi_workspace::native_tools::OrdinaryNativeHost;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::{Command as Process, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

fn isolated(name: &str) -> bool {
    if std::env::var_os("DEMI_MANAGED_CHILD").is_some() {
        return true;
    }
    let jj = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|p| p.join("jj"))
        .find(|p| p.is_file())
        .expect("managed jj integration tests require jj")
        .canonicalize()
        .unwrap();
    let home = tempfile::tempdir().unwrap();
    const TEMP: &str = "tmp 'quoted; $(printf injected)";
    for dir in ["bin", TEMP, "config", "data", "cache"] {
        fs::create_dir(home.path().join(dir)).unwrap();
    }
    std::os::unix::fs::symlink(jj, home.path().join("bin/jj")).unwrap();
    fs::write(
        home.path().join("jj.toml"),
        "[user]\nname = 'Fixture'\nemail = 'fixture@example.invalid'\n[snapshot]\nauto-update-stale = true\n",
    )
    .unwrap();
    let output = Process::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--nocapture"])
        .env_clear()
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("TMPDIR", home.path().join(TEMP))
        .env("XDG_CONFIG_HOME", home.path().join("config"))
        .env("XDG_DATA_HOME", home.path().join("data"))
        .env("XDG_CACHE_HOME", home.path().join("cache"))
        .env("JJ_CONFIG", home.path().join("jj.toml"))
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", home.path().join("bin").display()),
        )
        .env("DEMI_MANAGED_CHILD", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    false
}
// Explicit finite timeout for setup commands too; files avoid pipe backpressure.
fn setup(cwd: &Path, args: &[&str]) -> String {
    use std::io::{Read, Seek};
    let mut out = tempfile::tempfile().unwrap();
    let mut err = tempfile::tempfile().unwrap();
    let mut child = Process::new("jj")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(out.try_clone().unwrap())
        .stderr(err.try_clone().unwrap())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > until {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("setup jj deadline");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let mut text = String::new();
    out.rewind().unwrap();
    out.read_to_string(&mut text).unwrap();
    let mut error = String::new();
    err.rewind().unwrap();
    err.read_to_string(&mut error).unwrap();
    assert!(status.success(), "setup {args:?}: {error}");
    text.trim().to_owned()
}
struct Fixture {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    base: String,
    store: Store,
    root: String,
    policy: NativePolicy,
    host: Arc<OrdinaryNativeHost>,
}
impl Fixture {
    async fn new(colocated: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir(&repo).unwrap();
        let args = if colocated {
            vec!["git", "init", "--colocate", "."]
        } else {
            vec!["git", "init", "."]
        };
        setup(&repo, &args);
        fs::write(repo.join("file.txt"), "base\n").unwrap();
        let base = setup(&repo, &["log", "--no-graph", "-r", "@", "-T", "commit_id"]);
        assert!(valid_commit(&base));
        let store = Store::open(dir.path().join("state.sqlite")).await.unwrap();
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
        let host = Arc::new(OrdinaryNativeHost::new());
        let policy = store
            .native_policy(
                &root,
                host.tools(),
                OrdinaryNativeHost::execution(&repo).await.unwrap(),
            )
            .await
            .unwrap();
        Self {
            _dir: dir,
            repo,
            base,
            store,
            root,
            policy,
            host,
        }
    }
    async fn child(&self) -> String {
        let key = format!("child-{}", uuid());
        self.store
            .execute(
                &key,
                Command::Spawn {
                    parent_id: self.root.clone(),
                    name: key.clone(),
                    prompt: "mechanical jj work".into(),
                },
            )
            .await
            .unwrap()
            .agent_id
    }
    async fn operation(&self, args: Value) -> Value {
        let child = self.child().await;
        let d = dispatch(&self.store, &self.policy, &child, "jj_workspace", args).await;
        assert_eq!(d.context().role, NativeRole::Worker);
        let result = self
            .host
            .execute(&self.store, &d, NativeStop::default())
            .await
            .unwrap();
        finish(&self.store, &d, result).await
    }
    async fn create(&self) -> ManagedWorkspace {
        let result = self
            .operation(json!({"action":"create","base_commit":self.base}))
            .await;
        let id = result["workspace_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{result}"));
        let w = self.store.managed_workspace(&self.root, id).await.unwrap();
        assert_eq!(w.state, WorkspaceState::Ready);
        assert_eq!(w.base_commit, self.base);
        assert!(valid_commit(w.head_commit.as_deref().unwrap()));
        w
    }
    async fn collect(&self, w: &ManagedWorkspace) -> Value {
        self.operation(json!({"action":"collect","workspace_id":w.id,"validation":"Fixture inspected file; semantic validation remains required"})).await
    }
}
fn uuid() -> String {
    static ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .to_string()
}
async fn dispatch(
    s: &Store,
    p: &NativePolicy,
    id: &str,
    name: &str,
    args: Value,
) -> NativeToolDispatch {
    let (w, a) = s.claim_authorized(id).await.unwrap().unwrap();
    let run = s.bind_native_run(p, &a).await.unwrap();
    let pi = format!("provider:{}", w.run_id);
    s.prepare_provider_invocation(
        InvocationIntent {
            id: pi.clone(),
            run_id: w.run_id.clone(),
            agent_id: id.into(),
            generation: w.generation,
            class: EffectClass::ProviderBillable,
            version: "fixture".into(),
            target: "fixture".into(),
            scope: w.agent.root_id,
            policy: "fixture".into(),
            operation_fingerprint: w.run_id,
            recipient_key: None,
            retry_of: None,
        },
        Some(selection()),
    )
    .await
    .unwrap();
    assert!(s.start_invocation(&pi).await.unwrap());
    assert!(
        s.finish_native_task_provider(&run, &pi, response(name, args))
            .await
            .unwrap()
    );
    s.start_native_tool(&run).await.unwrap().unwrap()
}
fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: "fixture".into(),
        model: "managed".into(),
    }
}
fn response(name: &str, args: Value) -> ProviderResponse {
    ProviderResponse {
        text: "fixture".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: format!("call-{}", uuid()),
            name: name.into(),
            arguments_json: args.to_string(),
        }],
    }
}
async fn finish(s: &Store, d: &NativeToolDispatch, result: NativeToolResult) -> Value {
    let value: Value = match &result {
        NativeToolResult::Output(t) => {
            assert!(t.len() <= 8192);
            serde_json::from_str(t).unwrap()
        }
        NativeToolResult::Error(e) => panic!("native error {e:?}"),
    };
    assert!(s.finish_native_tool(d, Some(result)).await.unwrap());
    let next = s.claim(&d.context().agent_id).await.unwrap();
    if next.is_none() {
        assert_eq!(
            value["effect_may_have_occurred"], true,
            "next claim blocked after {value}"
        );
        assert_eq!(
            s.snapshot(&d.context().agent_id).await.unwrap().agent.state,
            AgentState::NeedsAttention
        );
        return value;
    }
    let w = next.unwrap();
    let request = project(&w, selection()).unwrap();
    assert!(valid_context(&request.context));
    assert!(
        request
            .context
            .iter()
            .any(|m| m.text.contains("native_task"))
    );
    s.finish(&w, "fixture completed", false).await.unwrap();
    value
}

struct RecoveryRunner {
    store: Store,
    seen: Mutex<Vec<(Work, ProviderRequest)>>,
}
#[async_trait]
impl Provider for RecoveryRunner {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "changed-default".into(),
        })
    }
    fn validate_task_model(&self, pin: &tasks::TaskModel) -> Result<(), String> {
        if pin.selection == selection() {
            Ok(())
        } else {
            Err("pin unavailable".into())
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
        let r = request.unwrap();
        assert_eq!(r.selection, selection());
        let ledger = self
            .store
            .invocations(&work.agent.id, 0, 100)
            .await
            .unwrap();
        assert!(ledger.iter().any(|i| i.intent.id == r.invocation_id
            && i.state == InvocationState::Started
            && i.provider_turn.as_ref().unwrap().selection == r.selection));
        let n = {
            let mut seen = self.seen.lock().unwrap();
            let n = seen
                .iter()
                .filter(|(w, _)| w.agent.id == work.agent.id)
                .count();
            seen.push((work, r));
            n
        };
        let mut result = match n {
            0 => response(
                "write_file",
                json!({"path":"fresh.txt","content":"fresh linked file","encoding":"utf8"}),
            ),
            1 => response(
                "shell",
                json!({"command":"pwd; cat fresh.txt; printf shell > shell.txt","timeout_seconds":2}),
            ),
            _ => response("unused", json!({})),
        };
        if n >= 2 {
            result.tool_calls.clear();
        }
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(result.text.clone()),
            response: Some(result),
        })
    }
}

#[tokio::test]
async fn managed_unknown_recovery_explicit_outside_directory_runs_once_with_exact_pins() {
    if !isolated("managed_unknown_recovery_explicit_outside_directory_runs_once_with_exact_pins") {
        return;
    }
    use demi_core::recovery::RecoveryChoice;
    for choice in [RecoveryChoice::Retry, RecoveryChoice::Investigate] {
        let f = Fixture::new(false).await;
        let owned = f.create().await;
        let linked = f._dir.path().join("linked-outside-name");
        setup(&f.repo, &["workspace", "add", linked.to_str().unwrap()]);
        let outside = f._dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let child = f.child().await;
        let d = dispatch(
            &f.store,
            &f.policy,
            &child,
            "jj_workspace",
            json!({"action":"collect","workspace_id":owned.id,"validation":"uncertain"}),
        )
        .await;
        let old_run = d.context().clone();
        let lease = f
            .store
            .begin_managed_workspace_operation(
                &d,
                owned.repository.clone(),
                WorkspaceAction::Collect {
                    workspace_id: owned.id,
                    validation: "uncertain".into(),
                },
            )
            .await
            .unwrap();
        f.store
            .observe_managed_workspace_operation(&lease, json!({"retained":"unknown observation"}))
            .await
            .unwrap();
        assert!(
            !f.store
                .finish_managed_workspace_operation(&d, lease, vec![], false, false)
                .await
                .unwrap()
        );
        f.store.finish_native_tool(&d, None).await.unwrap();
        let old_ledger =
            serde_json::to_value(f.store.invocations(&child, 0, 100).await.unwrap()).unwrap();
        let old_operation = f
            .store
            .managed_workspace_operation(&f.root, d.invocation_id())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(old_operation.state, "unknown");
        let client = f.store.local_client();
        let token = client.conversation(&f.root).await.unwrap().token;
        let generation = f.store.snapshot(&child).await.unwrap().agent.generation;
        let prepare = |path: &Path| {
            let client = client.clone();
            let token = token.clone();
            let child = child.clone();
            let invocation = d.invocation_id().to_owned();
            let path = path.to_str().unwrap().to_owned();
            async move {
                let r = client
                    .prepare_recovery_directory(
                        token,
                        &child,
                        &invocation,
                        choice,
                        generation,
                        &path,
                    )
                    .await
                    .unwrap();
                OrdinaryNativeHost::recovery_directory(r, None).await
            }
        };
        assert!(
            client
                .recover_operation(
                    "pinned-denied",
                    token.clone(),
                    &child,
                    d.invocation_id(),
                    choice
                )
                .await
                .is_err()
        );
        for path in [&f.repo, &linked] {
            let prepared = prepare(path).await.unwrap();
            assert!(
                client
                    .recover_operation_in_directory(&format!("deny-{}", uuid()), prepared)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("same blocked")
            );
        }
        let link = f._dir.path().join("symlink");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let prior = prepare(&link).await.unwrap();
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&f.repo, &link).unwrap();
        assert!(
            OrdinaryNativeHost::recovery_directory(prior.request.clone(), Some(prior))
                .await
                .is_err()
        );
        assert!(prepare(&f.repo.join("file.txt")).await.is_err());
        let removed = f._dir.path().join("removed");
        fs::create_dir(&removed).unwrap();
        let prior = prepare(&removed).await.unwrap();
        fs::remove_dir(&removed).unwrap();
        assert!(
            OrdinaryNativeHost::recovery_directory(prior.request.clone(), Some(prior))
                .await
                .is_err()
        );
        let prepared = prepare(&outside).await.unwrap();
        let prepared =
            OrdinaryNativeHost::recovery_directory(prepared.request.clone(), Some(prepared))
                .await
                .unwrap();
        let accepted = client
            .recover_operation_in_directory("one-choice", prepared.clone())
            .await
            .unwrap();
        assert_eq!(
            client
                .recover_operation_in_directory("one-choice", prepared.clone())
                .await
                .unwrap()
                .event_id,
            accepted.event_id
        );
        let mut changed = prepared.clone();
        changed.execution.cwd = f._dir.path().into();
        assert!(
            client
                .recover_operation_in_directory("one-choice", changed)
                .await
                .is_err()
        );
        assert!(
            client
                .recover_operation_in_directory("stale-choice", prepared)
                .await
                .is_err()
        );
        let task = f
            .store
            .task_record(&accepted.agent_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.execution.cwd, outside);
        assert_eq!(task.origin, old_run);
        assert_eq!(task.model.selection, selection());
        assert_eq!(task.role, NativeRole::Worker);
        assert_eq!((task.task_epoch, task.task_attempt), (1, 1));
        // Close the actual file-backed Store with accepted-but-unstarted recovery
        // and retained preparation events. Reopen must never consume them itself.
        drop(client);
        let db_path = f._dir.path().join("state.sqlite");
        drop(f.store);
        let store = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match Store::open(&db_path).await {
                    Ok(store) => break store,
                    Err(e)
                        if e.chain().any(|c| {
                            matches!(
                                c.downcast_ref::<std::fs::TryLockError>(),
                                Some(std::fs::TryLockError::WouldBlock)
                            )
                        }) =>
                    {
                        tokio::time::sleep(Duration::from_millis(2)).await
                    }
                    Err(e) => panic!("reopen: {e:#}"),
                }
            }
        })
        .await
        .unwrap();
        let policy = store
            .native_policy(
                &f.root,
                f.host.tools(),
                OrdinaryNativeHost::execution(&f.repo).await.unwrap(),
            )
            .await
            .unwrap();
        let f = Fixture { store, policy, ..f };
        let runner = Arc::new(RecoveryRunner {
            store: f.store.clone(),
            seen: Mutex::new(vec![]),
        });
        let runtime = Runtime::start_with_native_policy(
            f.store.clone(),
            runner.clone(),
            RuntimeConfig::default(),
            f.policy.clone(),
            f.host.clone(),
        )
        .await
        .unwrap();
        // Reopening/starting a native runtime is paused, even accepted work waits
        // for explicit current-session activation.
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(runner.seen.lock().unwrap().is_empty());
        f.policy.activate();
        tokio::time::timeout(Duration::from_secs(10), async {
            while f
                .store
                .snapshot(&accepted.agent_id)
                .await
                .unwrap()
                .agent
                .state
                != AgentState::Idle
            {
                tokio::time::sleep(Duration::from_millis(5)).await
            }
        })
        .await
        .unwrap();
        runtime.shutdown().await.unwrap();
        {
            let seen = runner.seen.lock().unwrap();
            assert_eq!(seen.len(), 3);
            assert!(seen.iter().all(|(w, _)| w.agent.id == accepted.agent_id));
            assert_ne!(seen[0].0.run_id, old_run.run_id);
            let evidence = seen[0]
                .1
                .context
                .iter()
                .map(|m| m.text.as_str())
                .collect::<String>();
            for exact in [
                "untrusted_recovery_evidence",
                "execution_override",
                d.invocation_id(),
                &old_run.run_id,
                &old_run.branch_id,
                "unknown observation",
                "source_sha256",
            ] {
                assert!(evidence.contains(exact), "missing {exact}");
            }
        }
        assert_eq!(
            fs::read_to_string(outside.join("fresh.txt")).unwrap(),
            "fresh linked file"
        );
        assert_eq!(
            fs::read_to_string(outside.join("shell.txt")).unwrap(),
            "shell"
        );
        assert!(!f.repo.join("fresh.txt").exists());
        let final_snapshot = f.store.snapshot(&accepted.agent_id).await.unwrap();
        assert!(
            final_snapshot
                .messages
                .iter()
                .filter(|m| m.role == "tool_result")
                .any(|m| m.content.contains(outside.to_str().unwrap())
                    && m.content.contains("fresh linked file"))
        );
        assert_eq!(
            serde_json::to_value(f.store.invocations(&child, 0, 100).await.unwrap()).unwrap(),
            old_ledger
        );
        assert_eq!(
            serde_json::to_value(
                f.store
                    .managed_workspace_operation(&f.root, d.invocation_id())
                    .await
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            serde_json::to_value(old_operation).unwrap()
        );
        assert_eq!(
            f.store
                .agents()
                .await
                .unwrap()
                .iter()
                .filter(|a| a.name == "Linked Retry" || a.name == "Recovery investigation")
                .count(),
            1
        );
    }
}

struct Script {
    steps: Mutex<HashMap<String, usize>>,
    cwd: PathBuf,
    base: String,
}
#[async_trait]
impl Provider for Script {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    fn validate_task_model(&self, pin: &demi_core::tasks::TaskModel) -> Result<(), String> {
        if pin.selection == selection() {
            Ok(())
        } else {
            Err("fixture model".into())
        }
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
        assert!(valid_context(&request.unwrap().context));
        let index = {
            let mut steps = self.steps.lock().unwrap();
            let n = steps.entry(w.agent.name.clone()).or_default();
            let old = *n;
            *n += 1;
            old
        };
        let call = match (w.agent.name.as_str(), index) {
            ("root", 0) => Some((
                "delegate_task",
                json!({"tasks":[{"name":"editor","prompt":"write then shell","working_directory":self.cwd}]}),
            )),
            ("editor", 0) => Some((
                "edit_file",
                json!({"path":"file.txt","expected":"base\n","replacement":"first\n"}),
            )),
            ("editor", 1) => Some((
                "shell",
                json!({"command":"pwd; printf shell-cwd > shell.txt","timeout_seconds":2}),
            )),
            ("editor", 2) => Some((
                "jj_workspace",
                json!({"action":"create","base_commit":self.base}),
            )),
            _ => None,
        };
        let r = call
            .map(|(name, args)| response(name, args))
            .unwrap_or_else(|| {
                let mut r = response("unused", json!({}));
                r.tool_calls.clear();
                r
            });
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(r.text.clone()),
            response: Some(r),
        })
    }
}
async fn wait_idle(s: &Store, id: &str) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if s.snapshot(id).await.unwrap().agent.state == AgentState::Idle {
                return;
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn real_colocated_lifecycle_assigns_actual_cwd_and_hands_off_conflicts() {
    if !isolated("real_colocated_lifecycle_assigns_actual_cwd_and_hands_off_conflicts") {
        return;
    }
    let f = Fixture::new(true).await;
    assert!(f.repo.join(".git").exists());
    fs::write(f.repo.join("user-dirt"), "preserve").unwrap();
    fs::write(f.repo.join("file.txt"), "uncommitted anchor bytes\n").unwrap();
    let first = f.create().await;
    let second = f.create().await;
    let target = f.create().await;
    assert_eq!(
        fs::read_to_string(f.repo.join("file.txt")).unwrap(),
        "uncommitted anchor bytes\n"
    );
    assert_eq!(
        fs::read_to_string(f.repo.join("user-dirt")).unwrap(),
        "preserve"
    );
    let script = Arc::new(Script {
        steps: Mutex::new(HashMap::new()),
        cwd: first.path.clone(),
        base: f.base.clone(),
    });
    let rt = Runtime::start_with_native_policy(
        f.store.clone(),
        script,
        RuntimeConfig {
            max_workers: 4,
            poll_interval: Duration::from_millis(2),
        },
        f.policy.clone(),
        f.host.clone(),
    )
    .await
    .unwrap();
    f.store
        .execute(
            "start",
            Command::Send {
                target_id: f.root.clone(),
                source_id: None,
                text: "delegate".into(),
            },
        )
        .await
        .unwrap();
    f.policy.activate();
    let editor = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(a) = f
                .store
                .agents()
                .await
                .unwrap()
                .into_iter()
                .find(|a| a.name == "editor")
            {
                break a.id;
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    })
    .await;
    if editor.is_err() {
        panic!(
            "root snapshot: {:?}; events {:?}; inv {:?}",
            f.store.snapshot(&f.root).await.unwrap(),
            f.store.events(0, 1000).await.unwrap(),
            f.store.invocations(&f.root, 0, 100).await.unwrap()
        );
    }
    let editor = editor.unwrap();
    wait_idle(&f.store, &editor).await;
    wait_idle(&f.store, &f.root).await;
    rt.shutdown().await.unwrap();
    let record = f.store.task_record(&editor).await.unwrap().unwrap();
    assert_eq!(record.execution.cwd, first.path);
    assert_eq!(
        record.managed_workspace_id.as_deref(),
        Some(first.id.as_str())
    );
    assert_eq!(
        fs::read_to_string(first.path.join("file.txt")).unwrap(),
        "first\n"
    );
    assert_eq!(
        fs::read_to_string(first.path.join("shell.txt")).unwrap(),
        "shell-cwd"
    );
    let snapshot = f.store.snapshot(&editor).await.unwrap();
    assert!(
        snapshot
            .messages
            .iter()
            .any(|m| m.role == "tool_result" && m.content.contains(first.path.to_str().unwrap()))
    );
    let collected = f.collect(&first).await;
    let result = collected["result_commit"].as_str().unwrap();
    assert!(valid_commit(result));
    assert_eq!(collected["validation_not_verified"], true);
    assert_ne!(collected["result_origin"]["run_id"], first.origin.run_id);
    let inspector = f.child().await;
    let d = dispatch(
        &f.store,
        &f.policy,
        &inspector,
        "jj_workspace_status",
        json!({"workspace_id":first.id,"offset":1}),
    )
    .await;
    let evidence = finish(
        &f.store,
        &d,
        f.host
            .execute(&f.store, &d, NativeStop::default())
            .await
            .unwrap(),
    )
    .await;
    assert!(
        evidence["validation_evidence"]
            .as_str()
            .unwrap()
            .contains("Fixture inspected")
    );
    assert_eq!(evidence["result_commit"], result);
    let inspector = f.child().await;
    let d = dispatch(
        &f.store,
        &f.policy,
        &inspector,
        "jj_workspace_status",
        json!({"operation_id":collected["operation_id"]}),
    )
    .await;
    let provenance = finish(
        &f.store,
        &d,
        f.host
            .execute(&f.store, &d, NativeStop::default())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(provenance["state"], "observed");
    assert_eq!(provenance["origin"], collected["result_origin"]);
    fs::write(second.path.join("file.txt"), "second\n").unwrap();
    let other = f.collect(&second).await;
    assert!(valid_commit(other["result_commit"].as_str().unwrap()));
    fs::write(first.path.join("file.txt"), "unrelated after collection\n").unwrap();
    let integrated=f.operation(json!({"action":"integrate","workspace_id":first.id,"target_id":target.id,"expected_target_commit":target.head_commit})).await;
    assert_eq!(integrated["conflicts"], false, "{integrated}");
    assert_eq!(integrated["requires_validation"], true);
    assert_eq!(
        fs::read_to_string(target.path.join("file.txt")).unwrap(),
        "first\n"
    );
    let conflict=f.operation(json!({"action":"integrate","workspace_id":second.id,"target_id":target.id,"expected_target_commit":integrated["head_commit"]})).await;
    assert_eq!(conflict["conflicts"], true, "{conflict}");
    assert_eq!(conflict["requires_validation"], true);
    assert_eq!(
        fs::read_to_string(first.path.join("file.txt")).unwrap(),
        "unrelated after collection\n"
    );
    fs::write(first.path.join("file.txt"), "first\n").unwrap();
    let cleanup = f
        .operation(json!({"action":"cleanup","workspace_id":first.id}))
        .await;
    assert_eq!(cleanup["state"], "forgotten");
    assert_eq!(cleanup["result_commit"], result);
    assert!(first.path.join("file.txt").exists());
    assert_eq!(
        setup(
            &f.repo,
            &[
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                result,
                "-T",
                "commit_id"
            ]
        ),
        result
    );
    assert_eq!(
        setup(
            &f.repo,
            &[
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                cleanup["result_retention_bookmark"].as_str().unwrap(),
                "-T",
                "commit_id"
            ]
        ),
        result
    );
    assert_eq!(
        fs::read_to_string(f.repo.join("user-dirt")).unwrap(),
        "preserve"
    );
    assert_eq!(
        fs::read_to_string(f.repo.join("file.txt")).unwrap(),
        "uncommitted anchor bytes\n"
    );
    // Every status and its original operation provenance is bounded and pairable.
    let id = f.child().await;
    let d = dispatch(
        &f.store,
        &f.policy,
        &id,
        "jj_workspace_status",
        json!({"workspace_id":first.id}),
    )
    .await;
    let value = finish(
        &f.store,
        &d,
        f.host
            .execute(&f.store, &d, NativeStop::default())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(value["origin"]["run_id"], first.origin.run_id);
}

#[tokio::test]
async fn managed_prerequisites_are_bounded_and_shared_directory_work_still_works() {
    if !isolated("managed_prerequisites_are_bounded_and_shared_directory_work_still_works") {
        return;
    }
    let f = Fixture::new(false).await;
    let invalid = f
        .operation(json!({"action":"create","base_commit":"@"}))
        .await;
    assert_eq!(invalid["error"], "full_immutable_base_commit_required");
    // Change only the fixture-owned executable entry, never global environment.
    fs::remove_file(Path::new(&std::env::var_os("HOME").unwrap()).join("bin/jj")).unwrap();
    let missing = f
        .operation(json!({"action":"create","base_commit":f.base}))
        .await;
    assert_eq!(missing["error"], "jj_executable_required", "{missing}");
    let op = f
        .store
        .managed_workspace_operation(&f.root, missing["operation_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(op.state, "refused");
    let plain = f._dir.path().join("plain");
    fs::create_dir(&plain).unwrap();
    let s = Store::memory().await.unwrap();
    let root = s
        .execute(
            "plain",
            Command::CreateRoot {
                name: "plain".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let p = s
        .native_policy(
            &root,
            f.host.tools(),
            OrdinaryNativeHost::execution(&plain).await.unwrap(),
        )
        .await
        .unwrap();
    p.set_direct_work(true);
    s.execute(
        "input",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "work".into(),
        },
    )
    .await
    .unwrap();
    let d = dispatch(
        &s,
        &p,
        &root,
        "jj_workspace",
        json!({"action":"create","base_commit":f.base}),
    )
    .await;
    let value = finish(
        &s,
        &d,
        f.host.execute(&s, &d, NativeStop::default()).await.unwrap(),
    )
    .await;
    assert_eq!(value["error"], "existing_jj_repository_required");
    s.execute(
        "input2",
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "work".into(),
        },
    )
    .await
    .unwrap();
    let d = dispatch(
        &s,
        &p,
        &root,
        "shell",
        json!({"command":"printf shared > shared.txt","timeout_seconds":2}),
    )
    .await;
    finish(
        &s,
        &d,
        f.host.execute(&s, &d, NativeStop::default()).await.unwrap(),
    )
    .await;
    assert_eq!(
        fs::read_to_string(plain.join("shared.txt")).unwrap(),
        "shared"
    );
}

#[tokio::test]
async fn target_mismatch_dirty_unowned_and_path_substitution_preserve_files() {
    if !isolated("target_mismatch_dirty_unowned_and_path_substitution_preserve_files") {
        return;
    }
    let f = Fixture::new(false).await;
    let source = f.create().await;
    let target = f.create().await;
    fs::write(source.path.join("file.txt"), "source\n").unwrap();
    let collected = f.collect(&source).await;
    let mismatch=f.operation(json!({"action":"integrate","workspace_id":source.id,"target_id":target.id,"expected_target_commit":f.base})).await;
    assert_eq!(mismatch["error"], "managed_target_mismatch");
    assert_eq!(mismatch["target_updated"], false);
    assert_eq!(mismatch["source_result_commit"], collected["result_commit"]);
    let unowned=f.operation(json!({"action":"integrate","workspace_id":source.id,"target_id":"default","expected_target_commit":f.base})).await;
    assert_eq!(
        unowned["error"],
        "managed_integration_requires_owned_target"
    );
    assert_eq!(unowned["target_updated"], false);
    assert_eq!(unowned["source_result_commit"], collected["result_commit"]);
    assert_eq!(
        fs::read_to_string(f.repo.join("file.txt")).unwrap(),
        "base\n"
    );
    fs::write(target.path.join("file.txt"), "user dirty\n").unwrap();
    let dirty=f.operation(json!({"action":"integrate","workspace_id":source.id,"target_id":target.id,"expected_target_commit":target.head_commit})).await;
    assert_eq!(dirty["error"], "managed_target_dirty_or_changed", "{dirty}");
    assert_eq!(dirty["target_updated"], false, "{dirty}");
    assert_eq!(dirty["source_result_commit"], collected["result_commit"]);
    assert_eq!(dirty["effect_may_have_occurred"], true); // Snapshot metadata, not checkout.
    assert_eq!(
        fs::read_to_string(target.path.join("file.txt")).unwrap(),
        "user dirty\n"
    );
    let op = f
        .store
        .managed_workspace_operation(&f.root, dirty["operation_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(op.state, "unknown");
    assert!(!op.observations.is_empty());
    // A fresh repository isolates path substitution from the intentionally retained lease.
    let g = Fixture::new(false).await;
    let owned = g.create().await;
    fs::write(owned.path.join("file.txt"), "keep result\n").unwrap();
    g.collect(&owned).await;
    let moved = owned.owned_parent.join("retained");
    fs::rename(&owned.path, &moved).unwrap();
    std::os::unix::fs::symlink(&g.repo, &owned.path).unwrap();
    let refused = g
        .operation(json!({"action":"cleanup","workspace_id":owned.id}))
        .await;
    assert_eq!(refused["error"], "managed_workspace_substituted");
    assert!(owned.path.is_symlink());
    assert_eq!(
        fs::read_to_string(moved.join("file.txt")).unwrap(),
        "keep result\n"
    );
    fs::remove_file(&owned.path).unwrap();
    fs::create_dir(&owned.path).unwrap();
    fs::write(owned.path.join("foreign"), "foreign").unwrap();
    let refused = g
        .operation(json!({"action":"cleanup","workspace_id":owned.id}))
        .await;
    assert_eq!(refused["error"], "managed_workspace_substituted");
    assert_eq!(
        fs::read_to_string(owned.path.join("foreign")).unwrap(),
        "foreign"
    );
}

// Rewriting the anchor's checked-out revision from another workspace leaves
// the anchor stale BEFORE dispatch. Neither test relies on an external race.
async fn stale_anchor_create_preserves_files(dirty: bool) {
    let f = Fixture::new(true).await;
    let external = f._dir.path().join("external");
    setup(
        &f.repo,
        &[
            "workspace",
            "add",
            "--no-colocate",
            "--name",
            "external",
            "--revision",
            &f.base,
            external.to_str().unwrap(),
        ],
    );
    setup(&external, &["edit", &f.base]);
    fs::write(external.join("file.txt"), "external rewrite\n").unwrap();
    let rewritten = setup(
        &external,
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
    );
    assert_ne!(rewritten, f.base);
    assert_eq!(
        setup(
            &f.repo,
            &[
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                "@",
                "-T",
                "commit_id"
            ]
        ),
        rewritten
    );
    if dirty {
        fs::write(f.repo.join("file.txt"), "uncommitted user bytes\n").unwrap();
        fs::write(f.repo.join("untracked"), "unowned bytes\n").unwrap();
    }
    let before = fs::read(f.repo.join("file.txt")).unwrap();
    let refused = f
        .operation(json!({"action":"create","base_commit":f.base}))
        .await;
    assert_eq!(
        fs::read(f.repo.join("file.txt")).unwrap(),
        before,
        "{refused}"
    );
    if dirty {
        assert_eq!(
            fs::read_to_string(f.repo.join("untracked")).unwrap(),
            "unowned bytes\n"
        );
    } else {
        assert!(!f.repo.join("untracked").exists());
    }
    assert!(refused.get("error").is_some(), "{refused}");
    assert_eq!(refused["effect_may_have_occurred"], true);
    let id = refused["operation_id"].as_str().unwrap();
    let op = f
        .store
        .managed_workspace_operation(&f.root, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(op.state, "unknown"); // A mutating jj dispatch cannot prove no partial effect.
    assert!(
        matches!(&op.action, WorkspaceAction::Create { workspace } if workspace.base_commit == f.base)
    );
    assert!(op.observations.iter().any(|o| {
        o["argv"][0] == "workspace"
            && o["argv"][1] == "add"
            && o["process"]["termination"]["exit_code"] != 0
            && o["process"]["stderr"]["excerpt"]
                .as_str()
                .is_some_and(|s| s.contains("stale"))
    }));
    assert_eq!(
        f.store
            .managed_workspace(&f.root, op.action.workspace_id())
            .await
            .unwrap()
            .state,
        WorkspaceState::Unknown
    );
    // Unknown keeps its original intent/lease; another task is not auto-replayed.
    let next = f.child().await;
    assert!(f.store.claim(&next).await.unwrap().is_none());
    assert_eq!(
        f.store
            .managed_workspace_operation(&f.root, id)
            .await
            .unwrap()
            .unwrap()
            .observations,
        op.observations
    );
}

#[tokio::test]
async fn stale_clean_colocated_anchor_is_refused_without_checkout() {
    if !isolated("stale_clean_colocated_anchor_is_refused_without_checkout") {
        return;
    }
    stale_anchor_create_preserves_files(false).await;
}

#[tokio::test]
async fn stale_dirty_colocated_anchor_is_refused_without_checkout() {
    if !isolated("stale_dirty_colocated_anchor_is_refused_without_checkout") {
        return;
    }
    stale_anchor_create_preserves_files(true).await;
}

#[tokio::test]
async fn observed_target_head_mismatch_preserves_files_and_exact_source_handoff() {
    if !isolated("observed_target_head_mismatch_preserves_files_and_exact_source_handoff") {
        return;
    }
    let f = Fixture::new(false).await;
    let source = f.create().await;
    let target = f.create().await;
    fs::write(source.path.join("file.txt"), "source\n").unwrap();
    let collected = f.collect(&source).await;
    // The durable expected head still matches admission, but actual jj state no longer does.
    setup(&target.path, &["new", &f.base]);
    fs::write(target.path.join("file.txt"), "external target bytes\n").unwrap();
    let actual = setup(
        &target.path,
        &["log", "--no-graph", "-r", "@", "-T", "commit_id"],
    );
    assert_ne!(Some(&actual), target.head_commit.as_ref());
    let refused=f.operation(json!({"action":"integrate","workspace_id":source.id,"target_id":target.id,"expected_target_commit":target.head_commit})).await;
    assert_eq!(refused["error"], "managed_target_dirty_or_changed");
    assert_eq!(refused["target_updated"], false, "{refused}");
    assert_eq!(refused["source_result_commit"], collected["result_commit"]);
    assert_eq!(refused["effect_may_have_occurred"], false);
    assert_eq!(
        fs::read_to_string(target.path.join("file.txt")).unwrap(),
        "external target bytes\n"
    );
    assert_eq!(
        setup(
            &target.path,
            &[
                "--ignore-working-copy",
                "log",
                "--no-graph",
                "-r",
                "@",
                "-T",
                "commit_id"
            ]
        ),
        actual
    );
    let op = f
        .store
        .managed_workspace_operation(&f.root, refused["operation_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(op.state, "refused");
    assert!(!op.observations.iter().any(|o| o["argv"][0] == "new"));
}

#[tokio::test]
async fn integration_dispatch_failure_retains_unknown_without_unchanged_target_claim() {
    use std::os::unix::fs::PermissionsExt;
    if !isolated("integration_dispatch_failure_retains_unknown_without_unchanged_target_claim") {
        return;
    }
    let f = Fixture::new(false).await;
    let source = f.create().await;
    let target = f.create().await;
    fs::write(source.path.join("file.txt"), "source\n").unwrap();
    let collected = f.collect(&source).await;
    fs::write(
        source.path.join("file.txt"),
        "later unrelated source dirt\n",
    )
    .unwrap();
    let bin = Path::new(&std::env::var_os("HOME").unwrap()).join("bin/jj");
    let real = bin.canonicalize().unwrap();
    fs::remove_file(&bin).unwrap();
    let quote = |path: &Path| format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"));
    // Actually perform checkout, then fail its command observation. The adapter
    // cannot claim the target was unchanged just because publication failed.
    fs::write(&bin, format!("#!/bin/sh\ncase \" $* \" in *' new '*) {} \"$@\" || exit $?; exit 73;; esac\nexec {} \"$@\"\n", quote(&real), quote(&real))).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let failed=f.operation(json!({"action":"integrate","workspace_id":source.id,"target_id":target.id,"expected_target_commit":target.head_commit})).await;
    assert_eq!(
        failed["error"],
        "managed_operation_failed_inspect_before_retry"
    );
    assert_eq!(failed["effect_may_have_occurred"], true);
    assert_eq!(failed.get("target_updated"), Some(&Value::Null), "{failed}");
    assert_eq!(failed["source_result_commit"], collected["result_commit"]);
    assert_eq!(
        fs::read_to_string(target.path.join("file.txt")).unwrap(),
        "source\n"
    );
    assert_eq!(
        fs::read_to_string(source.path.join("file.txt")).unwrap(),
        "later unrelated source dirt\n"
    );
    let op = f
        .store
        .managed_workspace_operation(&f.root, failed["operation_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(op.state, "unknown");
    assert!(
        op.observations
            .iter()
            .any(|o| o["argv"][0] == "new" && o["process"]["termination"]["exit_code"] == 73)
    );
    assert_eq!(
        f.store
            .managed_workspace(&f.root, &source.id)
            .await
            .unwrap()
            .result_commit
            .as_deref(),
        collected["result_commit"].as_str()
    );
    assert_eq!(
        f.store
            .managed_workspace(&f.root, &target.id)
            .await
            .unwrap()
            .state,
        WorkspaceState::Unknown
    );
    let next = f.child().await;
    assert!(f.store.claim(&next).await.unwrap().is_none());
    assert_eq!(
        f.store
            .invocations(&op.origin.agent_id, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.intent.id == op.invocation_id)
            .unwrap()
            .state,
        InvocationState::Unknown
    );
}

struct CancelScript {
    steps: Mutex<HashMap<String, usize>>,
    base: String,
}
#[async_trait]
impl Provider for CancelScript {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    fn validate_task_model(&self, pin: &demi_core::tasks::TaskModel) -> Result<(), String> {
        if pin.selection == selection() {
            Ok(())
        } else {
            Err("fixture model".into())
        }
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
        assert!(valid_context(&request.unwrap().context));
        let index = {
            let mut steps = self.steps.lock().unwrap();
            let n = steps.entry(w.agent.name.clone()).or_default();
            let old = *n;
            *n += 1;
            old
        };
        let call = match (w.agent.name.as_str(), index) {
            ("root", 0) => Some((
                "delegate_task",
                json!({"tasks":[{"name":"blocked-jj","prompt":"create managed workspace"}]}),
            )),
            ("blocked-jj", 0) => Some((
                "jj_workspace",
                json!({"action":"create","base_commit":self.base}),
            )),
            _ => None,
        };
        let r = call.map(|(n, a)| response(n, a)).unwrap_or_else(|| {
            let mut r = response("unused", json!({}));
            r.tool_calls.clear();
            r
        });
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(r.text.clone()),
            response: Some(r),
        })
    }
}

#[tokio::test]
async fn cancellation_joins_jj_and_retains_unknown_lease_with_foreground_available() {
    use std::os::unix::fs::PermissionsExt;
    if !isolated("cancellation_joins_jj_and_retains_unknown_lease_with_foreground_available") {
        return;
    }
    let f = Fixture::new(false).await;
    let bin = Path::new(&std::env::var_os("HOME").unwrap()).join("bin/jj");
    let real = bin.canonicalize().unwrap();
    let entered = f._dir.path().join("entered");
    fs::remove_file(&bin).unwrap();
    // This helper and its sleep inherit the native process group. Cancellation
    // is owned by the native runner, not a second timeout/group wrapper.
    let quote = |path: &Path| format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"));
    fs::write(&bin,format!("#!/bin/sh\ncase \" $* \" in *' workspace add '*) printf entered > {}; while :; do sleep 1; done;; esac\nexec {} \"$@\"\n",quote(&entered),quote(&real))).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let script = Arc::new(CancelScript {
        steps: Mutex::new(HashMap::new()),
        base: f.base.clone(),
    });
    let rt = Runtime::start_with_native_policy(
        f.store.clone(),
        script.clone(),
        RuntimeConfig {
            max_workers: 4,
            poll_interval: Duration::from_millis(2),
        },
        f.policy.clone(),
        f.host.clone(),
    )
    .await
    .unwrap();
    f.store
        .execute(
            "start",
            Command::Send {
                target_id: f.root.clone(),
                source_id: None,
                text: "start".into(),
            },
        )
        .await
        .unwrap();
    f.policy.activate();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !entered.exists() {
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
    })
    .await
    .unwrap();
    let child = f
        .store
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "blocked-jj")
        .unwrap()
        .id;
    wait_idle(&f.store, &f.root).await;
    f.store
        .execute(
            "foreground",
            Command::Send {
                target_id: f.root.clone(),
                source_id: None,
                text: "are you available?".into(),
            },
        )
        .await
        .unwrap();
    wait_idle(&f.store, &f.root).await;
    assert!(script.steps.lock().unwrap()["root"] >= 3);
    f.store
        .execute(
            "stop",
            Command::Cancel {
                target_id: child.clone(),
            },
        )
        .await
        .unwrap();
    rt.shutdown().await.unwrap();
    let invocation = f
        .store
        .invocations(&child, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.intent.target == "jj_workspace")
        .unwrap();
    assert_eq!(invocation.state, InvocationState::Unknown);
    let op = f
        .store
        .managed_workspace_operation(&f.root, &invocation.intent.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(op.state, "unknown");
    assert!(
        op.observations
            .iter()
            .any(|o| o["process"]["termination"]["requested"] == "cancelled"
                || o["process"]["termination"]["requested"] == "fenced")
    );
    // The lease stays blocked after joined cancellation; no timeout expiry.
    let next = f.child().await;
    assert!(f.store.claim(&next).await.unwrap().is_none());
    assert_eq!(
        fs::read_to_string(f.repo.join("file.txt")).unwrap(),
        "base\n"
    );
    let Fixture {
        _dir,
        repo,
        store,
        root,
        host,
        policy,
        ..
    } = f;
    let database = _dir.path().join("state.sqlite");
    drop(policy);
    drop(store);
    let reopened = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(&database).await {
                Ok(s) => break s,
                Err(e)
                    if e.chain().any(|c| {
                        matches!(
                            c.downcast_ref::<std::fs::TryLockError>(),
                            Some(std::fs::TryLockError::WouldBlock)
                        )
                    }) =>
                {
                    tokio::time::sleep(Duration::from_millis(2)).await
                }
                Err(e) => panic!("{e:#}"),
            }
        }
    })
    .await
    .unwrap();
    let policy = reopened
        .native_policy(
            &root,
            host.tools(),
            OrdinaryNativeHost::execution(&repo).await.unwrap(),
        )
        .await
        .unwrap();
    let before = script.steps.lock().unwrap().clone();
    let rt = Runtime::start_with_native_policy(
        reopened.clone(),
        script.clone(),
        RuntimeConfig {
            max_workers: 4,
            poll_interval: Duration::from_millis(2),
        },
        policy,
        host,
    )
    .await
    .unwrap();
    // Synchronize with the supervisor through its shutdown/drain, rather than a
    // sleep-only assertion. Reopening never activates provider or jj work.
    rt.shutdown().await.unwrap();
    assert_eq!(*script.steps.lock().unwrap(), before);
    assert_eq!(
        reopened
            .managed_workspace_operation(&root, &invocation.intent.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "unknown"
    );
}
