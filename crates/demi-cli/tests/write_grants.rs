//! Real offline owner commands: no credentials, runtime, network, or user workspace.
use std::{
    ffi::OsStr,
    path::Path,
    process::{Command as ProcessCommand, Output},
    time::{Duration, Instant},
};

use demi_core::{Command, EffectKind, Store};
use serde_json::{Value, json};

const DB_ERROR: &str = "Error: write workspace grant database unavailable\n";
const OP_ERROR: &str = "Error: write workspace grant unavailable\n";
const PARSE_ERROR: &str = "invalid write workspace grant arguments; use --help\n";

fn command(db: &Path) -> ProcessCommand {
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_demi"));
    // Remove all inherited credentials without inspecting the user's environment.
    command.env_clear().arg("--db").arg(db);
    command
}
fn run(db: &Path, args: &[&str]) -> Output {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = command(db).args(args).output().unwrap();
        // ONLY retry a definite failure before any Store operation, never an effect mutation.
        if output.stdout.is_empty()
            && output.stderr == DB_ERROR.as_bytes()
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        return output;
    }
}
async fn open(db: &Path) -> Store {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match Store::open(db).await {
            Ok(s) => return s,
            Err(e) if e.to_string().contains("already open") && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(e) => panic!("fixture open: {e:#}"),
        }
    }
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
fn failure(output: Output, error: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(output.stderr, error.as_bytes());
    assert!(output.stderr.is_ascii());
}
fn inspect(db: &Path, agent: &str, scope: Option<&str>, epoch: i64) {
    let text = success(run(db, &["write-workspace-grant", agent]));
    assert_eq!(text.lines().count(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({
            "agent_id":agent,"kind":"write","scope":scope,"epoch":epoch
        })
    );
}
async fn root(store: &Store, name: &str) -> String {
    store
        .execute(name, Command::CreateRoot { name: name.into() })
        .await
        .unwrap()
        .agent_id
}

#[test]
fn write_grant_parser_help_and_confirmation_fail_before_database_open() {
    use std::os::unix::ffi::OsStrExt;
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("must-not-create/secret-db\x1b[31m");
    for name in [
        "write-workspace-grant",
        "grant-write-workspace",
        "revoke-write-workspace",
    ] {
        let help = command(&db).args([name, "--help"]).output().unwrap();
        assert!(success(help).contains(name));
        failure(command(&db).args([name]).output().unwrap(), PARSE_ERROR);
        failure(
            command(&db)
                .args([name, "id", "--private\x1b[31m"])
                .output()
                .unwrap(),
            PARSE_ERROR,
        );
        failure(
            command(&db)
                .arg(name)
                .arg(OsStr::from_bytes(b"\xff\x1b[31m"))
                .output()
                .unwrap(),
            PARSE_ERROR,
        );
    }
    failure(
        command(&db)
            .args(["grant-write-workspace", "id", "private-scope"])
            .output()
            .unwrap(),
        PARSE_ERROR,
    );
    failure(
        command(&db)
            .args(["revoke-write-workspace", "id"])
            .output()
            .unwrap(),
        PARSE_ERROR,
    );
    assert!(!db.parent().unwrap().exists());
    let help = success(
        command(&db)
            .args(["register-workspace", "--help"])
            .output()
            .unwrap(),
    );
    assert!(help.contains("inert") && help.contains("grants/enables nothing"));
    let version = success(
        command(&db)
            .args(["--version", "write-workspace-grant"])
            .output()
            .unwrap(),
    );
    assert!(version.starts_with("demi "));
}

#[tokio::test]
async fn opaque_inspection_revoke_and_database_errors_need_no_filesystem() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    let store = open(&db).await;
    let agent = root(&store, "root").await;
    // Opaque scopes need not be saved registrations. JSON must escape quotes/backslashes safely.
    let scope = "legacy opaque \"scope\" \\ 🌿";
    store
        .set_effect_grant(&agent, EffectKind::Write, Some(scope))
        .await
        .unwrap();
    failure(
        command(&db)
            .env("RUST_BACKTRACE", "1")
            .env("RUST_LIB_BACKTRACE", "1")
            .args(["write-workspace-grant", &agent])
            .output()
            .unwrap(),
        DB_ERROR,
    );
    failure(
        command(&db)
            .args(["revoke-write-workspace", &agent, "--confirm"])
            .output()
            .unwrap(),
        DB_ERROR,
    );
    failure(
        command(&db)
            .args(["grant-write-workspace", &agent, scope, "--confirm"])
            .output()
            .unwrap(),
        DB_ERROR,
    );
    assert_eq!(
        store
            .effect_grant(&agent, EffectKind::Write)
            .await
            .unwrap()
            .epoch,
        1
    );
    drop(store);
    inspect(&db, &agent, Some(scope), 1);
    assert!(
        success(run(&db, &["revoke-write-workspace", &agent, "--confirm"])).contains("revoked")
    );
    inspect(&db, &agent, None, 2);
    for args in [
        vec!["write-workspace-grant", "missing\x1b[31m"],
        vec!["revoke-write-workspace", "missing\x1b[31m", "--confirm"],
        vec!["grant-write-workspace", &agent, scope, "--confirm"],
    ] {
        failure(run(&db, &args), OP_ERROR);
    }
    inspect(&db, &agent, None, 2);
    failure(
        command(&db)
            .env("RUST_BACKTRACE", "1")
            .env("RUST_LIB_BACKTRACE", "1")
            .args(["write-workspace-grant", "private-unknown-agent"])
            .output()
            .unwrap(),
        OP_ERROR,
    );
    let bad_db = temp.path().join("private-db-root\x1b[31m");
    std::fs::create_dir(&bad_db).unwrap();
    failure(
        command(&bad_db)
            .args(["write-workspace-grant", &agent])
            .output()
            .unwrap(),
        DB_ERROR,
    );
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use demi_core::{
        AgentState, ApprovalDecision, EffectClass, InvocationIntent, InvocationState,
        ProposedToolCall, ProviderResponse, ProviderSelection, ProviderUsage, RunAuthority,
    };
    use demi_workspace::{file_edit::model, registration};
    use std::{fs, path::PathBuf};

    const BEFORE: &str = "ownerOnlyBeforeSentinel193\n\x1b[31m";
    const PROVIDER: &str = "independent provider @42";
    const CALL: &str = "independent model call @73";
    const APPROVAL: &str = "independent owner approval @94";
    struct Fixture {
        _temp: tempfile::TempDir,
        db: PathBuf,
        root: PathBuf,
        agent: String,
        scope: String,
    }
    impl Fixture {
        async fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let db = temp.path().join("db");
            let root_path = temp.path().join("privateRootSentinel\x1b[31m");
            fs::create_dir(&root_path).unwrap();
            fs::write(root_path.join("file"), BEFORE).unwrap();
            let store = open(&db).await;
            let scope = registration::register(&store, &root_path, vec![])
                .await
                .unwrap()
                .scope;
            let agent = root(&store, "root").await;
            drop(store);
            Self {
                _temp: temp,
                db,
                root: root_path,
                agent,
                scope,
            }
        }
        fn grant(&self) -> String {
            success(run(
                &self.db,
                &[
                    "grant-write-workspace",
                    &self.agent,
                    &self.scope,
                    "--confirm",
                ],
            ))
        }
        fn revoke(&self) -> String {
            success(run(
                &self.db,
                &["revoke-write-workspace", &self.agent, "--confirm"],
            ))
        }
    }
    async fn started(store: &Store, agent: &str, id: &str) -> RunAuthority {
        store
            .execute(
                &format!("send-{id}"),
                Command::Send {
                    target_id: agent.into(),
                    source_id: None,
                    text: "offline fixture".into(),
                },
            )
            .await
            .unwrap();
        let (work, authority) = store.claim_authorized(agent).await.unwrap().unwrap();
        store
            .prepare_provider_invocation(
                InvocationIntent {
                    id: id.into(),
                    run_id: work.run_id,
                    agent_id: agent.into(),
                    generation: work.generation,
                    class: EffectClass::ProviderBillable,
                    version: "v1".into(),
                    target: "offline".into(),
                    scope: "offline".into(),
                    policy: "explicit".into(),
                    operation_fingerprint: "fixture".into(),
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
        authority
    }
    fn response() -> ProviderResponse {
        ProviderResponse {
            text: "ordinary proposal".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![ProposedToolCall {
                id: CALL.into(),
                name: "replace_existing_file".into(),
                arguments_json: r#"{"path":"file","replacement":"ordinary model replacement"}"#
                    .into(),
            }],
        }
    }
    fn unchanged(f: &Fixture) {
        assert_eq!(fs::read(f.root.join("file")).unwrap(), BEFORE.as_bytes());
        assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn lifecycle_is_exact_independent_noninherited_and_never_recovers_or_schedules() {
        let f = Fixture::new().await;
        let store = open(&f.db).await;
        let mut children = Vec::new();
        for name in ["child", "sibling"] {
            children.push(
                store
                    .execute(
                        name,
                        Command::Spawn {
                            parent_id: f.agent.clone(),
                            name: name.into(),
                            prompt: "child prompt".into(),
                        },
                    )
                    .await
                    .unwrap()
                    .agent_id,
            );
        }
        let ready = root(&store, "ready").await;
        store
            .execute(
                "ready-send",
                Command::Send {
                    target_id: ready.clone(),
                    source_id: None,
                    text: "do not schedule".into(),
                },
            )
            .await
            .unwrap();
        let running = root(&store, "running").await;
        let authority = started(&store, &running, PROVIDER).await;
        registration::grant(&store, &f.agent, &f.scope)
            .await
            .unwrap();
        store
            .set_effect_grant(&f.agent, EffectKind::Process, Some("process-only"))
            .await
            .unwrap();
        let read = store.workspace_grant(&f.agent).await.unwrap();
        let process = store
            .effect_grant(&f.agent, EffectKind::Process)
            .await
            .unwrap();
        let snapshots = json!([
            store.snapshot(&f.agent).await.unwrap(),
            store.snapshot(&ready).await.unwrap(),
            store.snapshot(&running).await.unwrap(),
            store.invocations(&running, 0, 100).await.unwrap()
        ]);
        let events = serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap();
        let agents = serde_json::to_value(store.agents().await.unwrap()).unwrap();
        drop(authority);
        drop(store);
        // Wait for the SQLite worker's final checkpoint before taking the pre-inspection
        // image. A manufactured null/0 row would change the database even without events.
        let wal = f.db.with_file_name("db-wal");
        let deadline = Instant::now() + Duration::from_secs(5);
        while wal.exists() {
            assert!(Instant::now() < deadline, "SQLite worker did not close");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let bytes = fs::read(&f.db).unwrap();
        inspect(&f.db, &f.agent, None, 0);
        assert_eq!(
            fs::read(&f.db).unwrap(),
            bytes,
            "inspection does not manufacture a grant row"
        );
        let store = open(&f.db).await;
        assert_eq!(
            serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap(),
            events
        );
        drop(store);
        for (epoch, enabled) in [(1, true), (2, true), (3, false), (4, false), (5, true)] {
            let message = if enabled { f.grant() } else { f.revoke() };
            assert!(!message.contains(&f.agent) && !message.contains(&f.scope));
            inspect(&f.db, &f.agent, enabled.then_some(f.scope.as_str()), epoch);
            for child in &children {
                inspect(&f.db, child, None, 0);
            }
        }
        f.revoke();
        success(run(
            &f.db,
            &["grant-write-workspace", &children[0], &f.scope, "--confirm"],
        ));
        inspect(&f.db, &f.agent, None, 6);
        inspect(&f.db, &children[0], Some(&f.scope), 1);
        inspect(&f.db, &children[1], None, 0);
        let store = open(&f.db).await;
        assert_eq!(store.workspace_grant(&f.agent).await.unwrap(), read);
        assert_eq!(
            store
                .effect_grant(&f.agent, EffectKind::Process)
                .await
                .unwrap(),
            process
        );
        assert_eq!(
            json!([
                store.snapshot(&f.agent).await.unwrap(),
                store.snapshot(&ready).await.unwrap(),
                store.snapshot(&running).await.unwrap(),
                store.invocations(&running, 0, 100).await.unwrap()
            ]),
            snapshots
        );
        assert_eq!(
            serde_json::to_value(store.agents().await.unwrap()).unwrap(),
            agents
        );
        assert_eq!(store.agents().await.unwrap().len(), 5);
        unchanged(&f);
    }

    #[tokio::test]
    async fn output_failure_is_safe_but_does_not_undo_or_retry_the_mutation() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};
        let f = Fixture::new().await;
        inspect(&f.db, &f.agent, None, 0); // join the opener before this non-retried mutation
        let (reader, writer) = UnixStream::pair().unwrap();
        drop(reader); // Guaranteed broken output sink, without workspace or network effects.
        let output = command(&f.db)
            .args(["grant-write-workspace", &f.agent, &f.scope, "--confirm"])
            .stdout(OwnedFd::from(writer))
            .output()
            .unwrap();
        failure(
            output,
            "Error: write workspace grant output unavailable; inspect persisted grant before retrying\n",
        );
        inspect(&f.db, &f.agent, Some(&f.scope), 1);
        unchanged(&f);
    }

    #[tokio::test]
    async fn subprocess_mutations_fence_started_approvals_without_recovering_or_replaying() {
        for regrant in [false, true] {
            let f = Fixture::new().await;
            f.grant();
            let store = open(&f.db).await;
            let authority = started(&store, &f.agent, PROVIDER).await;
            let parked =
                model::park_proposal(&store, &authority, PROVIDER, response(), &f.scope, APPROVAL)
                    .await
                    .unwrap();
            store
                .approve_parked_approval(&parked.approval.request)
                .await
                .unwrap();
            let receipt = store
                .start_parked_effect(&parked.approval.request)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                store.snapshot(&f.agent).await.unwrap().agent.state,
                AgentState::Running
            );
            drop(receipt); // Persisted start only; do not install a host or perform any write.
            drop(authority);
            drop(store);
            if regrant {
                f.grant();
            } else {
                f.revoke();
            }
            let store = open(&f.db).await;
            assert_eq!(
                store.snapshot(&f.agent).await.unwrap().agent.state,
                AgentState::NeedsAttention
            );
            let fenced = store.parked_approval(APPROVAL).await.unwrap();
            assert_eq!(fenced.approval.invocation_state, InvocationState::Unknown);
            assert!(fenced.result.is_none());
            assert!(!matches!(
                store.start_parked_effect(&parked.approval.request).await,
                Ok(Some(_))
            ));
            unchanged(&f);
        }
    }

    #[tokio::test]
    async fn malformed_unknown_and_unavailable_registrations_leave_epoch_and_events_unchanged() {
        let f = Fixture::new().await;
        f.grant();
        let store = open(&f.db).await;
        let reg = store.registered_workspace(&f.scope).await.unwrap();
        let mut bad = Vec::new();
        for descriptor in [
            "{".into(),
            {
                let mut value: Value = serde_json::from_str(&reg.descriptor).unwrap();
                value["version"] = json!(999);
                value.to_string()
            },
            {
                let mut value: Value = serde_json::from_str(&reg.descriptor).unwrap();
                value["ignored"] = json!(["../private-policy"]);
                value.to_string()
            },
        ] {
            bad.push(
                store
                    .register_workspace(&reg.root, &descriptor)
                    .await
                    .unwrap()
                    .scope,
            );
        }
        assert!(
            store
                .register_workspace("relative-private-root", &reg.descriptor)
                .await
                .is_err()
        );
        let events = serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap();
        drop(store);
        for scope in [
            "",
            "unknown-private-scope",
            "private\x1b[31m",
            &"q".repeat(129),
        ] {
            failure(
                run(
                    &f.db,
                    &["grant-write-workspace", &f.agent, scope, "--confirm"],
                ),
                OP_ERROR,
            );
        }
        for scope in bad {
            failure(
                run(
                    &f.db,
                    &["grant-write-workspace", &f.agent, &scope, "--confirm"],
                ),
                OP_ERROR,
            );
        }
        for agent in [
            "",
            "unknown-private-agent",
            "private\n\x1b[31m",
            &"q".repeat(129),
        ] {
            failure(run(&f.db, &["write-workspace-grant", agent]), OP_ERROR);
            failure(
                run(
                    &f.db,
                    &["grant-write-workspace", agent, &f.scope, "--confirm"],
                ),
                OP_ERROR,
            );
            failure(
                run(&f.db, &["revoke-write-workspace", agent, "--confirm"]),
                OP_ERROR,
            );
        }
        let moved = f.root.with_extension("moved");
        fs::rename(&f.root, &moved).unwrap();
        failure(
            run(
                &f.db,
                &["grant-write-workspace", &f.agent, &f.scope, "--confirm"],
            ),
            OP_ERROR,
        );
        inspect(&f.db, &f.agent, Some(&f.scope), 1);
        fs::create_dir(&f.root).unwrap();
        failure(
            run(
                &f.db,
                &["grant-write-workspace", &f.agent, &f.scope, "--confirm"],
            ),
            OP_ERROR,
        );
        fs::remove_dir(&f.root).unwrap();
        std::os::unix::fs::symlink(&moved, &f.root).unwrap();
        failure(
            run(
                &f.db,
                &["grant-write-workspace", &f.agent, &f.scope, "--confirm"],
            ),
            OP_ERROR,
        );
        let store = open(&f.db).await;
        assert_eq!(
            serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap(),
            events
        );
        assert_eq!(
            store
                .effect_grant(&f.agent, EffectKind::Write)
                .await
                .unwrap()
                .epoch,
            1
        );
        drop(store);
        fs::remove_file(&f.root).unwrap();
        f.revoke(); // Missing root does not prevent revocation.
        inspect(&f.db, &f.agent, None, 2);
    }

    #[tokio::test]
    async fn subprocess_revoke_and_same_scope_regrant_fence_pending_and_approved_parked_requests() {
        for approved in [false, true] {
            for regrant in [false, true] {
                let f = Fixture::new().await;
                f.grant();
                let store = open(&f.db).await;
                let authority = started(&store, &f.agent, PROVIDER).await;
                let parked = model::park_proposal(
                    &store,
                    &authority,
                    PROVIDER,
                    response(),
                    &f.scope,
                    APPROVAL,
                )
                .await
                .unwrap();
                if approved {
                    store
                        .approve_parked_approval(&parked.approval.request)
                        .await
                        .unwrap();
                }
                let messages =
                    serde_json::to_value(store.snapshot(&f.agent).await.unwrap().messages).unwrap();
                let event_cursor = store.events(0, 100).await.unwrap().last().unwrap().id;
                drop(authority);
                drop(store);
                let message = if regrant { f.grant() } else { f.revoke() };
                assert!(!message.contains("ownerOnlyBefore") && !message.contains("privateRoot"));
                inspect(&f.db, &f.agent, regrant.then_some(f.scope.as_str()), 2);
                let store = open(&f.db).await;
                assert_eq!(
                    store.snapshot(&f.agent).await.unwrap().agent.state,
                    AgentState::NeedsAttention
                );
                let fenced = store.parked_approval(APPROVAL).await.unwrap();
                assert_eq!(
                    fenced.approval.invocation_state,
                    InvocationState::NotStarted
                );
                assert_eq!(
                    fenced.approval.decision,
                    approved.then_some(ApprovalDecision::Approved)
                );
                assert!(fenced.result.is_none());
                assert!(
                    store
                        .approve_parked_approval(&parked.approval.request)
                        .await
                        .is_err()
                );
                assert!(
                    store
                        .start_parked_effect(&parked.approval.request)
                        .await
                        .is_err()
                );
                assert_eq!(
                    serde_json::to_value(store.snapshot(&f.agent).await.unwrap().messages).unwrap(),
                    messages
                );
                assert!(store.claim(&f.agent).await.unwrap().is_none());
                let events =
                    serde_json::to_string(&store.events(event_cursor, 100).await.unwrap()).unwrap();
                for private in [
                    BEFORE,
                    "ownerOnlyBefore",
                    "privateRoot",
                    &parked.approval.request.scope,
                ] {
                    assert!(!events.contains(private));
                }
                assert!(
                    store
                        .search(&f.agent, "ownerOnlyBeforeSentinel193", 10)
                        .await
                        .unwrap()
                        .is_empty()
                );
                assert!(
                    store
                        .search(&f.agent, "privateRootSentinel", 10)
                        .await
                        .unwrap()
                        .is_empty()
                );
                // The original proposal remains sensitive ordinary context, not silently removed.
                assert!(messages.to_string().contains("ordinary model replacement"));
                unchanged(&f);
                drop(store);
                // Reopen must not rehabilitate the old exact request even after another grant.
                f.grant();
                let store = open(&f.db).await;
                assert!(
                    store
                        .start_parked_effect(&parked.approval.request)
                        .await
                        .is_err()
                );
                assert_eq!(
                    store
                        .parked_approval(APPROVAL)
                        .await
                        .unwrap()
                        .approval
                        .invocation_state,
                    InvocationState::NotStarted
                );
                unchanged(&f);
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_registered_grant_is_unavailable_but_inspection_and_revoke_work() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    let store = open(&db).await;
    let agent = root(&store, "root").await;
    store
        .set_effect_grant(&agent, EffectKind::Write, Some("legacy opaque"))
        .await
        .unwrap();
    let reg = store.register_workspace(temp.path().to_str().unwrap(), r#"{"version":2,"identity":{"boot":"fixture","mount":1,"dev_major":1,"dev_minor":1,"inode":1,"birth_seconds":1,"birth_nanos":0},"ignored":[]}"#).await.unwrap();
    drop(store);
    failure(
        run(
            &db,
            &["grant-write-workspace", &agent, &reg.scope, "--confirm"],
        ),
        OP_ERROR,
    );
    inspect(&db, &agent, Some("legacy opaque"), 1);
    success(run(&db, &["revoke-write-workspace", &agent, "--confirm"]));
    inspect(&db, &agent, None, 2);
}
