#![cfg(target_os = "linux")]
//! Offline real-process library proposal -> owner CLI -> explicit provider-free real writer.
//! Product dispatch reuses the accepted fixture separately; proposal-only product startup
//! is covered in src/write_host_tests.rs. Agents are in-process tasks, never subprocesses.
//! Wrapper barriers prove before-execute/after-execute boundaries, NOT internal staging.
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command as ProcessCommand, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use demi_core::{
    AgentState, ApprovalDecision, ApprovedWriteHost, Command, ContextRole, EffectClass, EffectKind,
    Invocation, InvocationIntent, InvocationState, ParkedApproval, ParkedDispatch,
    ProposedToolCall, Provider, ProviderFailure, ProviderProgress, ProviderRequest,
    ProviderResponse, ProviderSelection, ProviderUsage, Runtime, RuntimeConfig, Store, ToolResult,
    TurnOutcome, TurnResult, Work, WriteProposalHost,
};
use demi_workspace::{
    file_edit::{self, model::FileWriteProposalHost},
    registration, startup,
};
use serde_json::{Value, json};

#[path = "support/product_write.rs"]
mod product_write;

const MARKER: &str = "private-offline-write-review-handoff-v1";
const ROOT: &str = "privateRootHandoffSentinel941-é\u{202e}\x1b\x7f";
const TARGET: &str = "modelPathHandoffSentinel769-é\u{202e}";
const BEFORE: &str = "privateBeforeHandoffSentinel307\n\u{202e}\x1b[31m\x7f";
const AFTER: &str = "modelReplacementHandoffSentinel761\né\u{202e}\x1b[32m\x7f";
const CALL: &str = "independent wire call @73 🍰\u{202e}";
const OPERATION: &str = "replace_existing_file";
const WAIT: Duration = Duration::from_secs(5);
const OWNER_INPUT: &str = "deferred owner input handoff";
const CHILD_NOTICE: &str = "deferred child completion handoff";
const CLOSURE: &str = "nonsecretClosureHandoffEvidence713";
const RECONCILIATION: &str = "nonsecretReconciliationHandoffEvidence719";

struct Fixture {
    temp: tempfile::TempDir,
    db: PathBuf,
    root: PathBuf,
    agent: String,
    scope: String,
}
impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("demi-write-review-handoff-")
            .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
            .unwrap();
        let db = temp.path().join("db");
        let root = temp.path().join(ROOT);
        fs::create_dir(&root).unwrap();
        fs::write(root.join(TARGET), BEFORE).unwrap();
        fs::write(temp.path().join("fixture-only"), MARKER).unwrap();
        let store = open(&db).await;
        let scope = registration::register(&store, &root, vec![])
            .await
            .unwrap()
            .scope;
        let agent = ready_root(&store, "proposal").await;
        registration::grant_write(&store, &agent, &scope)
            .await
            .unwrap();
        assert_eq!(store.workspace_grant(&agent).await.unwrap().scope, None);
        assert_eq!(
            store
                .effect_grant(&agent, EffectKind::Process)
                .await
                .unwrap()
                .scope,
            None
        );
        drop(store);
        Self {
            temp,
            db,
            root,
            agent,
            scope,
        }
    }

    fn helper(&self, mode: &str, scheduled_agent: &str) -> Vec<ProviderRequest> {
        // Parent handles have been dropped. Wait for their worker checkpoint, not an
        // arbitrary delay, and never retry a subprocess or an approval decision.
        wait_unlocked(&self.db);
        let report = self.temp.path().join(format!("{mode}.json"));
        assert!(!report.exists());
        success(run(self.helper_command(mode, scheduled_agent), b""));
        // Read only after real process exit: the complete captured request set was
        // written after joined shutdown, and no DB worker can survive this boundary.
        let report: Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_ne!(
            report["process_id"].as_u64().unwrap(),
            u64::from(std::process::id())
        );
        assert_eq!(report["completed_agent"], scheduled_agent);
        let requests: Vec<ProviderRequest> =
            serde_json::from_value(report["requests"].clone()).unwrap();
        if mode != "followup" {
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].agent_id, scheduled_agent);
        } else {
            assert!(requests.iter().any(|r| r.agent_id == scheduled_agent));
        }
        for request in &requests {
            assert_offer(request, matches!(mode, "propose" | "propose-peer"));
        }
        requests
    }

    fn helper_command(&self, mode: &str, scheduled_agent: &str) -> ProcessCommand {
        let mut command = ProcessCommand::new(std::env::current_exe().unwrap());
        command
            .env_clear()
            .current_dir(self.temp.path())
            .args([
                "--exact",
                "handoff_runtime_helper",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("DEMI_HANDOFF_MARKER", MARKER)
            .env("DEMI_HANDOFF_DIR", self.temp.path())
            .env("DEMI_HANDOFF_DB", &self.db)
            .env("DEMI_HANDOFF_ROOT", &self.root)
            .env(
                "DEMI_HANDOFF_AGENT",
                if mode == "propose-peer" {
                    scheduled_agent
                } else {
                    &self.agent
                },
            )
            .env("DEMI_HANDOFF_SCOPE", &self.scope)
            .env("DEMI_HANDOFF_MODE", mode)
            .env("DEMI_HANDOFF_SCHEDULED", scheduled_agent)
            .env(
                "DEMI_HANDOFF_REPORT",
                self.temp.path().join(format!("{mode}.json")),
            );
        command
    }

    fn dispatch(&self, mode: &str) -> Value {
        wait_unlocked(&self.db);
        let report = self.temp.path().join(format!("{mode}.json"));
        assert!(!report.exists(), "never retry an effect subprocess");
        success(run(self.helper_command(mode, &self.agent), b""));
        let report: Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_ne!(report["process_id"], json!(std::process::id()));
        // No synthetic provider-capture field: this helper constructs only
        // start_write_dispatch, which accepts no provider in the first place.
        report
    }

    fn cli_command(&self, args: &[&str]) -> ProcessCommand {
        let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_demi"));
        command
            .env_clear()
            .current_dir(self.temp.path())
            .arg("--db")
            .arg(&self.db)
            .args(args);
        if matches!(args.first(), Some(&"dispatch-file-edit" | &"tui")) {
            command
                .env("RUST_BACKTRACE", "1")
                .env("RUST_LIB_BACKTRACE", "1");
        }
        command
    }

    fn cli_output(&self, args: &[&str], input: &[u8]) -> Output {
        wait_unlocked(&self.db);
        run(self.cli_command(args), input)
    }

    fn product_dispatch(&self, id: &str) -> Output {
        self.cli_output(
            &[
                "dispatch-file-edit",
                id,
                "--write-workspace",
                &self.scope,
                "--confirm",
            ],
            b"",
        )
    }

    fn cli(&self, args: &[&str], input: &[u8]) -> String {
        success(self.cli_output(args, input))
    }

    async fn proposed(&self) -> ParkedApproval {
        let captured = self.helper("propose", &self.agent);
        let (rows, output) = self.effects();
        let unsafe_rows: Vec<_> = rows
            .iter()
            .filter(|r| r.intent.class == EffectClass::Unsafe)
            .collect();
        assert_eq!(unsafe_rows.len(), 1);
        let provider_rows: Vec<_> = rows
            .iter()
            .filter(|r| r.intent.class == EffectClass::ProviderBillable)
            .collect();
        assert_eq!(provider_rows.len(), 1);
        assert_eq!(provider_rows[0].intent.id, captured[0].invocation_id);
        let store = open(&self.db).await;
        let parked = store
            .parked_approval(&unsafe_rows[0].intent.id)
            .await
            .unwrap();
        assert_eq!(parked.provider_invocation_id, provider_rows[0].intent.id);
        assert_eq!(parked.call_id, CALL);
        assert_ne!(parked.call_id, parked.provider_invocation_id);
        assert_ne!(parked.approval.request.invocation_id, parked.call_id);
        assert_ne!(
            parked.approval.request.invocation_id,
            parked.provider_invocation_id
        );
        assert_parked(&store, self, &parked).await;
        private_free(&output, &parked);
        parked
    }

    // Exhaust all pages, including a final empty page. Never classify identities by prefix.
    fn effects(&self) -> (Vec<Invocation>, String) {
        self.effects_for(&self.agent)
    }

    fn effects_for(&self, agent: &str) -> (Vec<Invocation>, String) {
        let mut rows = Vec::new();
        let mut cursor = 0;
        let mut output = String::new();
        loop {
            assert!(rows.len() < 100, "bounded isolated fixture history");
            let page = self.cli(
                &[
                    "effects",
                    "--agent",
                    agent,
                    "--after",
                    &cursor.to_string(),
                    "--limit",
                    "1",
                ],
                b"",
            );
            output.push_str(&page);
            let page: Vec<Invocation> = page
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            if page.is_empty() {
                break;
            }
            assert_eq!(page.len(), 1);
            assert!(page[0].sequence > cursor);
            cursor = page[0].sequence;
            rows.extend(page);
        }
        (rows, output)
    }

    fn assert_cli_privacy(&self, parked: &ParkedApproval) {
        private_free(&self.effects().1, parked);
        let transcript = self.cli(&["transcript", &self.agent], b"");
        private_free(&transcript, parked);
        assert!(!transcript.contains(RECONCILIATION));
    }

    fn unchanged_file(&self) {
        assert_eq!(fs::read(self.root.join(TARGET)).unwrap(), BEFORE.as_bytes());
        assert_eq!(
            fs::read_dir(&self.root).unwrap().count(),
            1,
            "no staging files"
        );
    }
}

// An actual Store open can race its previous worker close. Retry ONLY the typed,
// definite pre-operation lock failure; a lock probe never reserves a Store open.
async fn open(db: &Path) -> Store {
    let deadline = Instant::now() + WAIT;
    loop {
        match Store::open(db).await {
            Ok(store) => return store,
            Err(error)
                if matches!(
                    error.downcast_ref::<std::fs::TryLockError>(),
                    Some(std::fs::TryLockError::WouldBlock)
                ) && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            Err(error) => panic!("fixture Store open: {error:#}"),
        }
    }
}

// Used only after all owning handles are dropped and before a subprocess launch.
// The lock is retained through the SQLite worker's final checkpoint/close.
fn wait_unlocked(db: &Path) {
    let mut name = db.as_os_str().to_os_string();
    name.push(".lock");
    let file = File::options().read(true).write(true).open(name).unwrap();
    let deadline = Instant::now() + WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return,
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("fixture worker close: {error}"),
        }
    }
}

