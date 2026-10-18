#![cfg(target_os = "linux")]
//! Real, isolated owner commands; no credentials, provider transport or user workspace.
use async_trait::async_trait;
use demi_core::{
    AgentState, ApprovalDecision, Command, EffectKind, InvocationState, ParkedApproval,
    ProposedToolCall, Provider, ProviderFailure, ProviderProgress, ProviderRequest,
    ProviderResponse, ProviderSelection, ProviderUsage, Runtime, RuntimeConfig, Store, TurnOutcome,
    TurnResult, Work,
};
use demi_workspace::{
    process::{self, ProcessPolicyV1},
    registration,
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command as OsCommand, Output, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};
#[allow(dead_code)]
#[path = "support/owner_cli.rs"]
mod owner_cli;
use owner_cli::{KillOnDrop, Running, drain, open, run, success, wait_unlocked};
const CONSENT: &[u8] =
    b"ack-ambient-authority\nack-unrestricted-network\nack-provider-output\napprove\n";
const UNAVAILABLE: &str =
    "Error: process dispatch unavailable; inspect persisted effect before any new submission\n";
const UNKNOWN: &str =
    "Error: process outcome unknown; inspect persisted effect; never automatically retry\n";
const NONZERO: &str = "Error: process observed non-success termination; exact result paired; no automatic retry or follow-up\n";
const WAIT: Duration = Duration::from_secs(8);

