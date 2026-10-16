#![cfg(target_os = "linux")]
//! Public CLI fixtures: isolated databases/workspaces, offline provider records only.
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command as ProcessCommand, Output, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use demi_core::{
    AgentState, ApprovalDecision, Command, EffectClass, EffectKind, InvocationIntent,
    InvocationState, ParkedApproval, ProposedToolCall, Provider, ProviderFailure, ProviderProgress,
    ProviderRequest, ProviderResponse, ProviderSelection, ProviderUsage, Runtime, RuntimeConfig,
    Store, TurnOutcome, TurnResult, Work,
};
use demi_workspace::{
    file_edit::{self, model},
    registration,
};

const APPROVAL: &str = "approval unrelated \u{202e} 🍰";
const PROVIDER: &str = "provider unrelated \" \u{202e}";
const CALL: &str = "call unrelated \u{202e} 🍰";
const TARGET: &str = "file-é\u{202e}";
const BEFORE: &str = "owneronlybeforetoken\n\u{202e}\x1b[31m\x7f";
const AFTER: &str = "replacement\n";
const PROMPT: &str = "Decision (approve / deny / abort; EOF aborts):\n";

struct Fixture {
    _temp: tempfile::TempDir,
    db: PathBuf,
    root: PathBuf,
    agent: String,
    parked: ParkedApproval,
}

#[derive(Clone, Copy)]
enum Proposal {
    Typed,
    Mismapped,
    Malformed,
}

impl Fixture {
    async fn new(proposal: Proposal) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("store.db");
        let root = temp.path().join("workspace-é\u{202e}\x1b\x7f");
        fs::create_dir(&root).unwrap();
        fs::write(root.join(TARGET), BEFORE).unwrap();
        let store = Store::open(&db).await.unwrap();
        let scope = registration::register(&store, &root, vec![])
            .await
            .unwrap()
            .scope;
        let agent = store
            .execute(
                "root",
                Command::CreateRoot {
                    name: "fixture".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        store
            .execute(
                "send",
                Command::Send {
                    target_id: agent.clone(),
                    source_id: None,
                    text: "propose".into(),
                },
            )
            .await
            .unwrap();
        store
            .set_effect_grant(&agent, EffectKind::Write, Some(&scope))
            .await
            .unwrap();
        let (work, authority) = store.claim_authorized(&agent).await.unwrap().unwrap();
        store
            .prepare_provider_invocation(
                InvocationIntent {
                    id: PROVIDER.into(),
                    run_id: work.run_id,
                    agent_id: agent.clone(),
                    generation: work.generation,
                    class: EffectClass::ProviderBillable,
                    version: "fixture-v1".into(),
                    target: "fixture".into(),
                    scope: "offline".into(),
                    policy: "fixture".into(),
                    operation_fingerprint: PROVIDER.into(),
                    recipient_key: None,
                    retry_of: None,
                },
                Some(selection()),
            )
            .await
            .unwrap();
        assert!(store.start_invocation(PROVIDER).await.unwrap());
        let response = response(AFTER);
        let parked = match proposal {
            Proposal::Typed => {
                model::park_proposal(&store, &authority, PROVIDER, response, &scope, APPROVAL)
                    .await
                    .unwrap()
            }
            Proposal::Mismapped | Proposal::Malformed => {
                let mut request = model::preflight_proposal(&store, &scope, APPROVAL, &response)
                    .await
                    .unwrap();
                let response = if matches!(proposal, Proposal::Mismapped) {
                    self::response("different model replacement")
                } else {
                    request.parameters = b"{malformed private parameters secret}".to_vec();
                    response
                };
                store
                    .park_approval_proposal(&authority, PROVIDER, response, request)
                    .await
                    .unwrap()
            }
        };
        drop(authority);
        drop(store);
        Self {
            _temp: temp,
            db,
            root,
            agent,
            parked,
        }
    }

    async fn open(&self) -> Store {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match Store::open(&self.db).await {
                Ok(store) => return store,
                Err(error)
                    if error.to_string().contains("already open") && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(error) => panic!("open fixture: {error:#}"),
            }
        }
    }

    fn review(&self) -> ReviewProcess {
        ReviewProcess::start(self, APPROVAL)
    }
}

fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: "offline".into(),
        model: "fixture".into(),
    }
}
fn response(replacement: &str) -> ProviderResponse {
    ProviderResponse {
        text: "proposal".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: CALL.into(),
            name: "replace_existing_file".into(),
            arguments_json: serde_json::json!({"path": TARGET, "replacement": replacement})
                .to_string(),
        }],
    }
}

struct ReviewProcess {
    child: Option<Child>,
    lines: mpsc::Receiver<Vec<u8>>,
    reader: Option<thread::JoinHandle<()>>,
    prefix: Vec<u8>,
}
impl ReviewProcess {
    /// A flushed real prompt is the deterministic barrier; stdin is still open.
    /// Retrying only initial DB-lock release avoids timing assumptions about Store drop.
    fn start(fixture: &Fixture, approval: &str) -> Self {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let mut child = command(fixture)
                .arg("review-file-edit")
                .arg(approval)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            let (tx, lines) = mpsc::channel();
            let reader = thread::spawn(move || {
                let mut stdout = BufReader::new(stdout);
                loop {
                    let mut line = Vec::new();
                    if stdout.read_until(b'\n', &mut line).unwrap() == 0 {
                        break;
                    }
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            let mut process = Self {
                child: Some(child),
                lines,
                reader: Some(reader),
                prefix: Vec::new(),
            };
            loop {
                match process.lines.recv_timeout(Duration::from_secs(5)) {
                    Ok(line) => {
                        let prompt = line == PROMPT.as_bytes();
                        process.prefix.extend(line);
                        if prompt {
                            return process;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(error) => panic!("review did not flush prompt: {error}"),
                }
            }
            let output = process.finish(b"");
            if String::from_utf8_lossy(&output.stderr).contains("database unavailable")
                && Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            panic!(
                "review failed before prompt: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn text(&self) -> String {
        String::from_utf8(self.prefix.clone()).unwrap()
    }

    fn finish(mut self, input: &[u8]) -> Output {
        let mut child = self.child.take().unwrap();
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(input).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("review did not terminate on bounded input");
            }
            thread::sleep(Duration::from_millis(5));
        }
        let mut output = child.wait_with_output().unwrap();
        self.reader.take().unwrap().join().unwrap();
        for line in self.lines.try_iter() {
            self.prefix.extend(line);
        }
        output.stdout = std::mem::take(&mut self.prefix);
        assert_visible(&output);
        output
    }
}
impl Drop for ReviewProcess {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
fn command(fixture: &Fixture) -> ProcessCommand {
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_demi"));
    command.arg("--db").arg(&fixture.db);
    command
}
fn assert_visible(output: &Output) {
    assert!(output.stdout.len() + output.stderr.len() <= 64 * 1024);
    for byte in output.stdout.iter().chain(&output.stderr) {
        assert!(
            *byte == b'\n' || (b' '..=b'~').contains(byte),
            "unsafe terminal byte {byte}"
        );
    }
}
async fn unchanged(f: &Fixture) {
    let store = f.open().await;
    assert_eq!(store.parked_approval(APPROVAL).await.unwrap(), f.parked);
    assert_eq!(
        store.snapshot(&f.agent).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert_eq!(fs::read(f.root.join(TARGET)).unwrap(), BEFORE.as_bytes());
}

#[tokio::test]
async fn review_is_private_ascii_complete_and_abort_eof_invalid_inputs_are_inert() {
    let f = Fixture::new(Proposal::Typed).await;
    let store = f.open().await;
    let before_events = serde_json::to_string(&store.events(0, 100).await.unwrap()).unwrap();
    let before_snapshot = serde_json::to_string(&store.snapshot(&f.agent).await.unwrap()).unwrap();
    drop(store);
    for (input, success) in [
        (&b"abort\n"[..], true),
        (&b""[..], true),
        (&b"approve"[..], true),
        (&b"yes\n"[..], false),
        (&b"approve\0\n"[..], false),
        (&b"\xff\n"[..], false),
        (&[b'a'; 33][..], false),
    ] {
        let process = f.review();
        let text = process.text();
        assert!(text.contains("PRIVATE, SENSITIVE, UNREDACTED"));
        assert!(text.contains("not proof of physical user presence"));
        assert!(text.contains("Fresh validation: matched"));
        assert!(text.contains("\\u{202e}")); // metadata uses Rust escapes
        assert!(text.contains("\\u202e")); // validated whole-file diff uses JSON escapes
        assert!(text.contains("\\u001b[31m\\u007f"));
        assert!(text.contains("workspace-\\u{e9}\\u{202e}\\u{1b}\\u{7f}"));
        assert!(text.contains("Persisted decision: \"None\""));
        assert!(text.contains("Persisted invocation state: \"Intent\""));
        let diff = file_edit::inspect(&f.parked.approval.request).unwrap().diff;
        assert!(text.contains(&diff));
        assert!(!text.contains("registration_descriptor"));
        assert!(!text.contains("parameters"));
        let output = process.finish(input);
        assert_eq!(output.status.success(), success);
        unchanged(&f).await;
    }
    let store = f.open().await;
    assert_eq!(
        serde_json::to_string(&store.events(0, 100).await.unwrap()).unwrap(),
        before_events
    );
    assert_eq!(
        serde_json::to_string(&store.snapshot(&f.agent).await.unwrap()).unwrap(),
        before_snapshot
    );
}

#[tokio::test]
async fn approve_exact_request_survives_reopen_and_default_runtime_does_not_dispatch() {
    let f = Fixture::new(Proposal::Typed).await;
    assert!(f.review().finish(b"approve\n").status.success());
    let store = f.open().await;
    let approved = store.parked_approval(APPROVAL).await.unwrap();
    assert_eq!(approved.approval.request, f.parked.approval.request);
    assert_eq!(approved.approval.decision, Some(ApprovalDecision::Approved));
    assert_eq!(approved.approval.invocation_state, InvocationState::Intent);
    assert_eq!(approved.result, None);
    let events = store.events(0, 100).await.unwrap();
    drop(store);
    assert!(f.review().finish(b"approve\n").status.success());
    let store = f.open().await;
    assert_eq!(
        format!("{:?}", store.events(0, 100).await.unwrap()),
        format!("{events:?}")
    );
    drop(store);
    assert!(!f.review().finish(b"deny\n").status.success());
    let store = f.open().await;
    let captured = Arc::new(Mutex::new(Vec::new()));
    let runtime = Runtime::start(
        store.clone(),
        Arc::new(Capture(captured.clone())),
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(1),
        },
    )
    .await
    .unwrap();
    // A peer completion proves the runtime actually scheduled, without timing assertions.
    let peer = store
        .execute(
            "peer",
            Command::CreateRoot {
                name: "peer".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "peer-send",
            Command::Send {
                target_id: peer.clone(),
                source_id: None,
                text: "peer".into(),
            },
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.snapshot(&peer).await.unwrap().agent.state != AgentState::Idle {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    runtime.shutdown().await.unwrap();
    assert_eq!(store.parked_approval(APPROVAL).await.unwrap(), approved);
    assert_eq!(
        store.snapshot(&f.agent).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert_eq!(store.invocations(&f.agent, 0, 100).await.unwrap().len(), 2);
    assert!(
        captured
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.agent_id != f.agent)
    );
    assert_eq!(fs::read(f.root.join(TARGET)).unwrap(), BEFORE.as_bytes());
}

struct Capture(Arc<Mutex<Vec<ProviderRequest>>>);
#[async_trait]
impl Provider for Capture {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("fixture requires projected input")
    }
    async fn turn_request(
        &self,
        _: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        self.0.lock().unwrap().push(request.unwrap());
        Ok(TurnResult {
            outcome: TurnOutcome::Reply("done".into()),
            response: Some(ProviderResponse {
                tool_calls: vec![],
                text: "done".into(),
                ..response(AFTER)
            }),
        })
    }
}

#[tokio::test]
async fn deny_pairs_original_call_before_deferred_mail_once_and_never_schedules() {
    let f = Fixture::new(Proposal::Typed).await;
    let store = f.open().await;
    store
        .execute(
            "defer",
            Command::Send {
                target_id: f.agent.clone(),
                source_id: None,
                text: "deferred owner input".into(),
            },
        )
        .await
        .unwrap();
    drop(store);
    assert!(f.review().finish(b"deny\n").status.success());
    let store = f.open().await;
    let denied = store.parked_approval(APPROVAL).await.unwrap();
    let snapshot = store.snapshot(&f.agent).await.unwrap();
    assert_eq!(snapshot.agent.state, AgentState::Ready);
    assert_eq!(denied.approval.decision, Some(ApprovalDecision::Denied));
    assert_eq!(
        denied.approval.invocation_state,
        InvocationState::NotStarted
    );
    assert_eq!(denied.result.as_deref(), Some(r#"{"error":"denied"}"#));
    let pair_index = snapshot
        .messages
        .iter()
        .position(|m| m.role == "tool_result")
        .unwrap();
    let pair: demi_core::ToolResult =
        serde_json::from_str(&snapshot.messages[pair_index].content).unwrap();
    assert_eq!(pair.call_id, CALL);
    assert_eq!(pair.text, r#"{"error":"denied"}"#);
    assert!(
        snapshot
            .messages
            .iter()
            .position(|m| m.content.contains("deferred owner input"))
            .unwrap()
            > pair_index
    );
    assert_eq!(store.invocations(&f.agent, 0, 100).await.unwrap().len(), 2);
    let events = format!("{:?}", store.events(0, 100).await.unwrap());
    drop(store);
    assert!(f.review().finish(b"deny\n").status.success());
    assert!(!f.review().finish(b"approve\n").status.success());
    let store = f.open().await;
    assert_eq!(format!("{:?}", store.events(0, 100).await.unwrap()), events);
    assert_eq!(store.parked_approval(APPROVAL).await.unwrap(), denied);
    // No review-only before-state, root, diff, or warning can enter durable projections.
    let persisted = serde_json::to_string(&store.snapshot(&f.agent).await.unwrap()).unwrap();
    for private in [
        "owneronlybeforetoken",
        "PRIVATE, SENSITIVE",
        "registration_descriptor",
        "Stored validated whole-file diff",
    ] {
        assert!(!persisted.contains(private));
        assert!(!events.contains(private));
        assert!(
            store
                .search(&f.agent, private, 20)
                .await
                .unwrap()
                .is_empty()
        );
    }
    assert!(!persisted.contains(f.root.to_str().unwrap()));
    // Explicitly starting a later runtime is separate from denial. Capture actual provider input.
    let captured = Arc::new(Mutex::new(Vec::new()));
    let runtime = Runtime::start(
        store.clone(),
        Arc::new(Capture(captured.clone())),
        RuntimeConfig {
            max_workers: 1,
            poll_interval: Duration::from_millis(1),
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while store.snapshot(&f.agent).await.unwrap().agent.state != AgentState::Idle {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    runtime.shutdown().await.unwrap();
    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let context = serde_json::to_string(&requests[0]).unwrap();
    assert!(!context.contains("owneronlybeforetoken"));
    assert!(!context.contains("PRIVATE, SENSITIVE"));
    assert!(!context.contains("registration_descriptor"));
    let pair = requests[0]
        .context
        .iter()
        .find(|m| m.role == demi_core::ContextRole::ToolResult)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<demi_core::ToolResult>(&pair.text)
            .unwrap()
            .call_id,
        CALL
    );
    assert_eq!(fs::read(f.root.join(TARGET)).unwrap(), BEFORE.as_bytes());
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Target,
    Policy,
    Root,
}
fn mutate(f: &Fixture, change: Change) {
    match change {
        Change::Target => fs::write(f.root.join(TARGET), "external change").unwrap(),
        Change::Policy => fs::write(f.root.join(".gitignore"), format!("{TARGET}\n")).unwrap(),
        Change::Root => {
            fs::rename(&f.root, f.root.with_file_name("moved")).unwrap();
            fs::create_dir(&f.root).unwrap();
            fs::write(f.root.join(TARGET), BEFORE).unwrap();
        }
    }
}

#[tokio::test]
async fn prompt_barrier_rechecks_file_policy_and_root_but_denial_remains_safe() {
    for change in [Change::Target, Change::Policy, Change::Root] {
        for approve in [true, false] {
            let f = Fixture::new(Proposal::Typed).await;
            let store = f.open().await;
            let baseline_events = format!("{:?}", store.events(0, 100).await.unwrap());
            drop(store);
            let process = f.review();
            assert!(process.text().contains("Fresh validation: matched"));
            mutate(&f, change);
            let output = process.finish(if approve { b"approve\n" } else { b"deny\n" });
            assert_eq!(output.status.success(), !approve, "{change:?}");
            let store = f.open().await;
            let parked = store.parked_approval(APPROVAL).await.unwrap();
            assert_eq!(parked.approval.request, f.parked.approval.request);
            if approve {
                assert_eq!(parked, f.parked);
                assert_eq!(
                    format!("{:?}", store.events(0, 100).await.unwrap()),
                    baseline_events
                );
                assert_eq!(
                    store.snapshot(&f.agent).await.unwrap().agent.state,
                    AgentState::WaitingApproval
                );
            } else {
                assert_eq!(parked.approval.decision, Some(ApprovalDecision::Denied));
                assert_eq!(
                    store.snapshot(&f.agent).await.unwrap().agent.state,
                    AgentState::Ready
                );
            }
            assert_eq!(
                fs::read(f.root.join(TARGET)).unwrap(),
                if matches!(change, Change::Target) {
                    b"external change".as_slice()
                } else {
                    BEFORE.as_bytes()
                }
            );
        }
    }
}

#[tokio::test]
async fn initially_stale_and_mismapped_proposals_are_inspectable_but_never_authorizable() {
    for proposal in [Proposal::Typed, Proposal::Mismapped] {
        let f = Fixture::new(proposal).await;
        if matches!(proposal, Proposal::Typed) {
            mutate(&f, Change::Target);
        }
        for input in [b"approve\n".as_slice(), b"deny\n".as_slice()] {
            let process = f.review();
            let text = process.text();
            assert!(text.contains("APPROVE DISABLED; only deny / abort allowed"));
            assert!(text.contains("owneronlybeforetoken"));
            let output = process.finish(input);
            assert_eq!(output.status.success(), input == b"deny\n");
            let store = f.open().await;
            let parked = store.parked_approval(APPROVAL).await.unwrap();
            assert_eq!(parked.approval.request, f.parked.approval.request);
            if input == b"approve\n" {
                assert_eq!(parked, f.parked);
            }
        }
    }
}

#[tokio::test]
async fn malformed_typed_requests_unknown_ids_and_cli_failures_never_dump_data_or_decide() {
    let f = Fixture::new(Proposal::Malformed).await;
    for args in [
        vec!["review-file-edit", APPROVAL],
        vec!["review-file-edit", "missing-\x1b\u{202e}"],
        vec!["review-file-edit", ""],
        vec!["review-file-edit"],
        vec!["review-file-edit", APPROVAL, "--untrusted-\x1b\u{202e}"],
    ] {
        let deadline = Instant::now() + Duration::from_secs(5);
        let output = loop {
            let output = command(&f).args(&args).output().unwrap();
            if String::from_utf8_lossy(&output.stderr).contains("database unavailable")
                && Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            break output;
        };
        assert!(!output.status.success());
        assert_visible(&output);
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private parameters secret"));
    }
    let help = command(&f)
        .args(["review-file-edit", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    assert_visible(&help);
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("never execute or schedule")
    );
    unchanged(&f).await;
}

#[tokio::test]
async fn cancelled_or_regranted_live_fences_cannot_be_rehabilitated_by_fresh_review() {
    for regrant in [false, true] {
        let f = Fixture::new(Proposal::Typed).await;
        let store = f.open().await;
        if regrant {
            store
                .set_effect_grant(
                    &f.agent,
                    EffectKind::Write,
                    Some(&f.parked.approval.request.scope),
                )
                .await
                .unwrap();
        } else {
            store
                .execute(
                    "cancel",
                    Command::Cancel {
                        target_id: f.agent.clone(),
                    },
                )
                .await
                .unwrap();
        }
        let before = store.parked_approval(APPROVAL).await.unwrap();
        drop(store);
        let process = f.review();
        assert!(process.text().contains("Fresh validation: matched"));
        assert!(!process.finish(b"approve\n").status.success());
        let store = f.open().await;
        assert_eq!(store.parked_approval(APPROVAL).await.unwrap(), before);
    }
}