struct KillOnDrop(Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn drain(pipe: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.take(128 * 1024 + 1).read_to_end(&mut bytes).unwrap();
        bytes
    })
}
struct Running {
    child: KillOnDrop,
    stdout: thread::JoinHandle<Vec<u8>>,
    stderr: thread::JoinHandle<Vec<u8>>,
}
impl Running {
    fn spawn(command: ProcessCommand, input: &[u8]) -> Self {
        Self::spawn_with_stdout(command, input, Stdio::piped())
    }
    fn spawn_with_stdout(mut command: ProcessCommand, input: &[u8], stdout: Stdio) -> Self {
        let mut child = KillOnDrop(
            command
                .stdin(Stdio::piped())
                .stdout(stdout)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        // BOTH pipes drain concurrently, also while the parent waits at a crash barrier.
        let stdout = match child.0.stdout.take() {
            Some(pipe) => drain(pipe),
            None => drain(std::io::empty()),
        };
        let stderr = drain(child.0.stderr.take().unwrap());
        child.0.stdin.take().unwrap().write_all(input).unwrap();
        Self {
            child,
            stdout,
            stderr,
        }
    }
    fn finish(mut self) -> Output {
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = self.child.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "fixture subprocess timed out");
            thread::sleep(Duration::from_millis(2));
        };
        let output = Output {
            status,
            stdout: self.stdout.join().unwrap(),
            stderr: self.stderr.join().unwrap(),
        };
        assert!(output.stdout.len() + output.stderr.len() <= 64 * 1024);
        output
    }
    fn sigkill(mut self, barrier: &Path) {
        let deadline = Instant::now() + WAIT;
        while !barrier.exists() {
            assert!(
                self.child.0.try_wait().unwrap().is_none(),
                "helper exited before barrier"
            );
            assert!(Instant::now() < deadline, "helper barrier timed out");
            thread::sleep(Duration::from_millis(2));
        }
        // Child::kill is SIGKILL on the supported Unix test host, not cooperative shutdown.
        self.child.0.kill().unwrap();
        let output = self.finish();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(output.status.signal(), Some(9));
        assert!(output.stderr.is_empty());
    }
}
fn run(command: ProcessCommand, input: &[u8]) -> Output {
    Running::spawn(command, input).finish()
}
fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

async fn ready_root(store: &Store, label: &str) -> String {
    let id = store
        .execute(
            &format!("create-{label}"),
            Command::CreateRoot { name: label.into() },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            &format!("send-{label}"),
            Command::Send {
                target_id: id.clone(),
                source_id: None,
                text: "offline handoff fixture".into(),
            },
        )
        .await
        .unwrap();
    id
}
async fn until_state(store: &Store, agent: &str, state: AgentState) {
    tokio::time::timeout(WAIT, async {
        while store.snapshot(agent).await.unwrap().agent.state != state {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("deterministic durable state barrier");
}
fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: "offline-in-process".into(),
        model: "handoff-fixture".into(),
    }
}
fn response(propose: bool) -> ProviderResponse {
    ProviderResponse {
        text: "offline response".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: if propose {
            vec![ProposedToolCall {
                id: CALL.into(),
                name: OPERATION.into(),
                arguments_json: json!({"path": TARGET, "replacement": AFTER}).to_string(),
            }]
        } else {
            vec![]
        },
    }
}
fn assert_offer(request: &ProviderRequest, write: bool) {
    assert_eq!(request.selection, selection());
    assert!(
        request
            .tools
            .iter()
            .all(|tool| !matches!(tool.name.as_str(), "read_file" | "list_files" | "search"))
    );
    let definitions: Vec<_> = request
        .tools
        .iter()
        .filter(|tool| tool.name == OPERATION)
        .collect();
    assert_eq!(definitions.len(), usize::from(write));
    if write {
        let definition = definitions[0];
        assert!(definition.description.contains("approval"));
        assert!(definition.description.contains("does not execute"));
        assert_eq!(
            serde_json::from_str::<Value>(&definition.parameters_json).unwrap(),
            json!({
                "type": "object", "properties": {
                    "path": {"type": "string", "minLength": 1, "maxLength": 128},
                    "replacement": {"type": "string", "minLength": 1, "maxLength": 512}
                }, "required": ["path", "replacement"], "additionalProperties": false
            })
        );
    }
}

struct Offline {
    propose: bool,
    requests: Arc<Mutex<Vec<ProviderRequest>>>,
}
#[async_trait]
impl Provider for Offline {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("fixture requires actual projected input")
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        let request = request.expect("actual runtime projection");
        assert_eq!(request.agent_id, work.agent.id);
        assert_eq!(request.run_id, work.run_id);
        self.requests.lock().unwrap().push(request);
        let response = response(self.propose);
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}

/// No-op in normal test runs. Only this exact private marker plus explicit,
/// pre-existing isolated fixture paths permits the subprocess runtime to start.
#[tokio::test]
async fn handoff_runtime_helper() {
    if std::env::var("DEMI_HANDOFF_MARKER").ok().as_deref() != Some(MARKER) {
        return;
    }
    let env = |key| std::env::var(key).expect("explicit private fixture argument");
    let base = PathBuf::from(env("DEMI_HANDOFF_DIR"));
    assert!(base.is_absolute());
    assert_eq!(base.canonicalize().unwrap(), base);
    assert!(
        base.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("demi-write-review-handoff-")
    );
    assert_eq!(
        fs::read(base.join("fixture-only")).unwrap(),
        MARKER.as_bytes()
    );
    let db = PathBuf::from(env("DEMI_HANDOFF_DB"));
    let root = PathBuf::from(env("DEMI_HANDOFF_ROOT"));
    let report = PathBuf::from(env("DEMI_HANDOFF_REPORT"));
    let mode = env("DEMI_HANDOFF_MODE");
    assert!(matches!(
        mode.as_str(),
        "propose"
            | "propose-peer"
            | "pending-reopen"
            | "approved-reopen"
            | "followup"
            | "dispatch-success"
            | "dispatch-stale"
            | "dispatch-refuse"
            | "dispatch-refuse-denied"
            | "dispatch-resubmit"
            | "dispatch-resubmit-recovered"
            | "dispatch-inert"
            | "crash-before"
            | "crash-started"
            | "live-cancel-before"
            | "live-cancel-after"
            | "live-regrant-before"
            | "live-regrant-after"
            | "live-revoke-before"
    ));
    assert_eq!(db, base.join("db"));
    assert_eq!(root, base.join(ROOT));
    assert_eq!(report, base.join(format!("{mode}.json")));
    assert!(db.is_file() && root.is_dir() && !report.exists());
    let agent = env("DEMI_HANDOFF_AGENT");
    let scheduled = env("DEMI_HANDOFF_SCHEDULED");
    let scope = env("DEMI_HANDOFF_SCOPE");
    let store = open(&db).await;
    assert_eq!(
        PathBuf::from(store.registered_workspace(&scope).await.unwrap().root),
        root
    );
    if mode.starts_with("dispatch-") || mode.starts_with("crash-") || mode.starts_with("live-") {
        dispatch_helper(&store, &base, &root, &agent, &mode, &report).await;
        drop(store);
        wait_unlocked(&db);
        return;
    }
    let followup = mode == "followup";
    let proposing = matches!(mode.as_str(), "propose" | "propose-peer");
    let previous = if proposing {
        assert_eq!(scheduled, agent);
        assert!(store.approvals(&agent, 0, 100).await.unwrap().is_empty());
        None
    } else if followup {
        assert_eq!(scheduled, agent);
        None
    } else {
        assert_ne!(scheduled, agent);
        let approvals = store.approvals(&agent, 0, 100).await.unwrap();
        assert_eq!(approvals.len(), 1);
        let parked = store
            .parked_approval(&approvals[0].request.invocation_id)
            .await
            .unwrap();
        assert_eq!(
            parked.approval.decision,
            if mode == "approved-reopen" {
                Some(ApprovalDecision::Approved)
            } else {
                None
            }
        );
        Some(parked)
    };
    assert_eq!(
        store.snapshot(&scheduled).await.unwrap().agent.state,
        AgentState::Ready
    );
    let ready: Vec<_> = store
        .agents()
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.state == AgentState::Ready)
        .map(|a| a.id)
        .collect();
    assert!(!ready.is_empty());
    let before_snapshot = json!(store.snapshot(&agent).await.unwrap());
    let before_invocations = json!(store.invocations(&agent, 0, 100).await.unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let prepared = startup::prepare(&store, None, Some(&scope), || {
        Ok(Arc::new(Offline {
            propose: proposing,
            requests: requests.clone(),
        }) as Arc<dyn Provider>)
    })
    .await
    .unwrap();
    assert!(prepared.read_host.is_none());
    let host: Arc<FileWriteProposalHost> = prepared.write_proposal_host.unwrap();
    assert_eq!(host.advertisement().unwrap().scope, scope);
    // Only the proposal host is installed: no decision source, Read host or writer.
    let runtime = if followup {
        // A separate, explicit provider start, WITHOUT a Read or Write proposal host.
        Runtime::start(store.clone(), prepared.provider, config())
            .await
            .unwrap()
    } else {
        Runtime::start_with_write_proposals(store.clone(), prepared.provider, config(), host)
            .await
            .unwrap()
    };
    for id in &ready {
        until_state(
            &store,
            id,
            if proposing {
                AgentState::WaitingApproval
            } else {
                AgentState::Idle
            },
        )
        .await;
    }
    tokio::time::timeout(WAIT, runtime.shutdown())
        .await
        .unwrap()
        .unwrap();
    let captured = requests.lock().unwrap().clone();
    assert_eq!(
        captured.len(),
        ready.len(),
        "complete request set after joined runtime"
    );
    let mut actual: Vec<_> = captured.iter().map(|r| r.agent_id.clone()).collect();
    let mut expected = ready;
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
    for request in &captured {
        assert_offer(request, proposing);
    }
    if let Some(previous) = previous {
        assert_eq!(
            store
                .parked_approval(&previous.approval.request.invocation_id)
                .await
                .unwrap(),
            previous
        );
        assert_eq!(
            json!(store.snapshot(&agent).await.unwrap()),
            before_snapshot
        );
        assert_eq!(
            json!(store.invocations(&agent, 0, 100).await.unwrap()),
            before_invocations
        );
        let peer_invocations = store.invocations(&scheduled, 0, 100).await.unwrap();
        assert_eq!(peer_invocations.len(), 1);
        assert_eq!(peer_invocations[0].state, InvocationState::Succeeded);
    }
    if !followup {
        assert_eq!(fs::read(root.join(TARGET)).unwrap(), BEFORE.as_bytes());
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    }
    drop(store);
    wait_unlocked(&db);
    fs::write(
        report,
        serde_json::to_vec(&json!({
            "process_id": std::process::id(), "completed_agent": scheduled, "requests": captured,
        }))
        .unwrap(),
    )
    .unwrap();
}

fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(1),
    }
}