struct Offline {
    response: ProviderResponse,
}
#[async_trait]
impl Provider for Offline {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "offline".into(),
            model: "process-product".into(),
        })
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("projection required")
    }
    async fn turn_request(
        &self,
        _: Work,
        _: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(self.response.text.clone()),
            response: Some(self.response.clone()),
        })
    }
}
struct Fixture {
    temp: tempfile::TempDir,
    db: PathBuf,
    root: PathBuf,
    executable: PathBuf,
    policy: ProcessPolicyV1,
    scope: String,
    agent: String,
    parked: ParkedApproval,
}
impl Fixture {
    async fn new(helper: &str, timeout_ms: u32) -> Self {
        let temp = tempfile::Builder::new()
            .prefix("demi-process-product-")
            .tempdir()
            .unwrap();
        let db = temp.path().join("state.sqlite");
        let root = temp.path().join("private-root-product-sentinel");
        fs::create_dir(&root).unwrap();
        let home = root.join("private-environment-product-sentinel");
        fs::create_dir(&home).unwrap();
        let executable = temp.path().join("process-helper");
        fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        let home = home.to_str().unwrap().to_owned();
        let policy = ProcessPolicyV1 {
            version: 1,
            executables: vec![executable.to_str().unwrap().into()],
            path: vec!["/usr/bin".into()],
            home: home.clone(),
            cargo_home: home.clone(),
            tmpdir: home,
            authority: "same-user-unconfined".into(),
            network: "ambient-unrestricted".into(),
            output: "provider-context".into(),
        };
        let store = Store::open(&db).await.unwrap();
        let scope = registration::register(&store, &root, vec![])
            .await
            .unwrap()
            .scope;
        let agent = store
            .execute(
                "root",
                Command::CreateRoot {
                    name: "process-product".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        registration::grant_process(&store, &agent, &scope)
            .await
            .unwrap();
        store
            .execute(
                "send",
                Command::Send {
                    target_id: agent.clone(),
                    source_id: None,
                    text: "request approval only".into(),
                },
            )
            .await
            .unwrap();
        let args = demi_core::process::ProcessArguments {
            executable: executable.to_str().unwrap().into(),
            argv: vec![
                "--exact".into(),
                helper.into(),
                "--ignored".into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
            ],
            timeout_ms,
        };
        let response = ProviderResponse {
            text: "offline exact process request".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![ProposedToolCall {
                id: "independent process call @73 🍰".into(),
                name: process::OPERATION.into(),
                arguments_json: serde_json::to_string(&args).unwrap(),
            }],
        };
        let runtime = Runtime::start_with_process_proposals(
            store.clone(),
            Arc::new(Offline { response }),
            RuntimeConfig::default(),
            None,
            None,
            Arc::new(
                process::NativeProcessProposalHost::new(&scope, policy.clone())
                    .unwrap()
                    .with_advertisement(),
            ),
        )
        .await
        .unwrap();
        until(&store, &agent, AgentState::WaitingApproval).await;
        runtime.shutdown().await.unwrap();
        let id = store
            .invocations(&agent, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.intent.class == demi_core::EffectClass::Unsafe)
            .unwrap()
            .intent
            .id;
        let parked = store.parked_approval(&id).await.unwrap();
        drop(store);
        wait_unlocked(&db);
        Self {
            temp,
            db,
            root,
            executable,
            policy,
            scope,
            agent,
            parked,
        }
    }
    fn cmd(&self, args: &[&str]) -> OsCommand {
        command(&self.db, args)
    }
    fn cli(&self, args: &[&str], input: &[u8]) -> Output {
        wait_unlocked(&self.db);
        run(self.cmd(args), input)
    }
    fn review(&self, input: &[u8]) -> Output {
        self.cli(
            &[
                "review-process",
                &self.parked.approval.request.invocation_id,
            ],
            input,
        )
    }
    fn dispatch(&self) -> Output {
        self.cli(
            &[
                "dispatch-process",
                &self.parked.approval.request.invocation_id,
                "--process-workspace",
                &self.scope,
                "--confirm",
            ],
            b"",
        )
    }
    async fn approve(&self) -> ParkedApproval {
        let text = success(self.review(CONSENT));
        assert!(
            text.contains(
                "Approved exact stored request and all three required terms; still parked"
            )
        );
        let store = open(&self.db).await;
        let row = store
            .parked_approval(&self.parked.approval.request.invocation_id)
            .await
            .unwrap();
        assert_eq!(row.approval.invocation_state, InvocationState::Intent);
        assert_eq!(row.approval.decision, Some(ApprovalDecision::Approved));
        assert!(row.result.is_none());
        drop(store);
        row
    }
}
fn command(db: &Path, args: &[&str]) -> OsCommand {
    let mut cmd = OsCommand::new(env!("CARGO_BIN_EXE_demi"));
    cmd.env_clear()
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LIB_BACKTRACE", "1")
        .arg("--db")
        .arg(db)
        .args(args);
    cmd
}
fn failure(output: Output, expected: &str) {
    assert!(!output.status.success());
    assert!(
        output.stdout.is_empty(),
        "dispatch/grant errors must not emit private material"
    );
    assert_eq!(output.stderr, expected.as_bytes());
    assert!(output.stderr.is_ascii());
}
async fn until(store: &Store, agent: &str, expected: AgentState) {
    tokio::time::timeout(WAIT, async {
        loop {
            if store.snapshot(agent).await.unwrap().agent.state == expected {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
async fn records(store: &Store, agent: &str) -> Value {
    json!({"snapshot": store.snapshot(agent).await.unwrap(), "invocations":store.invocations(agent,0,100).await.unwrap(), "events":store.events(0,1000).await.unwrap()})
}
async fn row(f: &Fixture) -> ParkedApproval {
    open(&f.db)
        .await
        .parked_approval(&f.parked.approval.request.invocation_id)
        .await
        .unwrap()
}

#[tokio::test]
async fn grants_inspection_epochs_independence_missing_root_and_no_inheritance() {
    let f = Fixture::new("process_helper_zero", 1000).await;
    let store = open(&f.db).await;
    let child = store
        .execute(
            "spawn",
            Command::Spawn {
                parent_id: f.agent.clone(),
                name: "child".into(),
                prompt: "offline".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let independent = (
        store.workspace_grant(&f.agent).await.unwrap(),
        store
            .effect_grant(&f.agent, EffectKind::Write)
            .await
            .unwrap(),
    );
    let events = store.events(0, 1000).await.unwrap();
    drop(store);
    let inspected: Value =
        serde_json::from_str(&success(f.cli(&["process-workspace-grant", &child], b""))).unwrap();
    assert_eq!(
        inspected,
        json!({"agent_id":child,"kind":"process","scope":null,"epoch":0})
    );
    let store = open(&f.db).await;
    assert_eq!(
        serde_json::to_value(store.events(0, 1000).await.unwrap()).unwrap(),
        serde_json::to_value(events).unwrap()
    );
    drop(store);
    let old: Value =
        serde_json::from_str(&success(f.cli(&["process-workspace-grant", &f.agent], b""))).unwrap();
    success(f.cli(
        &["grant-process-workspace", &f.agent, &f.scope, "--confirm"],
        b"",
    ));
    let next: Value =
        serde_json::from_str(&success(f.cli(&["process-workspace-grant", &f.agent], b""))).unwrap();
    assert_eq!(
        next["epoch"].as_u64().unwrap(),
        old["epoch"].as_u64().unwrap() + 1
    );
    fs::rename(&f.root, f.temp.path().join("moved")).unwrap();
    success(f.cli(&["process-workspace-grant", &f.agent], b""));
    for _ in 0..2 {
        success(f.cli(&["revoke-process-workspace", &f.agent, "--confirm"], b""));
    }
    let store = open(&f.db).await;
    assert_eq!(
        store.workspace_grant(&f.agent).await.unwrap(),
        independent.0
    );
    assert_eq!(
        store
            .effect_grant(&f.agent, EffectKind::Write)
            .await
            .unwrap(),
        independent.1
    );
    let grant = store
        .effect_grant(&f.agent, EffectKind::Process)
        .await
        .unwrap();
    assert!(grant.scope.is_none());
    assert_eq!(grant.epoch, next["epoch"].as_i64().unwrap() + 2);
    assert_eq!(
        store
            .effect_grant(&child, EffectKind::Process)
            .await
            .unwrap()
            .epoch,
        0
    );
}

#[tokio::test]
async fn grant_database_operation_and_post_commit_output_errors_never_echo_private_input() {
    let f = Fixture::new("process_helper_zero", 1000).await;
    let store = open(&f.db).await;
    failure(
        run(f.cmd(&["process-workspace-grant", &f.agent]), b""),
        "Error: process command database unavailable\n",
    );
    let before = store
        .effect_grant(&f.agent, EffectKind::Process)
        .await
        .unwrap();
    drop(store);
    failure(
        f.cli(
            &["process-workspace-grant", "private-unknown-agent\x1b[31m"],
            b"",
        ),
        "Error: process workspace grant unavailable\n",
    );
    wait_unlocked(&f.db);
    let output = Running::spawn_with_stdout(
        f.cmd(&["grant-process-workspace", &f.agent, &f.scope, "--confirm"]),
        b"",
        File::options()
            .write(true)
            .open("/dev/full")
            .unwrap()
            .into(),
    )
    .finish();
    failure(
        output,
        "Error: process workspace grant output unavailable; inspect persisted grant before retrying\n",
    );
    let store = open(&f.db).await;
    assert_eq!(
        store
            .effect_grant(&f.agent, EffectKind::Process)
            .await
            .unwrap()
            .epoch,
        before.epoch + 1
    );
    drop(store);
    wait_unlocked(&f.db);
    let output = Running::spawn_with_stdout(
        f.cmd(&["process-workspace-grant", &f.agent]),
        b"",
        File::options()
            .write(true)
            .open("/dev/full")
            .unwrap()
            .into(),
    )
    .finish();
    failure(
        output,
        "Error: process workspace grant output unavailable; inspect persisted grant before retrying\n",
    );
}

#[tokio::test]
async fn private_review_requires_all_acknowledgments_and_remains_inert() {
    let f = Fixture::new("process_helper_zero", 1000).await;
    let store = open(&f.db).await;
    let before = records(&store, &f.agent).await;
    drop(store);
    for input in [
        &b""[..],
        b"approve\n",
        b"ack-ambient-authority\n",
        b"ack-ambient-authority\nack-unrestricted-network\nack-provider-output\napprove",
        b"ack-ambient-authority\nack-unrestricted-network\nack-provider-output\napprove\r\n",
        b"ack-ambient-authority\nack-unrestricted-network\nack-provider-output\n approve\n",
    ] {
        let output = f.review(input);
        assert!(output.stdout.is_ascii());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(process::AUTHORITY_WARNING));
        for value in [
            &f.policy.home,
            &f.policy.cargo_home,
            &f.policy.tmpdir,
            f.executable.to_str().unwrap(),
        ] {
            assert!(text.contains(value));
        }
        assert!(text.contains("required_acknowledgments"));
        assert!(text.contains("process-limits-v1"));
        let store = open(&f.db).await;
        assert_eq!(records(&store, &f.agent).await, before);
        drop(store);
    }
    for prefix in [
        "",
        "ack-ambient-authority\n",
        "ack-ambient-authority\nack-unrestricted-network\n",
        "ack-ambient-authority\nack-unrestricted-network\nack-provider-output\n",
    ] {
        success(f.review(format!("{prefix}abort\n").as_bytes()));
        assert_eq!(row(&f).await, f.parked);
    }
    let approved = f.approve().await;
    success(f.review(CONSENT));
    assert_eq!(row(&f).await, approved);
    assert!(!f.root.join("executed").exists());
}

#[tokio::test]
async fn review_escapes_full_hostile_model_argv_without_terminal_controls() {
    let f = Fixture::new("process_helper_zero\n\x1b[31m\u{202e}\"\\", 1000).await;
    let output = f.review(b"abort\n");
    let text = success(output);
    assert!(text.is_ascii());
    assert!(!text.contains('\x1b'));
    assert!(text.contains("\\\\n"));
    assert!(text.contains("\\\\u001b"));
    assert!(text.contains("\\u{202e}"));
    assert_eq!(row(&f).await, f.parked);
}

#[tokio::test]
async fn stale_review_denial_pairs_before_deferred_mail_but_cannot_approve() {
    for change in ["executable", "root", "grant"] {
        let f = Fixture::new("process_helper_zero", 1000).await;
        let store = open(&f.db).await;
        store
            .execute(
                "defer",
                Command::Send {
                    target_id: f.agent.clone(),
                    source_id: None,
                    text: "deferred process owner input".into(),
                },
            )
            .await
            .unwrap();
        drop(store);
        match change {
            "executable" => {
                fs::write(&f.executable, b"changed private executable").unwrap();
            }
            "root" => {
                fs::rename(&f.root, f.temp.path().join("moved")).unwrap();
            }
            _ => {
                success(f.cli(&["revoke-process-workspace", &f.agent, "--confirm"], b""));
            }
        }
        let output = f.review(CONSENT);
        assert!(!output.status.success());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("STALE OR UNAVAILABLE")
                || change == "grant"
        );
        assert!(row(&f).await.approval.decision.is_none());
        let output = f.review(b"deny\n");
        if change == "grant" {
            assert!(!output.status.success());
        } else {
            success(output);
            let store = open(&f.db).await;
            let snap = store.snapshot(&f.agent).await.unwrap();
            let result = snap
                .messages
                .iter()
                .position(|m| m.role == "tool_result")
                .unwrap();
            let deferred = snap
                .messages
                .iter()
                .position(|m| m.content == "deferred process owner input")
                .unwrap();
            assert!(result < deferred);
            assert_eq!(snap.agent.state, AgentState::Ready);
        }
    }
}

#[tokio::test]
async fn unapproved_wrong_ids_scopes_stale_intent_and_started_unknown_never_dispatch() {
    let f = Fixture::new("process_helper_zero", 1000).await;
    for id in [
        &f.parked.provider_invocation_id,
        &f.parked.call_id,
        "missing-private-id",
    ] {
        failure(
            f.cli(
                &[
                    "dispatch-process",
                    id,
                    "--process-workspace",
                    &f.scope,
                    "--confirm",
                ],
                b"",
            ),
            UNAVAILABLE,
        );
    }
    failure(f.dispatch(), UNAVAILABLE);
    f.approve().await;
    let store = open(&f.db).await;
    let other = registration::register(&store, &f.root, vec![])
        .await
        .unwrap()
        .scope;
    let before = records(&store, &f.agent).await;
    drop(store);
    failure(
        f.cli(
            &[
                "dispatch-process",
                &f.parked.approval.request.invocation_id,
                "--process-workspace",
                &other,
                "--confirm",
            ],
            b"",
        ),
        UNAVAILABLE,
    );
    let store = open(&f.db).await;
    assert_eq!(records(&store, &f.agent).await, before);
    let receipt = store
        .start_parked_effect(&f.parked.approval.request)
        .await
        .unwrap()
        .unwrap();
    drop(receipt);
    let started = records(&store, &f.agent).await;
    drop(store);
    failure(f.dispatch(), UNKNOWN);
    let store = open(&f.db).await;
    assert_eq!(records(&store, &f.agent).await, started);
    store.recover().await.unwrap();
    let recovered = records(&store, &f.agent).await;
    drop(store);
    failure(f.dispatch(), UNKNOWN);
    let store = open(&f.db).await;
    assert_eq!(records(&store, &f.agent).await, recovered);
    drop(store);
    let stale = Fixture::new("process_helper_zero", 1000).await;
    stale.approve().await;
    fs::write(&stale.executable, b"private changed executable").unwrap();
    let store = open(&stale.db).await;
    let before = records(&store, &stale.agent).await;
    drop(store);
    failure(stale.dispatch(), UNAVAILABLE);
    let store = open(&stale.db).await;
    assert_eq!(records(&store, &stale.agent).await, before);
}

#[tokio::test]
async fn real_cli_zero_nonzero_timeout_and_output_limit_are_exact_paired_observations() {
    for (helper, timeout, termination, zero) in [
        ("process_helper_zero", 2000, "exited", true),
        ("process_helper_nonzero", 2000, "exited", false),
        ("process_helper_wait", 100, "timed_out", false),
        ("process_helper_overflow", 2000, "output_limit", false),
        ("process_helper_signal", 2000, "signaled", false),
    ] {
        let f = Fixture::new(helper, timeout).await;
        f.approve().await;
        let output = f.dispatch();
        if zero {
            assert_eq!(
                success(output),
                "Process exited zero; exact result paired; follow-up requires a separate provider start.\n"
            );
        } else {
            failure(output, NONZERO);
        }
        let store = open(&f.db).await;
        let row = store
            .parked_approval(&f.parked.approval.request.invocation_id)
            .await
            .unwrap();
        assert_eq!(row.approval.invocation_state, InvocationState::Succeeded);
        let result = row.result.as_deref().unwrap();
        assert!(demi_core::process::valid_result(result));
        let value: Value = serde_json::from_str(result).unwrap();
        assert_eq!(value["data"]["termination"]["kind"], termination);
        let snap = store.snapshot(&f.agent).await.unwrap();
        assert_eq!(snap.agent.state, AgentState::Ready);
        let pair = snap
            .messages
            .windows(2)
            .find(|p| p[0].role == "assistant_calls" && p[1].role == "tool_result")
            .unwrap();
        let call: ProviderResponse = serde_json::from_str(&pair[0].content).unwrap();
        let paired: demi_core::ToolResult = serde_json::from_str(&pair[1].content).unwrap();
        assert_eq!(call.tool_calls[0].id, row.call_id);
        assert_eq!(paired.call_id, row.call_id);
        assert_eq!(paired.text, result);
        let before = records(&store, &f.agent).await;
        drop(store);
        // Obsolete root/executable are deliberately unavailable on completed resubmit.
        fs::rename(&f.root, f.temp.path().join("obsolete-root")).unwrap();
        fs::remove_file(&f.executable).unwrap();
        let output = f.dispatch();
        if zero {
            assert_eq!(
                success(output),
                "Process already completed; no effect repeated.\n"
            );
        } else {
            failure(output, NONZERO);
        }
        let store = open(&f.db).await;
        assert_eq!(records(&store, &f.agent).await, before);
    }
}

#[tokio::test]
async fn capacity_requires_new_explicit_submission_and_output_failure_after_commit_is_not_replay() {
    let f = Fixture::new("process_helper_zero", 2000).await;
    f.approve().await;
    let store = open(&f.db).await;
    let held = store
        .execute(
            "held",
            Command::CreateRoot {
                name: "held".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "held-send",
            Command::Send {
                target_id: held.clone(),
                source_id: None,
                text: "hold".into(),
            },
        )
        .await
        .unwrap();
    store.claim(&held).await.unwrap().unwrap();
    let held_before = records(&store, &held).await;
    let before = row_from(&store, &f).await;
    drop(store);
    failure(
        f.dispatch(),
        "Error: process dispatch not admitted; no automatic replay; submit explicitly only after inspecting capacity\n",
    );
    let store = open(&f.db).await;
    assert_eq!(records(&store, &held).await, held_before);
    assert_eq!(row_from(&store, &f).await, before);
    store
        .execute("cancel-held", Command::Cancel { target_id: held })
        .await
        .unwrap();
    drop(store);
    wait_unlocked(&f.db);
    let output = Running::spawn_with_stdout(
        f.cmd(&[
            "dispatch-process",
            &f.parked.approval.request.invocation_id,
            "--process-workspace",
            &f.scope,
            "--confirm",
        ]),
        b"",
        File::options()
            .write(true)
            .open("/dev/full")
            .unwrap()
            .into(),
    )
    .finish();
    failure(
        output,
        "Error: process dispatch output unavailable; inspect persisted effect; never automatically retry\n",
    );
    assert_eq!(
        row(&f).await.approval.invocation_state,
        InvocationState::Succeeded
    );
    assert_eq!(
        success(f.dispatch()),
        "Process already completed; no effect repeated.\n"
    );
}
async fn row_from(store: &Store, f: &Fixture) -> ParkedApproval {
    store
        .parked_approval(&f.parked.approval.request.invocation_id)
        .await
        .unwrap()
}

#[tokio::test]
async fn sigterm_real_cli_joins_cooperating_child_cleanup_before_returning_unknown() {
    let f = Fixture::new("process_helper_child_wait", 5000).await;
    f.approve().await;
    wait_unlocked(&f.db);
    let running = Running::spawn(
        f.cmd(&[
            "dispatch-process",
            &f.parked.approval.request.invocation_id,
            "--process-workspace",
            &f.scope,
            "--confirm",
        ]),
        b"",
    );
    // On a failed assertion the test parent still owns this live fixture and
    // terminates its known group before the CLI child guard is reaped.
    let _cleanup = FixtureGroup {
        root: f.root.clone(),
        executable: f.executable.clone(),
    };
    let marker = f.root.join("child-started");
    let deadline = Instant::now() + WAIT;
    while !marker.exists() {
        assert!(Instant::now() < deadline, "child marker deadline");
        thread::sleep(Duration::from_millis(2));
    }
    assert!(
        OsCommand::new("/usr/bin/kill")
            .arg("-TERM")
            .arg(running.id().to_string())
            .status()
            .unwrap()
            .success()
    );
    failure(running.finish(), UNKNOWN);
    assert!(
        f.root.join("child-cleaned").exists(),
        "joined shutdown waited for cooperating child TERM cleanup"
    );
    let pid = fs::read_to_string(f.root.join("parent-pid")).unwrap();
    assert!(
        !Path::new("/proc").join(pid).exists(),
        "direct helper must be reaped before owner CLI exits"
    );
    let row = row(&f).await;
    assert_eq!(row.approval.invocation_state, InvocationState::Unknown);
    assert!(row.result.is_none());
}

struct FixtureGroup {
    root: PathBuf,
    executable: PathBuf,
}
impl Drop for FixtureGroup {
    fn drop(&mut self) {
        if let Ok(pid) = fs::read_to_string(self.root.join("parent-pid")) {
            let proc = Path::new("/proc").join(pid.trim());
            if fs::read_link(proc.join("exe")).ok().as_ref() == Some(&self.executable) {
                let _ = OsCommand::new("/usr/bin/kill")
                    .args(["-KILL", "--", &format!("-{}", pid.trim())])
                    .status();
            }
        }
    }
}

struct Capture {
    requests: Arc<std::sync::Mutex<Vec<ProviderRequest>>>,
}
#[async_trait]
impl Provider for Capture {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "offline".into(),
            model: "explicit-followup".into(),
        })
    }
    async fn turn(&self, _: Work) -> anyhow::Result<TurnOutcome> {
        anyhow::bail!("projection required")
    }
    async fn turn_request(
        &self,
        _: Work,
        request: Option<ProviderRequest>,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> Result<TurnResult, ProviderFailure> {
        self.requests.lock().unwrap().push(request.unwrap());
        let response = ProviderResponse {
            text: "separate offline followup".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![],
        };
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(response.text.clone()),
            response: Some(response),
        })
    }
}
async fn untouched(store: &Store, agent: &str) -> Value {
    json!({"snapshot":store.snapshot(agent).await.unwrap(), "invocations":store.invocations(agent,0,100).await.unwrap(),
        "events":store.events(0,1000).await.unwrap().into_iter().filter(|e| e.agent_id == agent).collect::<Vec<_>>()})
}
#[tokio::test]
async fn provider_free_dispatch_preserves_unrelated_ready_running_and_separate_followup_exact_pair_before_mail()
 {
    let f = Fixture::new("process_helper_zero", 2000).await;
    let store = open(&f.db).await;
    store
        .execute(
            "deferred-owner",
            Command::Steer {
                target_id: f.agent.clone(),
                text: "deferred process owner notice".into(),
            },
        )
        .await
        .unwrap();
    let child = store
        .execute(
            "deferred-child",
            Command::Spawn {
                parent_id: f.agent.clone(),
                name: "deferred-child".into(),
                prompt: "offline".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let work = store.claim(&child).await.unwrap().unwrap();
    assert!(
        store
            .finish(&work, "deferred process child notice", false)
            .await
            .unwrap()
    );
    let unrelated = store
        .execute(
            "unrelated",
            Command::CreateRoot {
                name: "unrelated ready root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "unrelated-send",
            Command::Send {
                target_id: unrelated.clone(),
                source_id: None,
                text: "unrelated ready work".into(),
            },
        )
        .await
        .unwrap();
    let running = store
        .execute(
            "unrelated-child",
            Command::Spawn {
                parent_id: unrelated.clone(),
                name: "unrelated running child".into(),
                prompt: "unrelated running work".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    let (work, _authority) = store.claim_authorized(&running).await.unwrap().unwrap();
    let unrelated_provider = "unrelated arbitrary Started provider invocation";
    store
        .prepare_provider_invocation(
            demi_core::InvocationIntent {
                id: unrelated_provider.into(),
                run_id: work.run_id,
                agent_id: running.clone(),
                generation: work.generation,
                class: demi_core::EffectClass::ProviderBillable,
                version: "v1".into(),
                target: "offline".into(),
                scope: "provider".into(),
                policy: "fixture".into(),
                operation_fingerprint: unrelated_provider.into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "offline".into(),
                model: "unrelated".into(),
            }),
        )
        .await
        .unwrap();
    store.start_invocation(unrelated_provider).await.unwrap();
    let ready_before = untouched(&store, &unrelated).await;
    let running_before = untouched(&store, &running).await;
    drop(_authority);
    drop(store);
    f.approve().await;
    success(f.dispatch());
    let store = open(&f.db).await;
    assert_eq!(untouched(&store, &unrelated).await, ready_before);
    assert_eq!(untouched(&store, &running).await, running_before);
    let row = row_from(&store, &f).await;
    let snap = store.snapshot(&f.agent).await.unwrap();
    assert_eq!(snap.agent.state, AgentState::Ready);
    let index = snap
        .messages
        .iter()
        .position(|m| m.role == "tool_result")
        .unwrap();
    let owner = snap
        .messages
        .iter()
        .position(|m| m.content.contains("deferred process owner notice"))
        .unwrap();
    let child = snap
        .messages
        .iter()
        .position(|m| m.content.contains("deferred process child notice"))
        .unwrap();
    assert!(index < owner && owner < child);
    assert!(
        store
            .search(&f.agent, "authorized-output-process-product", 20)
            .await
            .unwrap()
            .iter()
            .any(|h| h.content.contains("authorized-output-process-product"))
    );
    assert!(
        store
            .search(&f.agent, "private-environment-product-sentinel", 20)
            .await
            .unwrap()
            .is_empty()
    );
    let events = serde_json::to_string(&store.events(0, 1000).await.unwrap()).unwrap();
    assert!(!events.contains(&f.policy.home));
    assert!(!events.contains("required_acknowledgments"));
    // Only this subsequent explicit provider startup may recover/schedule anything.
    store
        .execute(
            "cancel-unrelated",
            Command::Cancel {
                target_id: unrelated,
            },
        )
        .await
        .unwrap();
    let requests = Arc::new(std::sync::Mutex::new(vec![]));
    let rt = Runtime::start(
        store.clone(),
        Arc::new(Capture {
            requests: requests.clone(),
        }),
        RuntimeConfig::default(),
    )
    .await
    .unwrap();
    until(&store, &f.agent, AgentState::Idle).await;
    rt.shutdown().await.unwrap();
    let requests = requests.lock().unwrap();
    let request = requests.iter().find(|r| r.agent_id == f.agent).unwrap();
    assert!(!request.tools.iter().any(|t| t.name == "run_process"));
    let index = request
        .context
        .iter()
        .position(|m| m.role == demi_core::ContextRole::ToolResult)
        .unwrap();
    assert_eq!(
        request.context[index - 1].role,
        demi_core::ContextRole::AssistantCalls
    );
    let pair: demi_core::ToolResult = serde_json::from_str(&request.context[index].text).unwrap();
    assert_eq!(pair.call_id, row.call_id);
    assert_eq!(Some(pair.text.as_str()), row.result.as_deref());
    let owner = request
        .context
        .iter()
        .position(|m| m.text.contains("deferred process owner notice"))
        .unwrap();
    let child = request
        .context
        .iter()
        .position(|m| m.text.contains("deferred process child notice"))
        .unwrap();
    assert!(index < owner && owner < child);
    assert!(
        !serde_json::to_string(request)
            .unwrap()
            .contains(&f.policy.home)
    );
}

struct ReviewSession {
    running: Running,
    stdin: std::process::ChildStdin,
    lines: mpsc::Receiver<Vec<u8>>,
}
impl ReviewSession {
    fn start(f: &Fixture) -> Self {
        wait_unlocked(&f.db);
        let mut child = KillOnDrop(
            f.cmd(&["review-process", &f.parked.approval.request.invocation_id])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stdin = child.0.stdin.take().unwrap();
        let pipe = child.0.stdout.take().unwrap();
        let stderr = drain(child.0.stderr.take().unwrap());
        let (send, lines) = mpsc::channel();
        let stdout = thread::spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut all = Vec::new();
            loop {
                let mut line = Vec::new();
                if reader.read_until(b'\n', &mut line).unwrap() == 0 {
                    break;
                }
                all.extend_from_slice(&line);
                assert!(all.len() <= 128 * 1024);
                let _ = send.send(line);
            }
            all
        });
        Self {
            running: Running::from_parts(child, stdout, stderr),
            stdin,
            lines,
        }
    }
    fn prompt(&self) -> String {
        let mut all = String::new();
        loop {
            let line = self.lines.recv_timeout(WAIT).unwrap();
            let line = String::from_utf8(line).unwrap();
            all.push_str(&line);
            if line.starts_with("Enter ack-ambient-authority") {
                return all;
            }
        }
    }
    fn finish(mut self, input: &[u8]) -> Output {
        self.stdin.write_all(input).unwrap();
        drop(self.stdin);
        self.running.finish()
    }
}

#[tokio::test]
async fn private_prompt_holds_store_but_post_input_revalidation_rejects_changed_executable() {
    let f = Fixture::new("process_helper_zero", 1000).await;
    let review = ReviewSession::start(&f);
    let text = review.prompt();
    assert!(text.contains("Fresh validation: original mapping"));
    let error = Store::open(&f.db).await.err().unwrap();
    assert!(matches!(
        error.downcast_ref::<std::fs::TryLockError>(),
        Some(std::fs::TryLockError::WouldBlock)
    ));
    fs::write(
        &f.executable,
        b"changed while waiting for exact owner input",
    )
    .unwrap();
    let output = review.finish(CONSENT);
    assert!(!output.status.success());
    assert_eq!(
        output.stderr,
        b"Error: process approval rejected: fresh validation failed; no decision recorded\n"
    );
    assert_eq!(row(&f).await, f.parked);
}

#[tokio::test]
async fn malformed_typed_request_fails_before_prompt_and_mismapping_can_only_be_denied() {
    for malformed in [true, false] {
        let mut f = Fixture::new("process_helper_zero", 1000).await;
        let store = open(&f.db).await;
        let agent = store
            .execute(
                "raw-root",
                Command::CreateRoot {
                    name: "raw trusted fixture".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        store
            .execute(
                "raw-send",
                Command::Send {
                    target_id: agent.clone(),
                    source_id: None,
                    text: "raw fixture".into(),
                },
            )
            .await
            .unwrap();
        store
            .set_effect_grant(&agent, EffectKind::Process, Some(&f.scope))
            .await
            .unwrap();
        let (work, authority) = store.claim_authorized(&agent).await.unwrap().unwrap();
        let id = "independent raw provider invocation";
        store
            .prepare_provider_invocation(
                demi_core::InvocationIntent {
                    id: id.into(),
                    run_id: work.run_id,
                    agent_id: agent.clone(),
                    generation: work.generation,
                    class: demi_core::EffectClass::ProviderBillable,
                    version: "v1".into(),
                    target: "offline".into(),
                    scope: "provider".into(),
                    policy: "fixture".into(),
                    operation_fingerprint: id.into(),
                    recipient_key: None,
                    retry_of: None,
                },
                Some(ProviderSelection {
                    provider: "offline".into(),
                    model: "raw".into(),
                }),
            )
            .await
            .unwrap();
        store.start_invocation(id).await.unwrap();
        let mut request = f.parked.approval.request.clone();
        request.invocation_id = "independent raw process approval".into();
        if malformed {
            request.parameters = b"{private malformed process payload}".to_vec();
        }
        let response = ProviderResponse {
            text: "raw".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![ProposedToolCall {
                id: "independent raw process call".into(),
                name: "run_process".into(),
                arguments_json: json!({"executable": f.executable, "argv": [], "timeout_ms": 23})
                    .to_string(),
            }],
        };
        f.parked = store
            .park_approval_proposal(&authority, id, response, request)
            .await
            .unwrap();
        f.agent = agent;
        drop(authority);
        drop(store);
        if malformed {
            failure(
                f.review(CONSENT),
                "Error: process review unavailable; no decision recorded\n",
            );
        } else {
            let output = f.review(CONSENT);
            assert!(!output.status.success());
            assert!(
                String::from_utf8(output.stdout)
                    .unwrap()
                    .contains("STALE OR UNAVAILABLE")
            );
            success(f.review(b"deny\n"));
            assert_eq!(
                row(&f).await.approval.decision,
                Some(ApprovalDecision::Denied)
            );
        }
    }
}

// Ignored, copied-ELF-only helper entry points: ordinary discovery cannot execute effects.
fn helper_root() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    assert_eq!(exe.file_name().unwrap(), "process-helper");
    let root = exe.parent().unwrap().join("private-root-product-sentinel");
    assert_eq!(std::env::current_dir().unwrap(), root);
    root
}
#[test]
#[ignore]
fn process_helper_zero() {
    let root = helper_root();
    fs::write(root.join("executed"), b"one").unwrap();
    println!("authorized-output-process-product");
}
#[test]
#[ignore]
fn process_helper_nonzero() {
    helper_root();
    println!("authorized-nonzero-process-product");
    std::process::exit(17);
}
#[test]
#[ignore]
fn process_helper_signal() {
    helper_root();
    assert!(
        OsCommand::new("/usr/bin/kill")
            .arg("-TERM")
            .arg(std::process::id().to_string())
            .status()
            .unwrap()
            .success()
    );
    panic!("signal did not terminate helper");
}
#[test]
#[ignore]
fn process_helper_wait() {
    helper_root();
    loop {
        thread::sleep(Duration::from_millis(20));
    }
}
#[test]
#[ignore]
fn process_helper_overflow() {
    helper_root();
    let mut out = std::io::stdout().lock();
    let bytes = [b'x'; 8192];
    loop {
        if out.write_all(&bytes).is_err() {
            break;
        }
    }
}
#[test]
#[ignore]
fn process_helper_child_wait() {
    let root = helper_root();
    fs::write(root.join("parent-pid"), std::process::id().to_string()).unwrap();
    let script = "trap 'printf cleaned > child-cleaned; exit 0' TERM; printf started > child-started; while :; do sleep 0.05; done";
    let mut child = OsCommand::new("/bin/sh")
        .args(["-c", script])
        .spawn()
        .unwrap();
    let _ = child.wait();
}
