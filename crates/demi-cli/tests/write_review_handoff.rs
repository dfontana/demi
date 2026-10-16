#![cfg(target_os = "linux")]
//! Offline library proposal -> real owner CLI -> inert library restart, not product Write
//! activation or dispatch. Agents remain in-process tasks inside the fixture subprocess.
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command as ProcessCommand, Output, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use demi_core::{
    AgentState, ApprovalDecision, Command, EffectClass, EffectKind, Invocation, InvocationState,
    ParkedApproval, ProposedToolCall, Provider, ProviderFailure, ProviderProgress, ProviderRequest,
    ProviderResponse, ProviderSelection, ProviderUsage, Runtime, RuntimeConfig, Store, TurnOutcome,
    TurnResult, Work, WriteProposalHost,
};
use demi_workspace::{
    file_edit::{self, model::FileWriteProposalHost},
    registration, startup,
};
use serde_json::{Value, json};

const MARKER: &str = "private-offline-write-review-handoff-v1";
const ROOT: &str = "privateRootHandoffSentinel941-é\u{202e}\x1b\x7f";
const TARGET: &str = "modelPathHandoffSentinel769-é\u{202e}";
const BEFORE: &str = "privateBeforeHandoffSentinel307\n\u{202e}\x1b[31m\x7f";
const AFTER: &str = "modelReplacementHandoffSentinel761\né\u{202e}\x1b[32m\x7f";
const CALL: &str = "independent wire call @73 🍰\u{202e}";
const OPERATION: &str = "replace_existing_file";
const WAIT: Duration = Duration::from_secs(5);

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
            .env("DEMI_HANDOFF_AGENT", &self.agent)
            .env("DEMI_HANDOFF_SCOPE", &self.scope)
            .env("DEMI_HANDOFF_MODE", mode)
            .env("DEMI_HANDOFF_SCHEDULED", scheduled_agent)
            .env("DEMI_HANDOFF_REPORT", &report);
        success(run(command, b""));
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
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].agent_id, scheduled_agent);
        assert_offer(&requests[0], mode == "propose");
        requests
    }

    fn cli(&self, args: &[&str], input: &[u8]) -> String {
        wait_unlocked(&self.db);
        let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_demi"));
        command
            .env_clear()
            .current_dir(self.temp.path())
            .arg("--db")
            .arg(&self.db)
            .args(args);
        success(run(command, input))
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
fn run(mut command: ProcessCommand, input: &[u8]) -> Output {
    let mut child = KillOnDrop(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    // Drain BOTH pipes concurrently. Even failure/backtrace output cannot block a
    // child behind an unread pipe; over-budget/nonterminating children are killed.
    let stdout = drain(child.0.stdout.take().unwrap());
    let stderr = drain(child.0.stderr.take().unwrap());
    child.0.stdin.take().unwrap().write_all(input).unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "fixture subprocess timed out");
        thread::sleep(Duration::from_millis(2));
    };
    let output = Output {
        status,
        stdout: stdout.join().unwrap(),
        stderr: stderr.join().unwrap(),
    };
    assert!(output.stdout.len() + output.stderr.len() <= 64 * 1024);
    output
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
        "propose" | "pending-reopen" | "approved-reopen"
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
    let previous = if mode == "propose" {
        assert_eq!(scheduled, agent);
        assert!(store.approvals(&agent, 0, 100).await.unwrap().is_empty());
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
    let before_snapshot = json!(store.snapshot(&agent).await.unwrap());
    let before_invocations = json!(store.invocations(&agent, 0, 100).await.unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let prepared = startup::prepare(&store, None, Some(&scope), || {
        Ok(Arc::new(Offline {
            propose: mode == "propose",
            requests: requests.clone(),
        }) as Arc<dyn Provider>)
    })
    .await
    .unwrap();
    assert!(prepared.read_host.is_none());
    let host: Arc<FileWriteProposalHost> = prepared.write_proposal_host.unwrap();
    assert_eq!(host.advertisement().unwrap().scope, scope);
    // Only the proposal host is installed: no decision source, Read host or writer.
    let runtime = Runtime::start_with_write_proposals(
        store.clone(),
        prepared.provider,
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(1),
        },
        host,
    )
    .await
    .unwrap();
    until_state(
        &store,
        &scheduled,
        if mode == "propose" {
            AgentState::WaitingApproval
        } else {
            AgentState::Idle
        },
    )
    .await;
    tokio::time::timeout(WAIT, runtime.shutdown())
        .await
        .unwrap()
        .unwrap();
    let captured = requests.lock().unwrap().clone();
    assert_eq!(
        captured.len(),
        1,
        "complete request set after joined runtime"
    );
    assert_eq!(captured[0].agent_id, scheduled);
    assert_offer(&captured[0], mode == "propose");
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
    assert_eq!(fs::read(root.join(TARGET)).unwrap(), BEFORE.as_bytes());
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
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

fn private_free(text: &str, parked: &ParkedApproval) {
    for private in [
        "privateBeforeHandoffSentinel307",
        "privateRootHandoffSentinel941",
        "registration_descriptor",
        "Stored validated whole-file diff",
        "PRIVATE, SENSITIVE",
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

#[tokio::test]
async fn subprocess_proposal_effects_discovery_private_review_and_approved_restart_are_inert() {
    let f = Fixture::new().await;
    let mut captured = f.helper("propose", &f.agent);
    f.unchanged_file();
    // Discover through actual CLI JSONL pagination, not runtime ID naming or a
    // manually prepared approval. The final empty page proves exhaustive listing.
    let mut rows = Vec::<Invocation>::new();
    let mut after = 0;
    let mut effects_output = String::new();
    for _ in 0..3 {
        let page = f.cli(
            &[
                "effects",
                "--agent",
                &f.agent,
                "--after",
                &after.to_string(),
                "--limit",
                "1",
            ],
            b"",
        );
        effects_output.push_str(&page);
        let page: Vec<Invocation> = page
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        if page.is_empty() {
            break;
        }
        assert_eq!(page.len(), 1);
        assert!(page[0].sequence > after);
        after = page[0].sequence;
        rows.extend(page);
    }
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
    let effects = f.cli(&["effects", "--agent", &f.agent], b"");
    let reopened: Vec<Value> = effects
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(json!(reopened), json!(rows));
    private_free(&effects, &approved);
    f.unchanged_file();
}