/// This gate is OUTSIDE the real host. It can prove durable-start-before-I/O and
/// joined late outcome handling, but deliberately makes no internal staging claim.
struct JoinedHost {
    mode: String,
    calls: AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
#[async_trait]
impl ApprovedWriteHost for JoinedHost {
    async fn execute(&self, store: &Store, dispatch: &ParkedDispatch) -> anyhow::Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let before = self.mode == "crash-started" || self.mode.ends_with("-before");
        let after = self.mode.ends_with("-after");
        if before {
            self.entered.notify_one();
            self.release.notified().await;
        }
        // Always join the real host, including its filesystem work/cleanup. Never
        // finalize the borrowed receipt here: that is exclusively runtime-owned.
        let result = file_edit::ApprovedFileWriteHost::default()
            .execute(store, dispatch)
            .await;
        if after {
            assert!(result.is_ok(), "real rename + directory fsync completed");
            self.entered.notify_one();
            self.release.notified().await;
        }
        result
    }
}
async fn records(store: &Store, agent: &str) -> Value {
    json!({
        "snapshot": store.snapshot(agent).await.unwrap(),
        "effects": store.invocations(agent, 0, 100).await.unwrap(),
        "approvals": format!("{:?}", store.approvals(agent, 0, 100).await.unwrap()),
        "events": store.events(0, 1000).await.unwrap(),
    })
}
async fn dispatch_helper(
    store: &Store,
    base: &Path,
    root: &Path,
    agent: &str,
    mode: &str,
    report: &Path,
) {
    let approvals = store.approvals(agent, 0, 100).await.unwrap();
    assert_eq!(approvals.len(), 1);
    let request = approvals[0].request.clone();
    let host = Arc::new(JoinedHost {
        mode: mode.into(),
        calls: AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let before = records(store, agent).await;
    let runtime = Runtime::start_write_dispatch(store.clone(), config(), host.clone())
        .await
        .unwrap();
    // An acknowledged command is an inert supervisor barrier, not a timed sleep.
    // Every exact-request field, including opaque bytes, is bound by the kernel.
    for field in [
        "parameters",
        "target",
        "scope",
        "operation",
        "version",
        "invocation_id",
        "kind",
    ] {
        let mut changed = request.clone();
        match field {
            "parameters" => changed.parameters.push(b' '),
            "target" => changed.target.push('x'),
            "scope" => changed.scope.push('x'),
            "operation" => changed.operation.push('x'),
            "version" => changed.version.push('x'),
            "invocation_id" => changed.invocation_id.push('x'),
            "kind" => changed.kind = EffectKind::Process,
            _ => unreachable!(),
        }
        assert!(
            runtime.dispatch_approved_write(changed).await.is_err(),
            "changed {field}"
        );
    }
    assert_eq!(records(store, agent).await, before);
    assert_eq!(host.calls.load(Ordering::SeqCst), 0);
    if mode == "crash-before" {
        assert_eq!(approvals[0].invocation_state, InvocationState::Intent);
        assert_eq!(approvals[0].decision, Some(ApprovalDecision::Approved));
        fs::write(
            base.join(format!("{mode}.barrier")),
            b"approved Intent; no dispatch submitted",
        )
        .unwrap();
        std::future::pending::<()>().await;
    }
    let accepted = match mode {
        "dispatch-inert" => false,
        "dispatch-refuse" | "dispatch-refuse-denied" => {
            assert!(
                runtime
                    .dispatch_approved_write(request.clone())
                    .await
                    .is_err()
            );
            false
        }
        "dispatch-resubmit" | "dispatch-resubmit-recovered" => {
            assert!(
                !runtime
                    .dispatch_approved_write(request.clone())
                    .await
                    .unwrap()
            );
            false
        }
        _ => {
            assert!(
                runtime
                    .dispatch_approved_write(request.clone())
                    .await
                    .unwrap()
            );
            true
        }
    };
    if mode == "crash-started" || mode.starts_with("live-") {
        tokio::time::timeout(WAIT, host.entered.notified())
            .await
            .unwrap();
        let parked = store.parked_approval(&request.invocation_id).await.unwrap();
        assert_eq!(parked.approval.invocation_state, InvocationState::Started);
        assert_eq!(parked.result, None);
        assert_eq!(
            store.snapshot(agent).await.unwrap().agent.state,
            AgentState::Running
        );
        assert_eq!(
            fs::read(root.join(TARGET)).unwrap(),
            if mode.ends_with("-after") {
                AFTER.as_bytes()
            } else {
                BEFORE.as_bytes()
            }
        );
        no_stage(root);
        if mode == "crash-started" {
            fs::write(
                base.join(format!("{mode}.barrier")),
                b"durable Started; real host not entered",
            )
            .unwrap();
            std::future::pending::<()>().await;
        }
        if mode.contains("cancel") {
            store
                .execute(
                    "live-fence",
                    Command::Cancel {
                        target_id: agent.into(),
                    },
                )
                .await
                .unwrap();
        } else {
            store
                .set_effect_grant(
                    agent,
                    EffectKind::Write,
                    (!mode.contains("revoke")).then_some(request.scope.as_str()),
                )
                .await
                .unwrap();
        }
        assert_eq!(
            store
                .parked_approval(&request.invocation_id)
                .await
                .unwrap()
                .approval
                .invocation_state,
            InvocationState::Unknown
        );
        assert!(
            Runtime::start_write_dispatch(store.clone(), config(), host.clone())
                .await
                .is_err(),
            "same Store lease retained"
        );
        // The second root was genuinely proposed and CLI-approved before this
        // process. DB capacity is free after the fence; supervisor capacity is not.
        let peers: Vec<_> = store
            .agents()
            .await
            .unwrap()
            .into_iter()
            .filter(|a| {
                a.id != agent && a.parent_id.is_none() && a.state == AgentState::WaitingApproval
            })
            .collect();
        assert_eq!(peers.len(), 1);
        let peer = store
            .approvals(&peers[0].id, 0, 100)
            .await
            .unwrap()
            .remove(0);
        let peer_before = records(store, &peers[0].id).await;
        assert!(
            !runtime
                .dispatch_approved_write(peer.request.clone())
                .await
                .unwrap()
        );
        assert_eq!(records(store, &peers[0].id).await, peer_before);
        host.release.notify_one();
        tokio::time::timeout(WAIT, async {
            while store
                .invocations(agent, 0, 100)
                .await
                .unwrap()
                .into_iter()
                .find(|i| i.intent.id == request.invocation_id)
                .unwrap()
                .evidence
                .is_none()
            {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap();
        let mut barrier = request.clone();
        barrier.parameters.push(b' ');
        assert!(runtime.dispatch_approved_write(barrier).await.is_err());
        assert_eq!(
            store
                .parked_approval(&peer.request.invocation_id)
                .await
                .unwrap()
                .approval
                .invocation_state,
            InvocationState::Intent
        );
        assert_eq!(
            host.calls.load(Ordering::SeqCst),
            1,
            "capacity denial left no replay job"
        );
    } else if accepted {
        until_state(
            store,
            agent,
            if mode == "dispatch-success" {
                AgentState::Ready
            } else {
                AgentState::NeedsAttention
            },
        )
        .await;
        assert!(
            !runtime
                .dispatch_approved_write(request.clone())
                .await
                .unwrap()
        );
    }
    tokio::time::timeout(WAIT, runtime.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(host.calls.load(Ordering::SeqCst), usize::from(accepted));
    if !accepted {
        assert_eq!(records(store, agent).await, before);
    }
    let parked = store.parked_approval(&request.invocation_id).await.unwrap();
    if mode.starts_with("live-") {
        assert_eq!(parked.approval.invocation_state, InvocationState::Unknown);
        assert_eq!(parked.result, None);
        assert_eq!(
            fs::read(root.join(TARGET)).unwrap(),
            if mode.ends_with("-after") {
                AFTER.as_bytes()
            } else {
                BEFORE.as_bytes()
            }
        );
        let effect = store
            .invocations(agent, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.intent.id == request.invocation_id)
            .unwrap();
        assert!(effect.evidence.is_some(), "joined late evidence observed");
    }
    no_stage(root);
    let completed = json!({
        "process_id": std::process::id(),
        "accepted": accepted,
        "host_calls": host.calls.load(Ordering::SeqCst),
    });
    fs::write(report, serde_json::to_vec(&completed).unwrap()).unwrap();
}
fn no_stage(root: &Path) {
    assert!(!fs::read_dir(root).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".demi-write-")
    }));
}

fn private_free(text: &str, parked: &ParkedApproval) {
    for private in [
        "privateBeforeHandoffSentinel307",
        "privateRootHandoffSentinel941",
        "registration_descriptor",
        "Stored validated whole-file diff",
        "PRIVATE, SENSITIVE",
        CLOSURE,
    ] {
        assert!(
            !text.contains(private),
            "private owner data in public boundary: {private}"
        );
    }
    // Also catch raw/numerically encoded copies of the opaque exact request bytes.
    assert!(!text.contains(&serde_json::to_string(&parked.approval.request.parameters).unwrap()));
    let parameters = std::str::from_utf8(&parked.approval.request.parameters).unwrap();
    assert!(!text.contains(&json!(parameters).to_string()));
    // A numeric byte-array encoding must not bypass the before-state sentinel.
    // The original model replacement is ordinary context, not private owner data.
    assert!(!text.contains(&serde_json::to_string(BEFORE.as_bytes()).unwrap()));
    assert!(!text.contains(&format!("{:?}", BEFORE.as_bytes())));
}
async fn assert_parked(store: &Store, f: &Fixture, parked: &ParkedApproval) {
    assert_eq!(
        store
            .parked_approval(&parked.approval.request.invocation_id)
            .await
            .unwrap(),
        *parked
    );
    let snapshot = store.snapshot(&f.agent).await.unwrap();
    assert_eq!(snapshot.agent.state, AgentState::WaitingApproval);
    assert!(snapshot.messages.iter().all(|m| m.role != "tool_result"));
    let calls: Vec<_> = snapshot
        .messages
        .iter()
        .filter(|m| m.role == "assistant_calls")
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        serde_json::from_str::<ProviderResponse>(&calls[0].content).unwrap(),
        response(true)
    );
    assert_eq!(parked.approval.invocation_state, InvocationState::Intent);
    assert_eq!(parked.result, None);
    assert_eq!(parked.recovery_evidence, None);
    let invocations = store.invocations(&f.agent, 0, 100).await.unwrap();
    assert_eq!(invocations.len(), 2);
    assert_eq!(
        invocations
            .iter()
            .filter(|i| i.state == InvocationState::Started)
            .count(),
        0
    );
    let events = store.events(0, 1000).await.unwrap();
    assert!(events.len() < 1000);
    let public = json!({"snapshot": snapshot, "events": events, "effects": invocations});
    private_free(&public.to_string(), parked);
    for private in [
        "privateBeforeHandoffSentinel307",
        "privateRootHandoffSentinel941",
        "registration_descriptor",
        "Stored validated whole-file diff",
    ] {
        assert!(
            store
                .search(&f.agent, private, 100)
                .await
                .unwrap()
                .is_empty()
        );
    }
    // Model path/replacement are ordinary sensitive context, NOT owner-only data.
    assert!(
        !store
            .search(&f.agent, "modelReplacementHandoffSentinel761", 100)
            .await
            .unwrap()
            .is_empty()
    );
    f.unchanged_file();
}
fn escaped(value: &str) -> String {
    value.chars().flat_map(char::escape_default).collect()
}
fn assert_review(text: &str, f: &Fixture, parked: &ParkedApproval) {
    assert!(
        text.bytes()
            .all(|b| b == b'\n' || (b' '..=b'~').contains(&b))
    );
    for phrase in [
        "PRIVATE, SENSITIVE, UNREDACTED",
        "Fresh validation: matched original provider mapping",
        "Persisted invocation state: \"Intent\"",
        "Persisted decision: \"None\"",
    ] {
        assert!(text.contains(phrase));
    }
    for (label, value) in [
        (
            "Approval / unsafe invocation ID",
            parked.approval.request.invocation_id.as_str(),
        ),
        (
            "Provider invocation ID",
            parked.provider_invocation_id.as_str(),
        ),
        ("Original provider call ID", parked.call_id.as_str()),
        ("Agent ID", f.agent.as_str()),
        ("Run ID", parked.approval.run_id.as_str()),
        ("Version", parked.approval.request.version.as_str()),
        ("Target", TARGET),
        ("Scope", f.scope.as_str()),
        ("Operation", OPERATION),
        (
            "Registered root (stored, not freshly verified)",
            f.root.to_str().unwrap(),
        ),
    ] {
        assert!(text.contains(&format!("{label}: \"{}\"", escaped(value))));
    }
    let review = file_edit::inspect(&parked.approval.request).unwrap();
    assert_eq!(review.before, BEFORE.as_bytes());
    assert_eq!(review.replacement, AFTER.as_bytes());
    assert!(text.contains(&review.diff));
    assert!(text.contains("\\u001b[31m\\u007f"));
    assert!(text.contains("\\u{202e}"));
}

async fn defer_owner_and_child(store: &Store, f: &Fixture) {
    store
        .execute(
            "deferred-owner",
            Command::Steer {
                target_id: f.agent.clone(),
                text: OWNER_INPUT.into(),
            },
        )
        .await
        .unwrap();
    let child = store
        .execute(
            "deferred-child",
            Command::Spawn {
                parent_id: f.agent.clone(),
                name: "child completion".into(),
                prompt: "offline work".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let work = store.claim(&child).await.unwrap().unwrap();
    assert!(store.finish(&work, CHILD_NOTICE, false).await.unwrap());
    assert!(
        store
            .snapshot(&f.agent)
            .await
            .unwrap()
            .messages
            .iter()
            .all(|m| !m.content.contains(OWNER_INPUT) && !m.content.contains(CHILD_NOTICE))
    );
}
async fn approve(f: &Fixture, parked: &ParkedApproval) -> ParkedApproval {
    let text = f.cli(
        &["review-file-edit", &parked.approval.request.invocation_id],
        b"approve\n",
    );
    assert_review(&text, f, parked);
    let store = open(&f.db).await;
    let approved = store
        .parked_approval(&parked.approval.request.invocation_id)
        .await
        .unwrap();
    let mut expected = parked.clone();
    expected.approval.decision = Some(ApprovalDecision::Approved);
    assert_eq!(approved, expected);
    assert_parked(&store, f, &approved).await;
    approved
}
async fn assert_snapshot_pair(store: &Store, agent: &str, result: &str, deferred: bool) {
    let snapshot = store.snapshot(agent).await.unwrap();
    let index = snapshot
        .messages
        .iter()
        .position(|m| m.role == "tool_result")
        .unwrap();
    assert_eq!(
        snapshot
            .messages
            .iter()
            .filter(|m| m.role == "tool_result")
            .count(),
        1
    );
    assert_eq!(snapshot.messages[index - 1].role, "assistant_calls");
    assert_eq!(
        serde_json::from_str::<ProviderResponse>(&snapshot.messages[index - 1].content).unwrap(),
        response(true)
    );
    let pair: ToolResult = serde_json::from_str(&snapshot.messages[index].content).unwrap();
    assert_eq!((pair.call_id.as_str(), pair.text.as_str()), (CALL, result));
    if deferred {
        let owner = snapshot
            .messages
            .iter()
            .position(|m| m.content.contains(OWNER_INPUT))
            .unwrap();
        let child = snapshot
            .messages
            .iter()
            .position(|m| m.content.contains(CHILD_NOTICE))
            .unwrap();
        assert!(
            index < owner && owner < child,
            "pair before ordered owner/child mail"
        );
    }
}
fn assert_request_pair(request: &ProviderRequest, result: &str, deferred: bool) {
    assert_offer(request, false);
    let index = request
        .context
        .iter()
        .position(|m| m.role == ContextRole::ToolResult)
        .unwrap();
    assert_eq!(
        request
            .context
            .iter()
            .filter(|m| m.role == ContextRole::ToolResult)
            .count(),
        1
    );
    assert_eq!(request.context[index - 1].role, ContextRole::AssistantCalls);
    assert_eq!(
        serde_json::from_str::<ProviderResponse>(&request.context[index - 1].text).unwrap(),
        response(true)
    );
    let pair: ToolResult = serde_json::from_str(&request.context[index].text).unwrap();
    assert_eq!((pair.call_id.as_str(), pair.text.as_str()), (CALL, result));
    if deferred {
        let owner = request
            .context
            .iter()
            .position(|m| m.text.contains(OWNER_INPUT))
            .unwrap();
        let child = request
            .context
            .iter()
            .position(|m| m.text.contains(CHILD_NOTICE))
            .unwrap();
        assert!(index < owner && owner < child);
    }
    assert!(
        !serde_json::to_string(request)
            .unwrap()
            .contains(RECONCILIATION)
    );
}
async fn assert_privacy(store: &Store, f: &Fixture, parked: &ParkedApproval) {
    let snapshot = json!(store.snapshot(&f.agent).await.unwrap());
    let events = store.events(0, 1000).await.unwrap();
    assert!(events.len() < 1000);
    let context = json!({"snapshot": snapshot, "events": events}).to_string();
    private_free(&context, parked);
    assert!(!context.contains(RECONCILIATION));
    private_free(
        &json!(store.invocations(&f.agent, 0, 100).await.unwrap()).to_string(),
        parked,
    );
    for private in [
        "privateBeforeHandoffSentinel307",
        "privateRootHandoffSentinel941",
        "registration_descriptor",
        "Stored validated whole-file diff",
        CLOSURE,
        RECONCILIATION,
    ] {
        assert!(
            store
                .search(&f.agent, private, 100)
                .await
                .unwrap()
                .is_empty(),
            "private FTS: {private}"
        );
    }
}
async fn retry(store: &Store, agent: &str, key: &str) -> anyhow::Result<()> {
    store
        .execute(
            key,
            Command::Retry {
                target_id: agent.into(),
            },
        )
        .await?;
    Ok(())
}
fn resolve(f: &Fixture, id: &str, resolution: &str) -> Invocation {
    let output = f.cli_output(
        &[
            "resolve-effect",
            id,
            resolution,
            "--evidence",
            RECONCILIATION,
            "--confirm",
        ],
        b"",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "Warning: operator evidence is an assertion only; it does not roll back or externally verify the effect. Do not include credentials or secrets.\n"
    );
    let invocation: Invocation = serde_json::from_slice(&output.stdout).unwrap();
    // Existing effects/resolve-effect inspection intentionally exposes NON-SECRET
    // reconciliation evidence. Do not confuse that established owner projection
    // with closure evidence, or newly copy either kind into conversation context.
    assert_eq!(invocation.evidence.as_deref(), Some(RECONCILIATION));
    invocation
}
fn close(f: &Fixture, id: &str) {
    assert_eq!(
        f.cli(
            &[
                "close-approval-call",
                id,
                "--evidence",
                CLOSURE,
                "--confirm"
            ],
            b""
        ),
        "Interrupted approval call closed; no effect reconciled or agent retried.\n"
    );
}

#[tokio::test]
async fn real_cli_denial_is_paired_without_a_write_and_only_explicit_provider_start_follows_up() {
    let f = Fixture::new().await;
    let parked = f.proposed().await;
    let store = open(&f.db).await;
    defer_owner_and_child(&store, &f).await;
    drop(store);
    assert_eq!(f.dispatch("dispatch-refuse")["host_calls"], 0);
    let review = f.cli(
        &["review-file-edit", &parked.approval.request.invocation_id],
        b"deny\n",
    );
    assert!(review.ends_with("Denied; no effect executed or follow-up scheduled.\n"));
    let store = open(&f.db).await;
    let denied = store
        .parked_approval(&parked.approval.request.invocation_id)
        .await
        .unwrap();
    assert_eq!(denied.approval.decision, Some(ApprovalDecision::Denied));
    assert_eq!(
        denied.approval.invocation_state,
        InvocationState::NotStarted
    );
    assert_eq!(
        store.snapshot(&f.agent).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert_snapshot_pair(&store, &f.agent, r#"{"error":"denied"}"#, true).await;
    assert_privacy(&store, &f, &denied).await;
    drop(store);
    assert_eq!(f.dispatch("dispatch-inert")["host_calls"], 0);
    assert_eq!(f.dispatch("dispatch-refuse-denied")["host_calls"], 0);
    // A denied pair cannot be replaced by interrupted closure.
    let output = f.cli_output(
        &[
            "close-approval-call",
            &parked.approval.request.invocation_id,
            "--evidence",
            CLOSURE,
            "--confirm",
        ],
        b"",
    );
    assert!(!output.status.success());
    assert_eq!(output.stderr, b"Error: approval call closure unavailable\n");
    let requests = f.helper("followup", &f.agent);
    assert_eq!(requests.len(), 1);
    assert_request_pair(&requests[0], r#"{"error":"denied"}"#, true);
    private_free(&serde_json::to_string(&requests).unwrap(), &denied);
    f.assert_cli_privacy(&denied);
    f.unchanged_file();
}

#[tokio::test]
async fn approved_real_target_path_policy_and_root_changes_fail_conservatively_without_replay() {
    for scenario in ["content", "path", "policy", "root"] {
        let f = Fixture::new().await;
        let parked = f.proposed().await;
        let approved = approve(&f, &parked).await;
        match scenario {
            "content" => fs::write(
                f.root.join(TARGET),
                "external owner edit; not the approved before",
            )
            .unwrap(),
            "path" => {
                fs::rename(f.root.join(TARGET), f.temp.path().join("saved-target")).unwrap();
                fs::write(
                    f.temp.path().join("outside"),
                    "outside must not be overwritten",
                )
                .unwrap();
                std::os::unix::fs::symlink(f.temp.path().join("outside"), f.root.join(TARGET))
                    .unwrap();
            }
            "policy" => fs::write(f.root.join(".gitignore"), format!("{TARGET}\n")).unwrap(),
            "root" => {
                fs::rename(&f.root, f.temp.path().join("saved-root")).unwrap();
                fs::create_dir(&f.root).unwrap();
                fs::write(f.root.join(TARGET), BEFORE).unwrap();
            }
            _ => unreachable!(),
        }
        let original = fs::read(f.root.join(TARGET)).unwrap();
        let before_review = {
            let store = open(&f.db).await;
            records(&store, &f.agent).await
        };
        let review = f.cli_output(
            &["review-file-edit", &approved.approval.request.invocation_id],
            b"approve\n",
        );
        assert!(!review.status.success(), "stale {scenario}");
        assert_eq!(review.stderr, b"Error: approval unavailable: stored proposal is stale or unverified; no decision recorded\n");
        let store = open(&f.db).await;
        assert_eq!(records(&store, &f.agent).await, before_review);
        drop(store);
        let report = f.dispatch("dispatch-stale");
        assert_eq!(report["accepted"], true, "acceptance is not completion");
        assert_eq!(report["host_calls"], 1);
        assert_eq!(fs::read(f.root.join(TARGET)).unwrap(), original);
        if scenario == "root" {
            assert_eq!(
                fs::read(f.temp.path().join("saved-root").join(TARGET)).unwrap(),
                BEFORE.as_bytes()
            );
            no_stage(&f.temp.path().join("saved-root"));
        }
        if scenario == "path" {
            assert_eq!(
                fs::read(f.temp.path().join("saved-target")).unwrap(),
                BEFORE.as_bytes()
            );
            assert_eq!(fs::read(f.temp.path().join("outside")).unwrap(), original);
        }
        let store = open(&f.db).await;
        let failed = store
            .parked_approval(&approved.approval.request.invocation_id)
            .await
            .unwrap();
        assert_eq!(failed.approval.invocation_state, InvocationState::Unknown);
        assert_eq!(failed.approval.decision, Some(ApprovalDecision::Approved));
        assert_eq!(failed.result, None);
        assert!(
            store
                .snapshot(&f.agent)
                .await
                .unwrap()
                .messages
                .iter()
                .all(|m| m.role != "tool_result")
        );
        assert!(
            retry(&store, &f.agent, "retry-ambiguous-stale")
                .await
                .is_err()
        );
        assert_privacy(&store, &f, &failed).await;
        let durable = records(&store, &f.agent).await;
        drop(store);
        assert_eq!(f.dispatch("dispatch-resubmit")["host_calls"], 0);
        let store = open(&f.db).await;
        assert_eq!(records(&store, &f.agent).await, durable);
        drop(store);
        f.assert_cli_privacy(&failed);
        no_stage(&f.root);
    }
}

#[tokio::test]
async fn real_cli_revoke_and_same_scope_regrant_after_review_never_rehabilitate_approval() {
    for scenario in ["revoke", "regrant", "revoke-then-regrant"] {
        let f = Fixture::new().await;
        let pending = f.proposed().await;
        let approved = approve(&f, &pending).await;
        let epoch = approved.approval.grant_epoch;
        if scenario.contains("revoke") {
            f.cli(&["revoke-write-workspace", &f.agent, "--confirm"], b"");
        }
        if scenario.contains("regrant") {
            f.cli(
                &["grant-write-workspace", &f.agent, &f.scope, "--confirm"],
                b"",
            );
        }
        let store = open(&f.db).await;
        assert_eq!(
            store
                .effect_grant(&f.agent, EffectKind::Write)
                .await
                .unwrap()
                .epoch,
            epoch
                + if scenario == "revoke-then-regrant" {
                    2
                } else {
                    1
                }
        );
        let fenced = store
            .parked_approval(&approved.approval.request.invocation_id)
            .await
            .unwrap();
        assert_eq!(
            fenced.approval.invocation_state,
            InvocationState::NotStarted
        );
        assert_eq!(fenced.approval.decision, Some(ApprovalDecision::Approved));
        assert_eq!(fenced.result, None);
        assert_eq!(
            store.snapshot(&f.agent).await.unwrap().agent.state,
            AgentState::NeedsAttention
        );
        assert!(retry(&store, &f.agent, "retry-missing-pair").await.is_err());
        let before = records(&store, &f.agent).await;
        drop(store);
        assert_eq!(f.dispatch("dispatch-refuse")["host_calls"], 0);
        let output = f.cli_output(
            &["review-file-edit", &approved.approval.request.invocation_id],
            b"approve\n",
        );
        assert!(!output.status.success());
        assert_eq!(
            output.stderr,
            b"Error: approval rejected by current kernel state; no decision recorded\n"
        );
        let store = open(&f.db).await;
        assert_eq!(records(&store, &f.agent).await, before);
        assert_privacy(&store, &f, &fenced).await;
        drop(store);
        f.assert_cli_privacy(&fenced);
        f.unchanged_file();
    }
}

#[tokio::test]
async fn sigkill_before_dispatch_preserves_approved_intent_and_requires_a_new_explicit_submission()
{
    let f = Fixture::new().await;
    let pending = f.proposed().await;
    let approved = approve(&f, &pending).await;
    let store = open(&f.db).await;
    let peer = ready_root(&store, "before-crash-peer").await;
    let before = records(&store, &f.agent).await;
    let peer_before = json!(store.snapshot(&peer).await.unwrap());
    drop(store);
    wait_unlocked(&f.db);
    Running::spawn(f.helper_command("crash-before", &f.agent), b"")
        .sigkill(&f.temp.path().join("crash-before.barrier"));
    let store = open(&f.db).await;
    assert_eq!(records(&store, &f.agent).await, before);
    assert_eq!(
        store
            .parked_approval(&approved.approval.request.invocation_id)
            .await
            .unwrap(),
        approved
    );
    drop(store);
    assert_eq!(f.dispatch("dispatch-inert")["host_calls"], 0);
    f.unchanged_file();
    // Even explicit recovery has nothing to classify for an approved parked wait.
    assert_eq!(
        f.cli(&["recover"], b""),
        "Classified 0 interrupted agent run(s); no external effects were replayed.\n"
    );
    assert_eq!(f.dispatch("dispatch-success")["host_calls"], 1);
    let store = open(&f.db).await;
    assert_eq!(json!(store.snapshot(&peer).await.unwrap()), peer_before);
    assert_eq!(
        store.snapshot(&f.agent).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert_snapshot_pair(&store, &f.agent, r#"{"ok":true}"#, false).await;
    assert_eq!(fs::read(f.root.join(TARGET)).unwrap(), AFTER.as_bytes());
    no_stage(&f.root);
}

#[tokio::test]
async fn sigkill_after_durable_start_needs_explicit_recovery_pair_closure_reconciliation_and_retry()
{
    for reconcile_first in [false, true] {
        let f = Fixture::new().await;
        let pending = f.proposed().await;
        let approved = approve(&f, &pending).await;
        let id = &approved.approval.request.invocation_id;
        let store = open(&f.db).await;
        defer_owner_and_child(&store, &f).await;
        let peer = ready_root(&store, "after-crash-peer").await;
        let peer_before = json!(store.snapshot(&peer).await.unwrap());
        drop(store);
        wait_unlocked(&f.db);
        Running::spawn(f.helper_command("crash-started", &f.agent), b"")
            .sigkill(&f.temp.path().join("crash-started.barrier"));
        f.unchanged_file();
        let store = open(&f.db).await;
        assert_eq!(
            store
                .parked_approval(id)
                .await
                .unwrap()
                .approval
                .invocation_state,
            InvocationState::Started
        );
        assert_eq!(
            store.snapshot(&f.agent).await.unwrap().agent.state,
            AgentState::Running
        );
        let started = records(&store, &f.agent).await;
        drop(store);
        assert_eq!(f.dispatch("dispatch-inert")["host_calls"], 0);
        assert_eq!(f.dispatch("dispatch-resubmit")["host_calls"], 0);
        let output = f.cli_output(
            &[
                "close-approval-call",
                id,
                "--evidence",
                CLOSURE,
                "--confirm",
            ],
            b"",
        );
        assert!(!output.status.success());
        assert_eq!(output.stderr, b"Error: approval call closure unavailable\n");
        let store = open(&f.db).await;
        assert_eq!(
            records(&store, &f.agent).await,
            started,
            "dispatch startup never recovered"
        );
        drop(store);
        assert_eq!(
            f.cli(&["recover"], b""),
            "Classified 1 interrupted agent run(s); no external effects were replayed.\n"
        );
        let store = open(&f.db).await;
        let unknown = store.parked_approval(id).await.unwrap();
        assert_eq!(unknown.approval.invocation_state, InvocationState::Unknown);
        assert_eq!(unknown.result, None);
        assert_eq!(
            store.snapshot(&f.agent).await.unwrap().agent.state,
            AgentState::NeedsAttention
        );
        assert!(
            retry(&store, &f.agent, "retry-missing-pair-and-unknown")
                .await
                .is_err()
        );
        assert_eq!(json!(store.snapshot(&peer).await.unwrap()), peer_before);
        drop(store);
        assert_eq!(f.dispatch("dispatch-resubmit-recovered")["host_calls"], 0);
        if reconcile_first {
            assert_eq!(
                resolve(&f, id, "not-started").state,
                InvocationState::NotStarted
            );
            let store = open(&f.db).await;
            assert_eq!(store.parked_approval(id).await.unwrap().result, None);
            assert!(retry(&store, &f.agent, "retry-missing-pair").await.is_err());
            drop(store);
            close(&f, id);
        } else {
            close(&f, id);
            let store = open(&f.db).await;
            assert_eq!(
                store
                    .parked_approval(id)
                    .await
                    .unwrap()
                    .approval
                    .invocation_state,
                InvocationState::Unknown
            );
            assert!(
                retry(&store, &f.agent, "retry-unresolved-unknown")
                    .await
                    .is_err()
            );
            drop(store);
            assert_eq!(
                resolve(&f, id, "not-started").state,
                InvocationState::NotStarted
            );
        }
        let store = open(&f.db).await;
        let closed = store.parked_approval(id).await.unwrap();
        assert_eq!(closed.recovery_evidence.as_deref(), Some(CLOSURE));
        assert_eq!(closed.approval.decision, Some(ApprovalDecision::Approved));
        assert_eq!(
            store.snapshot(&f.agent).await.unwrap().agent.state,
            AgentState::NeedsAttention
        );
        assert_snapshot_pair(&store, &f.agent, r#"{"error":"interrupted"}"#, true).await;
        assert_privacy(&store, &f, &closed).await;
        retry(&store, &f.agent, "explicit-owner-retry")
            .await
            .unwrap();
        assert_eq!(
            store.snapshot(&f.agent).await.unwrap().agent.state,
            AgentState::Ready
        );
        let ready = records(&store, &f.agent).await;
        drop(store);
        close(&f, id); // Exact closure repeat is event-free even after Retry/reopen.
        let store = open(&f.db).await;
        assert_eq!(records(&store, &f.agent).await, ready);
        drop(store);
        let requests = f.helper("followup", &f.agent);
        assert_eq!(requests.len(), 2);
        assert_request_pair(
            requests.iter().find(|r| r.agent_id == f.agent).unwrap(),
            r#"{"error":"interrupted"}"#,
            true,
        );
        private_free(&serde_json::to_string(&requests).unwrap(), &closed);
        let store = open(&f.db).await;
        assert_privacy(&store, &f, &closed).await;
        assert_eq!(store.parked_approval(id).await.unwrap(), closed);
        assert_eq!(
            store
                .invocations(&f.agent, 0, 100)
                .await
                .unwrap()
                .iter()
                .filter(|i| i.intent.class == EffectClass::Unsafe)
                .count(),
            1,
            "no effect replay on Retry"
        );
        drop(store);
        f.assert_cli_privacy(&closed);
        f.unchanged_file();
    }
}

#[tokio::test]
async fn joined_real_host_live_fences_retain_capacity_and_late_success_constrains_reconciliation() {
    for mode in [
        "live-cancel-before",
        "live-cancel-after",
        "live-regrant-before",
        "live-regrant-after",
        "live-revoke-before",
    ] {
        let f = Fixture::new().await;
        let pending = f.proposed().await;
        let approved = approve(&f, &pending).await;
        let id = &approved.approval.request.invocation_id;
        let store = open(&f.db).await;
        let peer = ready_root(&store, "second-approved-root").await;
        registration::grant_write(&store, &peer, &f.scope)
            .await
            .unwrap();
        drop(store);
        let peer_capture = f.helper("propose-peer", &peer);
        let (rows, output) = f.effects_for(&peer);
        private_free(&output, &approved);
        assert_eq!(rows.len(), 2);
        let peer_id = &rows
            .iter()
            .find(|i| i.intent.class == EffectClass::Unsafe)
            .unwrap()
            .intent
            .id;
        assert_eq!(
            rows.iter()
                .find(|i| i.intent.class == EffectClass::ProviderBillable)
                .unwrap()
                .intent
                .id,
            peer_capture[0].invocation_id
        );
        f.cli(&["review-file-edit", peer_id], b"approve\n");
        assert_eq!(f.dispatch(mode)["host_calls"], 1);
        let store = open(&f.db).await;
        let fenced = store.parked_approval(id).await.unwrap();
        assert_eq!(fenced.approval.invocation_state, InvocationState::Unknown);
        assert_eq!(fenced.result, None);
        assert_eq!(
            store
                .parked_approval(peer_id)
                .await
                .unwrap()
                .approval
                .invocation_state,
            InvocationState::Intent
        );
        assert_eq!(
            store.snapshot(&peer).await.unwrap().agent.state,
            AgentState::WaitingApproval
        );
        assert!(
            retry(&store, &f.agent, "retry-before-closure")
                .await
                .is_err()
        );
        assert_privacy(&store, &f, &fenced).await;
        drop(store);
        if mode.ends_with("-after") {
            assert_eq!(fs::read(f.root.join(TARGET)).unwrap(), AFTER.as_bytes());
            let before_contradiction = {
                let store = open(&f.db).await;
                records(&store, &f.agent).await
            };
            for contradiction in ["failed", "not-started"] {
                let output = f.cli_output(
                    &[
                        "resolve-effect",
                        id,
                        contradiction,
                        "--evidence",
                        RECONCILIATION,
                        "--confirm",
                    ],
                    b"",
                );
                assert!(
                    !output.status.success(),
                    "late success must block {contradiction}"
                );
                assert!(!String::from_utf8_lossy(&output.stdout).contains(RECONCILIATION));
                assert!(!String::from_utf8_lossy(&output.stderr).contains(RECONCILIATION));
                let store = open(&f.db).await;
                assert_eq!(records(&store, &f.agent).await, before_contradiction);
            }
            assert_eq!(
                resolve(&f, id, "succeeded").state,
                InvocationState::Succeeded
            );
        } else {
            f.unchanged_file();
            assert_eq!(
                resolve(&f, id, "not-started").state,
                InvocationState::NotStarted
            );
        }
        close(&f, id);
        let store = open(&f.db).await;
        let closed = store.parked_approval(id).await.unwrap();
        assert_snapshot_pair(&store, &f.agent, r#"{"error":"interrupted"}"#, false).await;
        assert_privacy(&store, &f, &closed).await;
        if mode.contains("cancel") {
            assert_eq!(
                store.snapshot(&f.agent).await.unwrap().agent.state,
                AgentState::Cancelled
            );
            assert!(
                retry(&store, &f.agent, "cancel-remains-terminal")
                    .await
                    .is_err()
            );
        } else {
            assert_eq!(
                store.snapshot(&f.agent).await.unwrap().agent.state,
                AgentState::NeedsAttention
            );
            retry(&store, &f.agent, "explicit-owner-followup")
                .await
                .unwrap();
        }
        drop(store);
        if !mode.contains("cancel") {
            let requests = f.helper("followup", &f.agent);
            assert_eq!(requests.len(), 1);
            assert_request_pair(&requests[0], r#"{"error":"interrupted"}"#, false);
            private_free(&serde_json::to_string(&requests).unwrap(), &closed);
            let store = open(&f.db).await;
            assert_eq!(store.parked_approval(id).await.unwrap(), closed);
            assert_privacy(&store, &f, &closed).await;
        }
        f.assert_cli_privacy(&closed);
        no_stage(&f.root);
    }
}

#[tokio::test]
async fn subprocess_proposal_review_inert_restarts_explicit_real_dispatch_and_provider_followup() {
    dispatch_and_followup(false).await;
}

#[tokio::test]
async fn real_product_dispatch_preserves_unrelated_ready_running_and_exact_pair_before_separate_followup()
 {
    dispatch_and_followup(true).await;
}

async fn dispatch_and_followup(product: bool) {
    let f = Fixture::new().await;
    let mut captured = f.helper("propose", &f.agent);
    f.unchanged_file();
    // Discover through actual CLI JSONL pagination, not runtime ID naming or a
    // manually prepared approval. The final empty page proves exhaustive listing.
    let (rows, effects_output) = f.effects();
    assert_eq!(rows.len(), 2);
    let unsafe_rows: Vec<_> = rows
        .iter()
        .filter(|row| row.intent.class == EffectClass::Unsafe)
        .collect();
    assert_eq!(unsafe_rows.len(), 1);
    let discovered = unsafe_rows[0].intent.id.clone();
    assert_eq!(unsafe_rows[0].state, InvocationState::Intent);
    let provider = rows
        .iter()
        .find(|row| row.intent.class == EffectClass::ProviderBillable)
        .unwrap();
    assert_eq!(provider.state, InvocationState::Succeeded);
    assert_eq!(
        provider.provider_turn.as_ref().unwrap().response,
        Some(response(true))
    );
    assert_eq!(provider.intent.id, captured[0].invocation_id);
    let store = open(&f.db).await;
    let parked = store.parked_approval(&discovered).await.unwrap();
    assert_eq!(parked.provider_invocation_id, provider.intent.id);
    assert_eq!(parked.call_id, CALL);
    assert_ne!(discovered, parked.call_id);
    assert_ne!(discovered, parked.provider_invocation_id);
    assert_ne!(parked.call_id, parked.provider_invocation_id);
    assert_eq!(parked.approval.run_id, captured[0].run_id);
    assert_eq!(parked.approval.request.scope, f.scope);
    assert_eq!(parked.approval.request.kind, EffectKind::Write);
    assert_eq!(parked.approval.request.target, TARGET);
    assert_eq!(parked.approval.decision, None);
    assert_parked(&store, &f, &parked).await;
    private_free(&effects_output, &parked);
    let before_abort = json!(store.events(0, 1000).await.unwrap());
    drop(store);

    // One abort plus a scheduler-progress reopen: not another prompt-race suite.
    let review = f.cli(&["review-file-edit", &discovered], b"abort\n");
    assert_review(&review, &f, &parked);
    assert!(review.ends_with("Aborted; no decision recorded.\n"));
    let store = open(&f.db).await;
    assert_eq!(json!(store.events(0, 1000).await.unwrap()), before_abort);
    assert_parked(&store, &f, &parked).await;
    let pending_peer = ready_root(&store, "pending-peer").await;
    drop(store);
    captured.extend(f.helper("pending-reopen", &pending_peer));
    assert_eq!(
        f.dispatch("dispatch-refuse")["host_calls"],
        0,
        "pending is not approved"
    );

    let store = open(&f.db).await;
    assert_parked(&store, &f, &parked).await;
    // Leave an unrelated ready root for both the real decision command and the
    // next process. The CLI must not schedule it; the explicit runtime then must.
    let approved_peer = ready_root(&store, "approved-peer").await;
    let peer_before = json!(store.snapshot(&approved_peer).await.unwrap());
    drop(store);
    let review = f.cli(&["review-file-edit", &discovered], b"approve\n");
    assert_review(&review, &f, &parked);
    assert!(
        review
            .ends_with("Approved exact stored request; still parked. Approval is not execution.\n")
    );
    let store = open(&f.db).await;
    let approved = store.parked_approval(&discovered).await.unwrap();
    let mut expected = parked.clone();
    expected.approval.decision = Some(ApprovalDecision::Approved);
    assert_eq!(approved, expected, "only the owner decision changed");
    assert_parked(&store, &f, &approved).await;
    assert_eq!(
        json!(store.snapshot(&approved_peer).await.unwrap()),
        peer_before
    );
    assert!(
        store
            .invocations(&approved_peer, 0, 100)
            .await
            .unwrap()
            .is_empty()
    );
    drop(store);

    captured.extend(f.helper("approved-reopen", &approved_peer));
    let store = open(&f.db).await;
    assert_parked(&store, &f, &approved).await;
    assert_eq!(
        store.snapshot(&approved_peer).await.unwrap().agent.state,
        AgentState::Idle
    );
    assert_eq!(
        captured.iter().filter(|r| r.agent_id == f.agent).count(),
        1,
        "no parked provider turn on either restart"
    );
    assert_eq!(
        captured
            .iter()
            .map(|r| r.agent_id.as_str())
            .collect::<Vec<_>>(),
        vec![
            f.agent.as_str(),
            pending_peer.as_str(),
            approved_peer.as_str()
        ]
    );
    private_free(&serde_json::to_string(&captured).unwrap(), &approved);
    drop(store);
    let (reopened, effects) = f.effects();
    assert_eq!(json!(reopened), json!(rows));
    private_free(&effects, &approved);
    f.unchanged_file();

    let store = open(&f.db).await;
    defer_owner_and_child(&store, &f).await;
    let unrelated = ready_root(&store, "dispatch-must-not-schedule").await;
    let unrelated_before = json!(store.snapshot(&unrelated).await.unwrap());
    // A running CHILD leaves root dispatch capacity free. Its separate idle root
    // adds no Ready work to the later explicit provider-enabled follow-up process.
    let running_root = store
        .execute(
            "unrelated-idle-root",
            Command::CreateRoot {
                name: "dispatch-must-not-recover".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let running_child = store
        .execute(
            "unrelated-running-child",
            Command::Spawn {
                parent_id: running_root.clone(),
                name: "preserved running child".into(),
                prompt: "must not recover or replay".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let held_work = store.claim(&running_child).await.unwrap().unwrap();
    let held_provider = "independent unrelated provider @83";
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: held_provider.into(),
                run_id: held_work.run_id.clone(),
                agent_id: running_child.clone(),
                generation: held_work.generation,
                class: EffectClass::ProviderBillable,
                version: "fixture-v1".into(),
                target: "offline-fixture".into(),
                scope: "provider".into(),
                policy: "explicit".into(),
                operation_fingerprint: held_provider.into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(selection()),
        )
        .await
        .unwrap();
    assert!(store.start_invocation(held_provider).await.unwrap());
    assert_eq!(
        store.snapshot(&running_root).await.unwrap().agent.state,
        AgentState::Idle
    );
    assert_eq!(
        store.snapshot(&running_child).await.unwrap().agent.state,
        AgentState::Running
    );
    let held_invocations = store.invocations(&running_child, 0, 100).await.unwrap();
    assert_eq!(held_invocations.len(), 1);
    assert_eq!(held_invocations[0].state, InvocationState::Started);
    assert_eq!(held_invocations[0].intent.run_id, held_work.run_id);
    assert_eq!(held_invocations[0].intent.generation, held_work.generation);
    let mut running_before = Vec::new();
    for id in [&running_root, &running_child] {
        running_before.push((
            id,
            json!({
                "snapshot": store.snapshot(id).await.unwrap(),
                "invocations": store.invocations(id, 0, 100).await.unwrap(),
            }),
        ));
    }
    let before_dispatch = store.parked_approval(&discovered).await.unwrap();
    drop(store);
    assert_eq!(f.dispatch("dispatch-inert")["host_calls"], 0);
    let store = open(&f.db).await;
    assert_eq!(
        store.parked_approval(&discovered).await.unwrap(),
        before_dispatch
    );
    for (id, before) in &running_before {
        assert_eq!(
            json!({
                "snapshot": store.snapshot(id).await.unwrap(),
                "invocations": store.invocations(id, 0, 100).await.unwrap(),
            }),
            *before,
            "inert provider-free process must not recover unrelated work"
        );
    }
    f.unchanged_file();
    drop(store);
    if product {
        assert_eq!(
            success(f.product_dispatch(&discovered)),
            "File edit succeeded; follow-up requires a separate provider start.\n"
        );
    } else {
        assert_eq!(f.dispatch("dispatch-success")["accepted"], true);
    }
    let store = open(&f.db).await;
    let completed = store.parked_approval(&discovered).await.unwrap();
    assert_eq!(
        completed.approval.invocation_state,
        InvocationState::Succeeded
    );
    assert_eq!(
        completed.approval.decision,
        Some(ApprovalDecision::Approved)
    );
    assert_eq!(completed.provider_invocation_id, provider.intent.id);
    assert_eq!(completed.call_id, CALL);
    assert_eq!(completed.result.as_deref(), Some(r#"{"ok":true}"#));
    assert_eq!(
        store.snapshot(&f.agent).await.unwrap().agent.state,
        AgentState::Ready
    );
    for (id, before) in &running_before {
        assert_eq!(
            json!({
                "snapshot": store.snapshot(id).await.unwrap(),
                "invocations": store.invocations(id, 0, 100).await.unwrap(),
            }),
            *before,
            "successful dispatch and joined shutdown must preserve unrelated work"
        );
    }
    assert_eq!(
        json!(store.snapshot(&unrelated).await.unwrap()),
        unrelated_before
    );
    assert!(
        store
            .invocations(&unrelated, 0, 100)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.invocations(&f.agent, 0, 100).await.unwrap().len(), 2);
    assert_snapshot_pair(&store, &f.agent, r#"{"ok":true}"#, true).await;
    assert_privacy(&store, &f, &completed).await;
    assert_eq!(fs::read(f.root.join(TARGET)).unwrap(), AFTER.as_bytes());
    let completed_records = records(&store, &f.agent).await;
    drop(store);
    if product {
        assert_eq!(
            success(f.product_dispatch(&discovered)),
            "File edit already completed; no effect repeated.\n"
        );
    } else {
        assert_eq!(f.dispatch("dispatch-resubmit")["host_calls"], 0);
    }
    let store = open(&f.db).await;
    assert_eq!(records(&store, &f.agent).await, completed_records);
    for (id, before) in &running_before {
        assert_eq!(
            json!({
                "snapshot": store.snapshot(id).await.unwrap(),
                "invocations": store.invocations(id, 0, 100).await.unwrap(),
            }),
            *before,
            "resubmission and joined shutdown must preserve unrelated work"
        );
    }
    drop(store);

    // Only this subsequent explicit provider-enabled process may consume Ready.
    // Provider-enabled startup intentionally recovers the unrelated running child;
    // the preservation assertions above apply only to provider-free processes.
    // It has neither Read nor Write offers, and captures the ACTUAL wire projection.
    let followups = f.helper("followup", &f.agent);
    assert_eq!(followups.len(), 2);
    let followup = followups.iter().find(|r| r.agent_id == f.agent).unwrap();
    assert_request_pair(followup, r#"{"ok":true}"#, true);
    private_free(&serde_json::to_string(&followups).unwrap(), &completed);
    let store = open(&f.db).await;
    assert_eq!(
        store.snapshot(&f.agent).await.unwrap().agent.state,
        AgentState::Idle
    );
    assert_eq!(store.parked_approval(&discovered).await.unwrap(), completed);
    assert_privacy(&store, &f, &completed).await;
    drop(store);
    f.assert_cli_privacy(&completed);
    no_stage(&f.root);
}
