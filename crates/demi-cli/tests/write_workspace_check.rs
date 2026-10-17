//! Check-only owner configuration, exercised through credential-cleared real subprocesses.
use std::{
    fs::{self, File},
    path::Path,
    process::{Command as ProcessCommand, Output},
    time::{Duration, Instant},
};

use demi_core::{Command, EffectKind, Store};
#[cfg(target_os = "linux")]
use serde_json::{Value, json};

const NAME: &str = "check-write-workspace";
const DB_ERROR: &str = "Error: write workspace check database unavailable\n";
const OP_ERROR: &str = "Error: write workspace check unavailable\n";
const PARSE_ERROR: &str =
    "invalid check-write-workspace arguments; use check-write-workspace --help\n";

fn command(db: &Path) -> ProcessCommand {
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_demi"));
    command
        .env_clear()
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LIB_BACKTRACE", "1")
        .arg("--db")
        .arg(db);
    command
}

// Wait only on the actual Store lock, before any operation; never retry a subprocess.
// The lock outlives the worker's final checkpoint, so images include the whole database.
fn wait_unlocked(db: &Path) {
    let mut name = db.as_os_str().to_os_string();
    name.push(".lock");
    let lock = File::options().read(true).write(true).open(name).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match lock.try_lock() {
            Ok(()) => return,
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("fixture lock: {error}"),
        }
    }
}
async fn open(db: &Path) -> Store {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match Store::open(db).await {
            Ok(store) => return store,
            // A separate lock probe cannot reserve the subsequent Store open.
            // Retry only this definite pre-operation lock failure, never command effects.
            Err(error)
                if matches!(
                    error.downcast_ref::<std::fs::TryLockError>(),
                    Some(std::fs::TryLockError::WouldBlock)
                ) && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => panic!("fixture open: {error:#}"),
        }
    }
}
fn run(db: &Path, args: &[&str]) -> Output {
    wait_unlocked(db);
    command(db).args(args).output().unwrap()
}
fn image(db: &Path) -> Vec<u8> {
    wait_unlocked(db);
    // A subprocess exiting on a safe error may leave an empty WAL, but no pages.
    if let Ok(wal) = fs::metadata(db.with_file_name("db-wal")) {
        assert_eq!(wal.len(), 0, "uncheckpointed fixture");
    }
    fs::read(db).unwrap()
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
#[cfg(target_os = "linux")]
fn check(db: &Path, agent: &str, scope: &str, read: Option<&str>, matches: bool, epoch: i64) {
    let mut args = vec![NAME, agent, scope];
    if let Some(read) = read {
        args.extend(["--read-workspace", read]);
    }
    let text = success(run(db, &args));
    assert_eq!(text.lines().count(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({
            "agent_id": agent, "write_scope": scope, "read_scope": read,
            "write_grant_matches": matches, "write_epoch": epoch,
            "product_write_enabled": false,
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

#[tokio::test]
async fn fixture_open_waits_for_definite_lock_contention_without_blocking_the_executor() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    let store = Store::open(&db).await.unwrap();
    let agent = root(&store, "root").await;
    let mut reopening = tokio::spawn(async move { open(&db).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut reopening)
            .await
            .is_err()
    );
    drop(store);
    let reopened = tokio::time::timeout(Duration::from_secs(5), reopening)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reopened.agents().await.unwrap().len(), 1);
    assert_eq!(reopened.snapshot(&agent).await.unwrap().agent.id, agent);
}

#[test]
fn parser_is_safe_check_only_and_tui_write_flag_requires_registered_scope() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("must-not-create/private-db\x1b[31m");
    let help = success(command(&db).args([NAME, "--help"]).output().unwrap());
    for phrase in [
        "Check-only",
        "no effect",
        "Close TUI first",
        "not an authorization receipt",
        "--read-workspace",
    ] {
        assert!(help.contains(phrase), "{help}");
    }
    for args in [
        vec![NAME],
        vec![NAME, "agent"],
        vec![NAME, "agent", "scope", "--confirm"],
        vec![NAME, "agent", "scope", "--read-workspace"],
        vec![NAME, "agent", "scope", "--provider", "openai"],
        vec![NAME, "agent", "scope", "private-extra\x1b[31m"],
    ] {
        failure(command(&db).args(args).output().unwrap(), PARSE_ERROR);
    }
    for args in [
        vec![NAME],
        vec![NAME, "agent"],
        vec![NAME, "agent", "scope", "--read-workspace"],
    ] {
        failure(
            command(&db)
                .args(args)
                .arg(OsStr::from_bytes(b"private\xff\x1b[31m"))
                .output()
                .unwrap(),
            PARSE_ERROR,
        );
    }
    // A new command name used as data must not change existing sensitive parser errors.
    failure(
        command(&db)
            .args(["grant-write-workspace", "agent", NAME])
            .output()
            .unwrap(),
        "invalid write workspace grant arguments; use --help\n",
    );
    failure(
        command(&db)
            .args(["review-file-edit", NAME, "--private\x1b[31m"])
            .output()
            .unwrap(),
        "invalid review-file-edit arguments; use review-file-edit --help\n",
    );
    assert!(
        !db.parent().unwrap().exists(),
        "checker parser never opens Store"
    );
    // The checker stays inert/product_write_enabled:false; the separate product
    // flag is now accepted, but must reconstruct before provider configuration.
    let startup_db = temp.path().join("startup-db");
    for optional_read in [false, true] {
        let mut launch = command(&startup_db);
        launch.args([
            "tui",
            "--write-workspace",
            "scope",
            "--provider",
            "openai",
            "--model",
            "offline",
        ]);
        if optional_read {
            launch.args(["--read-workspace", "scope"]);
        }
        failure(
            launch.output().unwrap(),
            "Error: workspace startup validation failed\n",
        );
    }
    assert!(startup_db.exists());
    assert!(!db.parent().unwrap().exists());
}

#[tokio::test]
async fn database_and_operation_errors_are_fixed_even_with_backtraces_and_invalid_utf8() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    let store = Store::open(&db).await.unwrap();
    let agent = root(&store, "root").await;
    failure(
        command(&db)
            .args([NAME, &agent, "private-scope"])
            .output()
            .unwrap(),
        DB_ERROR,
    );
    drop(store);
    let before = image(&db);
    for id in [
        "",
        "private-unknown-agent",
        "private\n\x1b[31m",
        &"q".repeat(129),
    ] {
        failure(run(&db, &[NAME, id, "private-scope"]), OP_ERROR);
    }
    for scope in [
        "",
        "private-unknown-scope",
        "private\n\x1b[31m",
        &"q".repeat(129),
    ] {
        failure(run(&db, &[NAME, &agent, scope]), OP_ERROR);
    }
    assert_eq!(image(&db), before);
    let directory = temp.path().join("private-db-root\x1b[31m");
    fs::create_dir(&directory).unwrap();
    failure(
        command(&directory)
            .args([NAME, &agent, "scope"])
            .output()
            .unwrap(),
        DB_ERROR,
    );
    let corrupt = temp.path().join("private-corrupt-db\x1b[31m");
    fs::write(&corrupt, "privateDatabaseSentinel\x1b[31m").unwrap();
    failure(
        command(&corrupt)
            .args([NAME, &agent, "scope"])
            .output()
            .unwrap(),
        DB_ERROR,
    );
    let invalid = temp.path().join(OsStr::from_bytes(b"private\xff\x1b[31m"));
    fs::create_dir(&invalid).unwrap();
    failure(
        command(&invalid)
            .args([NAME, &agent, "scope"])
            .output()
            .unwrap(),
        DB_ERROR,
    );
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use demi_core::{
        AgentState, EffectClass, InvocationIntent, ProposedToolCall, ProviderResponse,
        ProviderSelection, ProviderUsage, RunAuthority,
    };
    use demi_workspace::{file_edit::model, registration};
    use std::path::PathBuf;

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
            let store = Store::open(&db).await.unwrap();
            let agent = root(&store, "root").await;
            let scope = registration::register(&store, &root_path, vec![])
                .await
                .unwrap()
                .scope;
            drop(store);
            Self {
                _temp: temp,
                db,
                root: root_path,
                agent,
                scope,
            }
        }
    }

    #[tokio::test]
    async fn exact_scopes_v1_v2_grants_epochs_and_independence_are_inspection_only() {
        let f = Fixture::new().await;
        let store = open(&f.db).await;
        let reg = store.registered_workspace(&f.scope).await.unwrap();
        let mut descriptor: Value = serde_json::from_str(&reg.descriptor).unwrap();
        descriptor["version"] = json!(1);
        let v1 = store
            .register_workspace(&reg.root, &descriptor.to_string())
            .await
            .unwrap()
            .scope;
        let other = registration::register(&store, &f.root, vec![])
            .await
            .unwrap()
            .scope;
        let child = store
            .execute(
                "child",
                Command::Spawn {
                    parent_id: f.agent.clone(),
                    name: "child".into(),
                    prompt: "do not schedule".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        registration::grant(&store, &f.agent, &other).await.unwrap();
        store
            .set_effect_grant(&f.agent, EffectKind::Process, Some("process-only"))
            .await
            .unwrap();
        let read = store.workspace_grant(&f.agent).await.unwrap();
        let process = store
            .effect_grant(&f.agent, EffectKind::Process)
            .await
            .unwrap();
        drop(store);
        // Dynamic policy would fail if evaluated, and symlink targets must not be opened.
        fs::write(f.root.join(".gitignore"), b"\xffprivateIgnoreSentinel").unwrap();
        std::os::unix::fs::symlink(
            "/nonexistent/privateTargetSentinel",
            f.root.join("target-link"),
        )
        .unwrap();
        for (scope, epoch) in [
            (None, 0),
            (Some(f.scope.as_str()), 1),
            (Some(f.scope.as_str()), 2),
            (Some(other.as_str()), 3),
            (None, 4),
            (None, 5),
        ] {
            if epoch != 0 {
                let store = open(&f.db).await;
                store
                    .set_effect_grant(&f.agent, EffectKind::Write, scope)
                    .await
                    .unwrap();
                drop(store);
            }
            let before = image(&f.db);
            for _ in 0..2 {
                check(
                    &f.db,
                    &f.agent,
                    &f.scope,
                    None,
                    scope == Some(f.scope.as_str()),
                    epoch,
                );
                check(
                    &f.db,
                    &f.agent,
                    &f.scope,
                    Some(&f.scope),
                    scope == Some(f.scope.as_str()),
                    epoch,
                );
                check(&f.db, &f.agent, &v1, Some(&v1), false, epoch);
                check(&f.db, &child, &f.scope, None, false, 0);
                for read in [&other, &v1, "private-unknown-read-scope"] {
                    failure(
                        run(&f.db, &[NAME, &f.agent, &f.scope, "--read-workspace", read]),
                        OP_ERROR,
                    );
                }
            }
            assert_eq!(
                image(&f.db),
                before,
                "even never-granted checks must not create rows"
            );
            let store = open(&f.db).await;
            assert_eq!(store.workspace_grant(&f.agent).await.unwrap(), read);
            assert_eq!(
                store
                    .effect_grant(&f.agent, EffectKind::Process)
                    .await
                    .unwrap(),
                process
            );
            assert!(store.workspace_grant(&child).await.unwrap().scope.is_none());
            assert!(
                store
                    .effect_grant(&child, EffectKind::Process)
                    .await
                    .unwrap()
                    .scope
                    .is_none()
            );
            assert_eq!(
                store
                    .effect_grant(&f.agent, EffectKind::Write)
                    .await
                    .unwrap()
                    .epoch,
                epoch
            );
            drop(store);
            assert_eq!(image(&f.db), before, "reopen is inert too");
        }
        assert_eq!(fs::read(f.root.join("file")).unwrap(), BEFORE.as_bytes());
        assert_eq!(
            fs::read(f.root.join(".gitignore")).unwrap(),
            b"\xffprivateIgnoreSentinel"
        );
        assert_eq!(fs::read_dir(&f.root).unwrap().count(), 3);
    }

    #[tokio::test]
    async fn full_descriptor_identity_and_root_denials_are_safe_and_inert() {
        let f = Fixture::new().await;
        let store = open(&f.db).await;
        store
            .set_effect_grant(&f.agent, EffectKind::Write, Some(&f.scope))
            .await
            .unwrap();
        let reg = store.registered_workspace(&f.scope).await.unwrap();
        let original: Value = serde_json::from_str(&reg.descriptor).unwrap();
        let mut bad = vec!["privateMalformedDescriptor{".to_owned()];
        for (key, value) in [
            ("version", json!(999)),
            ("ignored", json!(["../private-policy"])),
            ("unknownPrivateField", json!(true)),
        ] {
            let mut descriptor = original.clone();
            descriptor[key] = value;
            bad.push(descriptor.to_string());
        }
        for (key, value) in [("inode", json!(0)), ("unknownPrivateIdentity", json!(true))] {
            let mut descriptor = original.clone();
            descriptor["identity"][key] = value;
            bad.push(descriptor.to_string());
        }
        let mut scopes = Vec::new();
        for descriptor in bad {
            scopes.push(
                store
                    .register_workspace(&reg.root, &descriptor)
                    .await
                    .unwrap()
                    .scope,
            );
        }
        drop(store);
        let before = image(&f.db);
        for scope in scopes {
            failure(run(&f.db, &[NAME, &f.agent, &scope]), OP_ERROR);
        }
        let moved = f.root.with_extension("moved");
        fs::rename(&f.root, &moved).unwrap();
        failure(run(&f.db, &[NAME, &f.agent, &f.scope]), OP_ERROR);
        fs::create_dir(&f.root).unwrap();
        failure(run(&f.db, &[NAME, &f.agent, &f.scope]), OP_ERROR);
        fs::remove_dir(&f.root).unwrap();
        std::os::unix::fs::symlink(&moved, &f.root).unwrap();
        failure(
            run(
                &f.db,
                &[NAME, &f.agent, &f.scope, "--read-workspace", &f.scope],
            ),
            OP_ERROR,
        );
        assert_eq!(image(&f.db), before);
        fs::remove_file(&f.root).unwrap();
        fs::rename(&moved, &f.root).unwrap();
        check(&f.db, &f.agent, &f.scope, None, true, 1);
        assert_eq!(image(&f.db), before);
    }

    async fn started(store: &Store, agent: &str, id: &str) -> RunAuthority {
        store
            .execute(
                &format!("send-{id}"),
                Command::Send {
                    target_id: agent.into(),
                    source_id: None,
                    text: "ordinary offline fixture".into(),
                },
            )
            .await
            .unwrap();
        let (work, authority) = store.claim_authorized(agent).await.unwrap().unwrap();
        let selection = ProviderSelection {
            provider: "offline".into(),
            model: "fixture".into(),
        };
        let mut projection = demi_core::project(&work, selection.clone()).unwrap();
        projection
            .tools
            .extend(store.control_tools(agent).await.unwrap());
        projection
            .tools
            .extend(store.native_tools(agent).await.unwrap());
        assert!(
            projection.tools.iter().all(|tool| [
                "spawn_agent",
                "await_agent",
                "message_agent",
                "request_input",
                "read_file",
                "list_files",
                "search",
            ]
            .contains(&tool.name.as_str())),
            "no current provider definition offers Write"
        );
        assert!(
            !serde_json::to_string(&projection)
                .unwrap()
                .contains("ownerOnlyBeforeSentinel")
        );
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
                Some(selection),
            )
            .await
            .unwrap();
        assert!(store.start_invocation(id).await.unwrap());
        authority
    }
    async fn observe(store: &Store, agents: &[String]) -> Value {
        let mut records = Vec::new();
        for agent in agents {
            records.push(json!({
                "snapshot": store.snapshot(agent).await.unwrap(),
                "invocations": store.invocations(agent, 0, 100).await.unwrap(),
                "read": store.workspace_grant(agent).await.unwrap(),
                "write": format!("{:?}", store.effect_grant(agent, EffectKind::Write).await.unwrap()),
                "process": format!("{:?}", store.effect_grant(agent, EffectKind::Process).await.unwrap()),
                "fts": store.search(agent, "ordinary", 100).await.unwrap(),
            }));
            assert!(
                store
                    .search(agent, "ownerOnlyBeforeSentinel193", 10)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                store
                    .search(agent, "privateRootSentinel", 10)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        json!({"records": records, "events": store.events(0, 100).await.unwrap(),
            "agents": store.agents().await.unwrap(), "parked": format!("{:?}", store.parked_approval(APPROVAL).await.unwrap()),
            "registrations": store.registered_workspaces().await.unwrap()})
    }

    #[tokio::test]
    async fn pending_approved_and_started_parked_runs_and_unrelated_work_survive_checks_and_reopen()
    {
        for phase in 0..3 {
            let f = Fixture::new().await;
            let store = open(&f.db).await;
            store
                .set_effect_grant(&f.agent, EffectKind::Write, Some(&f.scope))
                .await
                .unwrap();
            registration::grant(&store, &f.agent, &f.scope)
                .await
                .unwrap();
            let authority = started(&store, &f.agent, PROVIDER).await;
            let response = ProviderResponse {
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
            };
            let parked =
                model::park_proposal(&store, &authority, PROVIDER, response, &f.scope, APPROVAL)
                    .await
                    .unwrap();
            if phase > 0 {
                store
                    .approve_parked_approval(&parked.approval.request)
                    .await
                    .unwrap();
            }
            if phase > 1 {
                drop(
                    store
                        .start_parked_effect(&parked.approval.request)
                        .await
                        .unwrap()
                        .unwrap(),
                );
            }
            assert_eq!(
                store.snapshot(&f.agent).await.unwrap().agent.state,
                if phase > 1 {
                    AgentState::Running
                } else {
                    AgentState::WaitingApproval
                }
            );
            let child = store
                .execute(
                    "child",
                    Command::Spawn {
                        parent_id: f.agent.clone(),
                        name: "running child".into(),
                        prompt: "ordinary do not execute".into(),
                    },
                )
                .await
                .unwrap()
                .agent_id;
            let child_authority = started(&store, &child, "unrelated child provider").await;
            let ready = root(&store, "ready").await;
            store
                .execute(
                    "ready-send",
                    Command::Send {
                        target_id: ready.clone(),
                        source_id: None,
                        text: "ordinary do not schedule".into(),
                    },
                )
                .await
                .unwrap();
            let agents = vec![f.agent.clone(), child, ready];
            let observed = observe(&store, &agents).await;
            drop(child_authority);
            drop(authority);
            drop(store);
            let before = image(&f.db);
            for _ in 0..2 {
                check(&f.db, &f.agent, &f.scope, None, true, 1);
                check(&f.db, &f.agent, &f.scope, Some(&f.scope), true, 1);
            }
            assert_eq!(
                image(&f.db),
                before,
                "all tables, including FTS and events, are unchanged"
            );
            let store = open(&f.db).await;
            assert_eq!(observe(&store, &agents).await, observed);
            drop(store);
            assert_eq!(image(&f.db), before);
            assert_eq!(fs::read(f.root.join("file")).unwrap(), BEFORE.as_bytes());
            assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1);
        }
    }

    #[tokio::test]
    async fn output_failure_is_fixed_safe_and_leaves_no_configuration_receipt_or_mutation() {
        use std::os::{fd::OwnedFd, unix::net::UnixStream};
        let f = Fixture::new().await;
        let before = image(&f.db);
        let (reader, writer) = UnixStream::pair().unwrap();
        drop(reader);
        failure(
            command(&f.db)
                .args([NAME, &f.agent, &f.scope])
                .stdout(OwnedFd::from(writer))
                .output()
                .unwrap(),
            "Error: write workspace check output unavailable\n",
        );
        assert_eq!(image(&f.db), before);
        check(&f.db, &f.agent, &f.scope, None, false, 0);
        assert_eq!(image(&f.db), before);
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_saved_registration_check_fails_closed_without_changes() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("db");
    let store = Store::open(&db).await.unwrap();
    let agent = root(&store, "root").await;
    let reg = store.register_workspace(temp.path().to_str().unwrap(), r#"{"version":2,"identity":{"boot":"fixture","mount":1,"dev_major":1,"dev_minor":1,"inode":1,"birth_seconds":1,"birth_nanos":0},"ignored":[]}"#).await.unwrap();
    store
        .set_effect_grant(&agent, EffectKind::Write, Some(&reg.scope))
        .await
        .unwrap();
    drop(store);
    let before = image(&db);
    failure(run(&db, &[NAME, &agent, &reg.scope]), OP_ERROR);
    failure(
        run(
            &db,
            &[NAME, &agent, &reg.scope, "--read-workspace", &reg.scope],
        ),
        OP_ERROR,
    );
    assert_eq!(image(&db), before);
    let store = open(&db).await;
    let grant = store.effect_grant(&agent, EffectKind::Write).await.unwrap();
    assert_eq!(grant.scope.as_deref(), Some(reg.scope.as_str()));
    assert_eq!(grant.epoch, 1);
}
