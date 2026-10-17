//! Core-only owner closure through real, credential-cleared CLI subprocesses.
//! Shared Unix fixtures use no filesystem host, typed preflight, runtime or network.
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command as ProcessCommand, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use demi_core::{
    AgentState, ApprovalDecision, ApprovalRequest, Command, EffectClass, EffectKind,
    InvocationIntent, InvocationState, ProposedToolCall, ProviderResponse, ProviderSelection,
    ProviderUsage, Resolution, RunAuthority, Store, Work,
};
use serde_json::{Value, json};

const NAME: &str = "close-approval-call";
const APPROVAL: &str = "opaque unsafe #71 🍰\u{202e}";
const PROVIDER: &str = "wire authority :: independent \"é";
const CALL: &str = "model call !49 \u{202e}🍰";
const SCOPE: &str = "unregistered opaque Write scope";
const REQUEST_SECRET: &str = "privateApprovalPayloadSentinel912";
const EVIDENCE: &str = " nonsecretClosureEvidenceSentinel713 é\u{202e}\x1b[31m\x7f\n ";
const SUCCESS: &str = "Interrupted approval call closed; no effect reconciled or agent retried.\n";
const PARSE_ERROR: &str = "invalid close-approval-call arguments; use close-approval-call --help\n";
const DB_ERROR: &str = "Error: approval call closure database unavailable\n";
const OP_ERROR: &str = "Error: approval call closure unavailable\n";
const WAIT: Duration = Duration::from_secs(5);

fn command(db: &Path) -> ProcessCommand {
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_demi"));
    // Never inspect real credentials; inheritance is removed entirely.
    command
        .env_clear()
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LIB_BACKTRACE", "1")
        .arg("--db")
        .arg(db);
    command
}
fn closure(db: &Path, id: &str, evidence: &str) -> ProcessCommand {
    let mut command = command(db);
    command.args([NAME, id, "--evidence", evidence, "--confirm"]);
    command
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
        pipe.take(64 * 1024 + 1).read_to_end(&mut bytes).unwrap();
        bytes
    })
}
fn run(command: ProcessCommand) -> Output {
    run_output(command, None)
}
fn run_output(mut command: ProcessCommand, output_file: Option<File>) -> Output {
    let mut child = KillOnDrop(
        command
            .stdin(Stdio::null())
            .stdout(output_file.map_or_else(Stdio::piped, Stdio::from))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    // Concurrent drains and a bounded wait prevent either pipe or a hung child
    // from wedging the suite. The guard kills/reaps even when an assertion panics.
    let stdout = child.0.stdout.take().map(drain);
    let stderr = drain(child.0.stderr.take().unwrap());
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
        stdout: stdout.map_or_else(Vec::new, |reader| reader.join().unwrap()),
        stderr: stderr.join().unwrap(),
    };
    assert!(output.stdout.len() <= 64 * 1024);
    assert!(output.stderr.len() <= 64 * 1024);
    output
}
fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    String::from_utf8(output.stdout).unwrap()
}
fn failure(output: Output, expected: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, expected.as_bytes());
    assert!(output.stderr.is_ascii());
}

// Wait only before launching a command, with all fixture handles dropped. Never
// retry a subprocess based on sanitized stderr (which cannot classify a failure).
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
async fn open(db: &Path) -> Store {
    let deadline = Instant::now() + WAIT;
    loop {
        match Store::open(db).await {
            Ok(store) => return store,
            // Match only typed, definite pre-operation lock contention in the
            // anyhow chain, not text or unrelated database/operation failures.
            Err(error)
                if error.chain().any(|cause| {
                    matches!(
                        cause.downcast_ref::<std::fs::TryLockError>(),
                        Some(std::fs::TryLockError::WouldBlock)
                    ) || cause
                        .downcast_ref::<io::Error>()
                        .is_some_and(|error| error.kind() == io::ErrorKind::WouldBlock)
                }) && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            Err(error) => panic!("fixture Store open: {error:#}"),
        }
    }
}
async fn root(store: &Store, name: &str) -> String {
    let agent = store
        .execute(
            &format!("create-{name}"),
            Command::CreateRoot { name: name.into() },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            &format!("send-{name}"),
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "begin".into(),
            },
        )
        .await
        .unwrap();
    agent
}
fn request(id: &str) -> ApprovalRequest {
    ApprovalRequest {
        invocation_id: id.into(),
        kind: EffectKind::Write,
        operation: "replace_existing_file".into(),
        target: "absent-target".into(),
        // Deliberately malformed typed file-edit bytes, including NUL. Core treats
        // these as opaque: successful closure proves no file-edit decoder/preflight.
        parameters: format!("{{malformed {REQUEST_SECRET}\0 owner-only before/diff}}").into_bytes(),
        version: "demi-file-edit-v1".into(),
        scope: SCOPE.into(),
    }
}
fn response(call: &str) -> ProviderResponse {
    ProviderResponse {
        text: "proposal".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: call.into(),
            name: "replace_existing_file".into(),
            arguments_json: r#"{"path":"absent-target","replacement":"model text"}"#.into(),
        }],
    }
}
async fn provider(store: &Store, agent: &str, id: &str) -> (Work, RunAuthority) {
    let (work, authority) = store.claim_authorized(agent).await.unwrap().unwrap();
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: id.into(),
                run_id: work.run_id.clone(),
                agent_id: agent.into(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "offline-v1".into(),
                target: "fixture-model".into(),
                scope: "offline-provider".into(),
                policy: "fixture".into(),
                operation_fingerprint: id.into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "offline".into(),
                model: "fixture".into(),
            }),
        )
        .await
        .unwrap();
    assert!(store.start_invocation(id).await.unwrap());
    (work, authority)
}

struct Fixture {
    _temp: tempfile::TempDir,
    db: PathBuf,
    agent: String,
    peer: String,
}
impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("db");
        let store = open(&db).await;
        let agent = root(&store, "parked").await;
        store
            .set_effect_grant(&agent, EffectKind::Write, Some(SCOPE))
            .await
            .unwrap();
        let (_, authority) = provider(&store, &agent, PROVIDER).await;
        let parked = store
            .park_approval_proposal(&authority, PROVIDER, response(CALL), request(APPROVAL))
            .await
            .unwrap();
        assert_eq!(parked.provider_invocation_id, PROVIDER);
        assert_eq!(parked.call_id, CALL);
        for (key, text) in [
            ("later-one", "deferred first"),
            ("later-two", "deferred second"),
        ] {
            store
                .execute(
                    key,
                    Command::Send {
                        target_id: agent.clone(),
                        source_id: None,
                        text: text.into(),
                    },
                )
                .await
                .unwrap();
        }
        let peer = root(&store, "untouched-ready-peer").await;
        drop(authority);
        drop(store);
        Self {
            _temp: temp,
            db,
            agent,
            peer,
        }
    }
    fn close(&self, id: &str, evidence: &str) -> Output {
        wait_unlocked(&self.db);
        run(closure(&self.db, id, evidence))
    }
    async fn fence(&self, mode: u8, approved: bool) {
        let store = open(&self.db).await;
        if approved {
            store
                .approve_parked_approval(&request(APPROVAL))
                .await
                .unwrap();
        }
        match mode {
            0 => {
                store
                    .execute(
                        "cancel",
                        Command::Cancel {
                            target_id: self.agent.clone(),
                        },
                    )
                    .await
                    .unwrap();
            }
            1 => {
                store
                    .set_effect_grant(&self.agent, EffectKind::Write, None)
                    .await
                    .unwrap();
            }
            2 => {
                store
                    .set_effect_grant(&self.agent, EffectKind::Write, Some(SCOPE))
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
    }
    // State which closure is never permitted to change. Public fixture APIs only;
    // approval equality below additionally preserves run/decision/request/epoch.
    async fn protected(&self, store: &Store) -> Value {
        let snapshot = store.snapshot(&self.agent).await.unwrap();
        let write = store
            .effect_grant(&self.agent, EffectKind::Write)
            .await
            .unwrap();
        let process = store
            .effect_grant(&self.agent, EffectKind::Process)
            .await
            .unwrap();
        json!({
            "agent": snapshot.agent,
            "mailbox": snapshot.mailbox,
            "effects": store.invocations(&self.agent, 0, 100).await.unwrap(),
            "read": store.workspace_grant(&self.agent).await.unwrap(),
            "write": [json!(write.scope), json!(write.epoch)],
            "process": [json!(process.scope), json!(process.epoch)],
            "peer": store.snapshot(&self.peer).await.unwrap(),
            "peer_effects": store.invocations(&self.peer, 0, 100).await.unwrap(),
        })
    }
    async fn observed(&self, store: &Store) -> Value {
        json!({
            "protected": self.protected(store).await,
            "parked": format!("{:?}", store.parked_approval(APPROVAL).await.unwrap()),
            "messages": store.snapshot(&self.agent).await.unwrap().messages,
            "events": store.events(0, 1000).await.unwrap(),
        })
    }
    fn public_cli_privacy(&self) {
        wait_unlocked(&self.db);
        for args in [
            vec!["effects", "--agent", self.agent.as_str()],
            vec!["transcript", self.agent.as_str()],
        ] {
            let mut cmd = command(&self.db);
            cmd.args(args);
            let text = success(run(cmd));
            assert!(!text.contains(REQUEST_SECRET));
            assert!(!text.contains("nonsecretClosureEvidenceSentinel713"));
            assert!(!text.contains(&serde_json::to_string(&request(APPROVAL).parameters).unwrap()));
        }
    }
    async fn privacy_and_order(&self, store: &Store, evidence: &str) {
        let snapshot = store.snapshot(&self.agent).await.unwrap();
        assert_eq!(
            snapshot
                .messages
                .iter()
                .map(|m| m.role.as_str())
                .collect::<Vec<_>>(),
            ["user", "assistant_calls", "tool_result", "user", "user"]
        );
        let paired: Value = serde_json::from_str(&snapshot.messages[2].content).unwrap();
        assert_eq!(
            paired,
            json!({"call_id": CALL, "text": r#"{"error":"interrupted"}"#})
        );
        assert_eq!(snapshot.messages[3].content, "deferred first");
        assert_eq!(snapshot.messages[4].content, "deferred second");
        let projection = json!({
            "snapshot": snapshot,
            "events": store.events(0, 1000).await.unwrap(),
            "effects": store.invocations(&self.agent, 0, 100).await.unwrap(),
        })
        .to_string();
        assert!(
            !projection.contains(&serde_json::to_string(&request(APPROVAL).parameters).unwrap())
        );
        for secret in [
            REQUEST_SECRET,
            "nonsecretClosureEvidenceSentinel713",
            evidence,
        ] {
            assert!(!projection.contains(secret));
            if !secret.trim().is_empty() && secret.len() <= 512 {
                assert!(
                    store
                        .search(&self.agent, secret, 10)
                        .await
                        .unwrap()
                        .is_empty()
                );
            }
        }
        assert_eq!(
            store.snapshot(&self.peer).await.unwrap().agent.state,
            AgentState::Ready
        );
        assert!(
            store
                .invocations(&self.peer, 0, 100)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(store.registered_workspaces().await.unwrap().is_empty());
        assert!(!self._temp.path().join("absent-target").exists());
        let entries = fs::read_dir(self._temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        assert!(entries.iter().all(|name| {
            ["db", "db.lock", "db-wal", "db-shm"]
                .iter()
                .any(|allowed| name == allowed)
        }));
    }
}
async fn retry(store: &Store, agent: &str, key: &str) -> anyhow::Result<demi_core::Receipt> {
    store
        .execute(
            key,
            Command::Retry {
                target_id: agent.into(),
            },
        )
        .await
}
async fn parked_state(store: &Store) -> InvocationState {
    store.approval(APPROVAL).await.unwrap().invocation_state
}

#[test]
fn parser_help_confirmation_and_invalid_utf8_are_safe_before_open() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("must-not-create/private-db\x1b[31m");
    let mut help = command(&db);
    help.args([NAME, "--help"]);
    let help = success(run(help));
    for text in [
        "durably fenced",
        "Close TUI first",
        "not authenticated",
        "Exact approval/unsafe invocation ID",
        "--evidence",
        "--confirm",
    ] {
        assert!(help.contains(text), "{help}");
    }
    for args in [
        vec![NAME],
        vec![NAME, APPROVAL],
        vec![NAME, APPROVAL, "--evidence", EVIDENCE],
        vec![NAME, APPROVAL, "--confirm"],
        vec![NAME, APPROVAL, "--confirm", "--evidence"],
        vec![
            NAME,
            APPROVAL,
            "--evidence",
            EVIDENCE,
            "--confirm",
            "--private\x1b[31m",
        ],
        vec![NAME, "write-workspace-grant", "--evidence", EVIDENCE],
        vec![NAME, "review-file-edit", "--evidence", EVIDENCE],
    ] {
        let mut cmd = command(&db);
        cmd.args(args);
        failure(run(cmd), PARSE_ERROR);
    }
    for args in [vec![NAME], vec![NAME, APPROVAL, "--confirm", "--evidence"]] {
        let mut cmd = command(&db);
        cmd.args(args)
            .arg(OsStr::from_bytes(b"private\xff\x1b[31m"));
        failure(run(cmd), PARSE_ERROR);
    }
    // Even an invalid global option with a value or an unknown command prefix
    // must not send untrusted arguments through clap's diagnostic renderer.
    for prefix in [
        vec!["--private-sentinel\x1b[31m", "private-value"],
        vec!["private-command-sentinel\x1b[31m"],
    ] {
        let mut cmd = command(&db);
        cmd.args(prefix)
            .args([NAME, APPROVAL, "--evidence", EVIDENCE, "--confirm"]);
        failure(run(cmd), PARSE_ERROR);
    }
    // Global DB spelling and command names used as legacy data must not confuse
    // the sensitive error path; legacy command behavior remains unchanged.
    let mut equals = ProcessCommand::new(env!("CARGO_BIN_EXE_demi"));
    equals
        .env_clear()
        .arg(format!("--db={}", db.display()))
        .args([NAME, APPROVAL]);
    failure(run(equals), PARSE_ERROR);
    let mut legacy = command(&db);
    legacy.args(["grant-write-workspace", "agent", NAME]);
    failure(
        run(legacy),
        "invalid write workspace grant arguments; use --help\n",
    );
    let mut version = command(&db);
    version.args(["--version", NAME]);
    assert!(success(run(version)).starts_with("demi "));
    assert!(!db.parent().unwrap().exists());
}

#[tokio::test]
async fn database_ownership_corruption_and_path_errors_are_sanitized_with_backtraces() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let fixture = Fixture::new().await;
    let store = open(&fixture.db).await;
    let before = fixture.observed(&store).await;
    failure(run(closure(&fixture.db, APPROVAL, EVIDENCE)), DB_ERROR);
    assert_eq!(fixture.observed(&store).await, before);
    let corrupt = fixture._temp.path().join("private-corrupt\x1b[31m");
    fs::write(&corrupt, b"private-not-a-sqlite-database").unwrap();
    failure(run(closure(&corrupt, APPROVAL, EVIDENCE)), DB_ERROR);
    assert_eq!(
        fs::read(&corrupt).unwrap(),
        b"private-not-a-sqlite-database"
    );
    let blocked = fixture._temp.path().join("private-blocked\x1b[31m");
    fs::write(&blocked, b"not a directory").unwrap();
    failure(
        run(closure(&blocked.join("private-db"), APPROVAL, EVIDENCE)),
        DB_ERROR,
    );
    let directory = fixture._temp.path().join("private-directory");
    fs::create_dir(&directory).unwrap();
    failure(run(closure(&directory, APPROVAL, EVIDENCE)), DB_ERROR);
    let invalid = fixture
        ._temp
        .path()
        .join(OsStr::from_bytes(b"private\xff\x1b[31m"));
    fs::create_dir(&invalid).unwrap();
    failure(run(closure(&invalid, APPROVAL, EVIDENCE)), DB_ERROR);
}

#[tokio::test]
async fn invalid_ids_and_evidence_fail_without_changing_any_observed_state() {
    let fixture = Fixture::new().await;
    fixture.fence(1, false).await;
    let store = open(&fixture.db).await;
    let before = fixture.observed(&store).await;
    drop(store);
    for id in [
        "",
        " \n ",
        "unknown-private\x1b[31m",
        PROVIDER,
        CALL,
        &"i".repeat(129),
    ] {
        failure(fixture.close(id, EVIDENCE), OP_ERROR);
    }
    for evidence in [
        "".into(),
        " \n\t".into(),
        "e".repeat(2049),
        "é".repeat(1025),
        format!("{}x", "🍰".repeat(512)),
    ] {
        failure(fixture.close(APPROVAL, &evidence), OP_ERROR);
    }
    let store = open(&fixture.db).await;
    assert_eq!(fixture.observed(&store).await, before);
}

#[tokio::test]
async fn pending_and_approved_cancel_revoke_and_same_scope_regrant_close_only_the_pair() {
    for approved in [false, true] {
        for mode in 0..3 {
            let fixture = Fixture::new().await;
            fixture.fence(mode, approved).await;
            let store = open(&fixture.db).await;
            let original = store.parked_approval(APPROVAL).await.unwrap();
            assert_eq!(
                original.approval.decision,
                approved.then_some(ApprovalDecision::Approved)
            );
            assert_eq!(
                original.approval.invocation_state,
                if mode == 0 {
                    InvocationState::Cancelled
                } else {
                    InvocationState::NotStarted
                }
            );
            assert!(
                retry(&store, &fixture.agent, "retry-before-closure")
                    .await
                    .is_err()
            );
            let protected = fixture.protected(&store).await;
            let events = store.events(0, 1000).await.unwrap().len();
            drop(store);
            assert_eq!(success(fixture.close(APPROVAL, EVIDENCE)), SUCCESS);
            if !approved && mode == 0 {
                fixture.public_cli_privacy();
            }
            let store = open(&fixture.db).await;
            let closed = store.parked_approval(APPROVAL).await.unwrap();
            assert_eq!(closed.approval, original.approval);
            assert_eq!(closed.provider_invocation_id, PROVIDER);
            assert_eq!(closed.call_id, CALL);
            assert_eq!(closed.result.as_deref(), Some(r#"{"error":"interrupted"}"#));
            assert_eq!(closed.recovery_evidence.as_deref(), Some(EVIDENCE));
            assert_eq!(fixture.protected(&store).await, protected);
            assert_eq!(store.events(0, 1000).await.unwrap().len(), events + 1);
            fixture.privacy_and_order(&store, EVIDENCE).await;
            let closed_state = fixture.observed(&store).await;
            drop(store);
            assert_eq!(success(fixture.close(APPROVAL, EVIDENCE)), SUCCESS);
            failure(fixture.close(APPROVAL, EVIDENCE.trim()), OP_ERROR);
            let store = open(&fixture.db).await;
            assert_eq!(fixture.observed(&store).await, closed_state);
            // Retry remains a separate owner operation, never part of the CLI.
            if mode != 0 {
                retry(&store, &fixture.agent, "owner-explicit-retry")
                    .await
                    .unwrap();
                assert_eq!(
                    store.snapshot(&fixture.agent).await.unwrap().agent.state,
                    AgentState::Ready
                );
                let after_retry = fixture.observed(&store).await;
                drop(store);
                assert_eq!(success(fixture.close(APPROVAL, EVIDENCE)), SUCCESS);
                let store = open(&fixture.db).await;
                assert_eq!(fixture.observed(&store).await, after_retry);
                assert_eq!(store.parked_approval(APPROVAL).await.unwrap(), closed);
            }
        }
    }
}

#[tokio::test]
async fn evidence_limit_counts_utf8_bytes_and_preserves_exact_bytes() {
    for evidence in ["e".repeat(2048), "é".repeat(1024), "🍰".repeat(512)] {
        assert_eq!(evidence.len(), 2048);
        let fixture = Fixture::new().await;
        fixture.fence(2, false).await;
        assert_eq!(success(fixture.close(APPROVAL, &evidence)), SUCCESS);
        let store = open(&fixture.db).await;
        let closed = store.parked_approval(APPROVAL).await.unwrap();
        assert_eq!(closed.recovery_evidence, Some(evidence.clone()));
        let before = fixture.observed(&store).await;
        drop(store);
        assert_eq!(success(fixture.close(APPROVAL, &evidence)), SUCCESS);
        let store = open(&fixture.db).await;
        assert_eq!(fixture.observed(&store).await, before);
    }
}

#[tokio::test]
async fn active_pending_approved_and_started_are_rejected_without_automatic_recovery() {
    for state in 0..3 {
        let fixture = Fixture::new().await;
        let store = open(&fixture.db).await;
        if state > 0 {
            store
                .approve_parked_approval(&request(APPROVAL))
                .await
                .unwrap();
        }
        if state == 2 {
            drop(
                store
                    .start_parked_effect(&request(APPROVAL))
                    .await
                    .unwrap()
                    .unwrap(),
            );
        }
        let before = fixture.observed(&store).await;
        drop(store); // Started simulates lost dispatch observations on process exit.
        failure(fixture.close(APPROVAL, EVIDENCE), OP_ERROR);
        let store = open(&fixture.db).await;
        assert_eq!(fixture.observed(&store).await, before);
        assert_eq!(
            store.snapshot(&fixture.agent).await.unwrap().agent.state,
            if state == 2 {
                AgentState::Running
            } else {
                AgentState::WaitingApproval
            }
        );
    }
}

#[tokio::test]
async fn started_restart_requires_separate_recovery_closure_reconciliation_and_retry() {
    let fixture = Fixture::new().await;
    let store = open(&fixture.db).await;
    store
        .approve_parked_approval(&request(APPROVAL))
        .await
        .unwrap();
    drop(
        store
            .start_parked_effect(&request(APPROVAL))
            .await
            .unwrap()
            .unwrap(),
    );
    drop(store);
    failure(fixture.close(APPROVAL, EVIDENCE), OP_ERROR);
    let store = open(&fixture.db).await;
    assert_eq!(store.recover().await.unwrap(), 1); // Explicit owner fixture operation.
    assert_eq!(parked_state(&store).await, InvocationState::Unknown);
    assert!(
        retry(&store, &fixture.agent, "retry-before-pair")
            .await
            .is_err()
    );
    let protected = fixture.protected(&store).await;
    drop(store);
    assert_eq!(success(fixture.close(APPROVAL, EVIDENCE)), SUCCESS);
    let store = open(&fixture.db).await;
    assert_eq!(fixture.protected(&store).await, protected);
    assert_eq!(parked_state(&store).await, InvocationState::Unknown);
    fixture.privacy_and_order(&store, EVIDENCE).await;
    assert!(
        retry(&store, &fixture.agent, "retry-still-unknown")
            .await
            .is_err()
    );
    assert!(
        store
            .start_parked_effect(&request(APPROVAL))
            .await
            .unwrap()
            .is_none()
    );
    store
        .reconcile_invocation(
            APPROVAL,
            Resolution::Failed,
            "separate nonsecret manual assertion",
        )
        .await
        .unwrap();
    assert_eq!(
        store.snapshot(&fixture.agent).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    retry(&store, &fixture.agent, "owner-explicit-retry")
        .await
        .unwrap();
    let after_retry = fixture.observed(&store).await;
    drop(store);
    assert_eq!(success(fixture.close(APPROVAL, EVIDENCE)), SUCCESS);
    let store = open(&fixture.db).await;
    assert_eq!(fixture.observed(&store).await, after_retry);
    let (work, _) = store
        .claim_authorized(&fixture.agent)
        .await
        .unwrap()
        .unwrap();
    let provider_context = serde_json::to_string(&work.messages).unwrap();
    assert!(!provider_context.contains(REQUEST_SECRET));
    assert!(!provider_context.contains("nonsecretClosureEvidenceSentinel713"));
}

#[tokio::test]
async fn manual_reconciliation_before_closure_still_blocks_retry_until_missing_pair_closed() {
    for resolution in [
        Resolution::Succeeded,
        Resolution::Failed,
        Resolution::NotStarted,
    ] {
        let fixture = Fixture::new().await;
        let store = open(&fixture.db).await;
        store
            .approve_parked_approval(&request(APPROVAL))
            .await
            .unwrap();
        let dispatch = store
            .start_parked_effect(&request(APPROVAL))
            .await
            .unwrap()
            .unwrap();
        assert!(store.fail_parked_effect(&dispatch).await.unwrap());
        store
            .reconcile_invocation(APPROVAL, resolution, "separate nonsecret manual assertion")
            .await
            .unwrap();
        assert!(
            retry(&store, &fixture.agent, "retry-missing-pair")
                .await
                .is_err()
        );
        let protected = fixture.protected(&store).await;
        drop(dispatch);
        drop(store);
        assert_eq!(success(fixture.close(APPROVAL, EVIDENCE)), SUCCESS);
        let store = open(&fixture.db).await;
        assert_eq!(fixture.protected(&store).await, protected);
        fixture.privacy_and_order(&store, EVIDENCE).await;
        assert_eq!(
            store.snapshot(&fixture.agent).await.unwrap().agent.state,
            AgentState::NeedsAttention
        );
        retry(&store, &fixture.agent, "owner-explicit-retry")
            .await
            .unwrap();
        assert_eq!(
            store.snapshot(&fixture.agent).await.unwrap().agent.state,
            AgentState::Ready
        );
    }
}

#[tokio::test]
async fn denied_and_successful_pairs_cannot_be_replaced_by_interrupted_closure() {
    for succeeded in [false, true] {
        let fixture = Fixture::new().await;
        let store = open(&fixture.db).await;
        if succeeded {
            store
                .approve_parked_approval(&request(APPROVAL))
                .await
                .unwrap();
            let dispatch = store
                .start_parked_effect(&request(APPROVAL))
                .await
                .unwrap()
                .unwrap();
            assert!(store.complete_parked_effect(&dispatch).await.unwrap());
        } else {
            store.deny_parked_approval(APPROVAL).await.unwrap();
        }
        let before = fixture.observed(&store).await;
        drop(store);
        failure(fixture.close(APPROVAL, EVIDENCE), OP_ERROR);
        let store = open(&fixture.db).await;
        assert_eq!(fixture.observed(&store).await, before);
    }
}

#[tokio::test]
async fn native_control_schema8_and_nonexistent_ids_are_not_parked_approvals() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    let store = open(&db).await;
    let schema8 = root(&store, "schema8").await;
    let (_, authority) = store.claim_authorized(&schema8).await.unwrap().unwrap();
    store
        .prepare_approval(&authority, request("schema8-exact-id"))
        .await
        .unwrap();
    drop(authority);
    store
        .execute(
            "cancel-schema8",
            Command::Cancel {
                target_id: schema8.clone(),
            },
        )
        .await
        .unwrap();

    let native = root(&store, "native").await;
    let (_, authority) = provider(&store, &native, "native-provider").await;
    let mut proposal = response("independent-native-call");
    proposal.tool_calls[0].name = "read_file".into();
    proposal.tool_calls[0].arguments_json = r#"{"path":"absent-target","max_bytes":1}"#.into();
    assert!(
        store
            .finish_authorized_native_provider_invocation(
                &authority,
                "native-provider",
                "proposal",
                false,
                Some(proposal)
            )
            .await
            .unwrap()
    );
    let native_id = store
        .invocations(&native, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .find(|entry| entry.native_call.is_some())
        .unwrap()
        .intent
        .id;
    drop(authority);

    let control = root(&store, "control").await;
    let (_, authority) = provider(&store, &control, "control-provider").await;
    let mut proposal = response("independent-control-call");
    proposal.tool_calls[0].name = "message_agent".into();
    proposal.tool_calls[0].arguments_json = r#"{"target_id":"missing","text":"hello"}"#.into();
    assert!(
        store
            .finish_authorized_provider_invocation(
                &authority,
                "control-provider",
                "proposal",
                false,
                Some(proposal)
            )
            .await
            .unwrap()
    );
    drop(authority);
    let before = json!({
        "schema8": format!("{:?}", store.approval("schema8-exact-id").await.unwrap()),
        "native": store.snapshot(&native).await.unwrap(),
        "native-effects": store.invocations(&native, 0, 100).await.unwrap(),
        "control": store.snapshot(&control).await.unwrap(),
        "events": store.events(0, 1000).await.unwrap(),
    });
    drop(store);
    wait_unlocked(&db);
    for id in [
        "schema8-exact-id",
        &native_id,
        "independent-native-call",
        "independent-control-call",
        "control-provider",
        "does-not-exist",
    ] {
        failure(run(closure(&db, id, EVIDENCE)), OP_ERROR);
    }
    let store = open(&db).await;
    assert_eq!(
        json!({
            "schema8": format!("{:?}", store.approval("schema8-exact-id").await.unwrap()),
            "native": store.snapshot(&native).await.unwrap(),
            "native-effects": store.invocations(&native, 0, 100).await.unwrap(),
            "control": store.snapshot(&control).await.unwrap(),
            "events": store.events(0, 1000).await.unwrap(),
        }),
        before
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn output_failure_after_commit_is_fixed_and_leaves_one_persisted_closure() {
    let fixture = Fixture::new().await;
    fixture.fence(1, false).await;
    let store = open(&fixture.db).await;
    let protected = fixture.protected(&store).await;
    let events = store.events(0, 1000).await.unwrap().len();
    drop(store);
    wait_unlocked(&fixture.db);
    failure(
        run_output(
            closure(&fixture.db, APPROVAL, EVIDENCE),
            Some(File::options().write(true).open("/dev/full").unwrap()),
        ),
        "Error: approval call closure output unavailable; inspect persisted closure before retrying\n",
    );
    // Do not rerun a failed command. Inspect the persisted state after process exit.
    let store = open(&fixture.db).await;
    assert_eq!(fixture.protected(&store).await, protected);
    let closed = store.parked_approval(APPROVAL).await.unwrap();
    assert_eq!(closed.result.as_deref(), Some(r#"{"error":"interrupted"}"#));
    assert_eq!(closed.recovery_evidence.as_deref(), Some(EVIDENCE));
    assert_eq!(store.events(0, 1000).await.unwrap().len(), events + 1);
    fixture.privacy_and_order(&store, EVIDENCE).await;
}

#[tokio::test]
async fn fixture_reopen_retries_only_typed_lock_contention_without_blocking_executor() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    let store = open(&db).await;
    let agent = root(&store, "one").await;
    let mut reopening = tokio::spawn(async move { open(&db).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut reopening)
            .await
            .is_err()
    );
    drop(store);
    let reopened = tokio::time::timeout(WAIT, reopening)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reopened.snapshot(&agent).await.unwrap().agent.id, agent);
}
