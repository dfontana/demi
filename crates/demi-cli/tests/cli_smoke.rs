use std::{
    fs,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use demi_core::{EffectClass, InvocationIntent, Store};

const KNOWN_ID: &str = "known-\"result\n1";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("demi-cli-smoke-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn demi(db: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_demi"))
        .arg("--db")
        .arg(db)
        .args(args)
        .output()
        .expect("launch demi CLI")
}

fn demi_wait_unlocked(db: &std::path::Path, args: &[&str]) -> std::process::Output {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = demi(db, args);
        let error = String::from_utf8_lossy(&output.stderr);
        if !error.contains("already open by another store") || Instant::now() >= deadline {
            return output;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("CLI stdout is UTF-8")
}

fn field(output: &str, name: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}=")))
        .unwrap_or_else(|| panic!("missing {name} in output: {output}"))
        .to_owned()
}

fn workspace_grant(db: &std::path::Path, agent_id: &str) -> serde_json::Value {
    let output = demi_wait_unlocked(db, &["workspace-grant", agent_id]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = stdout(&output);
    assert_eq!(text.lines().count(), 1, "expected one JSON record: {text}");
    let record: serde_json::Value =
        serde_json::from_str(&text).expect("workspace grant is one JSON record");
    let fields = record
        .as_object()
        .expect("workspace grant record is a JSON object");
    assert_eq!(fields.len(), 3);
    assert!(fields.contains_key("agent_id"));
    assert!(fields.contains_key("scope"));
    assert!(fields.contains_key("epoch"));
    record
}

#[test]
#[cfg(target_os = "linux")]
fn workspace_configuration_requires_confirmation_and_never_enables_runtime() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("visible.txt"), "never print contents").unwrap();
    let db = temp.0.join("config.sqlite");
    let root_str = root.to_str().unwrap();
    let reg = |args: &[&str]| demi_wait_unlocked(&db, args);
    let help = reg(&["register-workspace", "--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains(".gitignore"));
    assert!(!String::from_utf8_lossy(&help.stdout).contains("is not parsed"));
    assert!(!reg(&["register-workspace", root_str]).status.success());
    assert!(
        !reg(&["register-workspace", "relative", "--confirm"])
            .status
            .success()
    );
    assert!(
        !reg(&[
            "register-workspace",
            root_str,
            "--ignore",
            "../bad",
            "--confirm"
        ])
        .status
        .success()
    );
    let created = reg(&[
        "register-workspace",
        root_str,
        "--ignore",
        "ignored",
        "--confirm",
    ]);
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let value: serde_json::Value = serde_json::from_str(&stdout(&created)).unwrap();
    let descriptor: serde_json::Value =
        serde_json::from_str(value["descriptor"].as_str().unwrap()).unwrap();
    assert_eq!(descriptor["version"], 2);
    assert_eq!(descriptor["ignored"], serde_json::json!(["ignored"]));
    let scope = value["scope"].as_str().unwrap();
    assert!(scope.starts_with("ws-"));
    let descriptor_text = value["descriptor"].as_str().unwrap().to_owned();
    let listed = reg(&["list-workspaces"]);
    assert!(listed.status.success());
    let text = stdout(&listed);
    assert!(text.contains(scope));
    assert!(!text.contains("never print contents"));
    let demo = reg(&["demo"]);
    assert!(
        demo.status.success(),
        "{}",
        String::from_utf8_lossy(&demo.stderr)
    );
    let demo_output = stdout(&demo);
    let agent = field(&demo_output, "root_id");
    let child = field(&demo_output, "child_id");
    let ungranted = workspace_grant(&db, &agent);
    assert_eq!(
        ungranted,
        serde_json::json!({"agent_id": agent, "scope": null, "epoch": 0})
    );
    assert!(!reg(&["grant-workspace", &agent, scope]).status.success());
    assert!(
        !reg(&["grant-workspace", "missing-agent", scope, "--confirm"])
            .status
            .success()
    );
    assert!(
        !reg(&["grant-workspace", &agent, "unknown", "--confirm"])
            .status
            .success()
    );
    let grant = reg(&["grant-workspace", &agent, scope, "--confirm"]);
    assert!(
        grant.status.success(),
        "{}",
        String::from_utf8_lossy(&grant.stderr)
    );
    let granted = workspace_grant(&db, &agent);
    assert_eq!(granted["agent_id"], agent);
    assert_eq!(granted["scope"], scope);
    let granted_epoch = granted["epoch"].as_i64().unwrap();
    assert!(granted_epoch > 0);
    assert_eq!(
        workspace_grant(&db, &child),
        serde_json::json!({"agent_id": child, "scope": null, "epoch": 0}),
        "children do not inherit workspace grants"
    );
    let inspection = serde_json::to_string(&granted).unwrap();
    assert!(!inspection.contains(root_str));
    assert!(!inspection.contains("never print contents"));
    assert!(!inspection.contains(&descriptor_text));

    assert!(!reg(&["revoke-workspace", &agent]).status.success());
    assert!(
        reg(&["revoke-workspace", &agent, "--confirm"])
            .status
            .success()
    );
    let revoked = workspace_grant(&db, &agent);
    assert_eq!(revoked["scope"], serde_json::Value::Null);
    let revoked_epoch = revoked["epoch"].as_i64().unwrap();
    assert!(revoked_epoch > granted_epoch);

    let regrant = reg(&["grant-workspace", &agent, scope, "--confirm"]);
    assert!(
        regrant.status.success(),
        "{}",
        String::from_utf8_lossy(&regrant.stderr)
    );
    let regranted = workspace_grant(&db, &agent);
    assert_eq!(regranted["scope"], scope);
    assert!(regranted["epoch"].as_i64().unwrap() > revoked_epoch);

    fs::rename(&root, temp.0.join("moved")).unwrap();
    fs::create_dir(&root).unwrap();
    assert!(
        !reg(&["grant-workspace", &agent, scope, "--confirm"])
            .status
            .success()
    );
    assert!(
        reg(&["revoke-workspace", &agent, "--confirm"])
            .status
            .success()
    );
    // Configuring and granting alone never installs a host in demo/TUI.
    assert!(reg(&["demo"]).status.success());
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn read_workspace_parser_and_failures_precede_provider_recovery_and_terminal() {
    use demi_core::Command as AgentCommand;
    let temp = TempDir::new();
    let db = temp.0.join("startup.sqlite");
    let root = temp.0.join("workspace");
    fs::create_dir(&root).unwrap();
    let store = Store::open(&db).await.unwrap();
    let valid = demi_workspace::registration::register(&store, &root, vec![])
        .await
        .unwrap();
    let ready = store
        .execute(
            "ready-root",
            AgentCommand::CreateRoot {
                name: "ready".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "ready-send",
            AgentCommand::Send {
                target_id: ready.clone(),
                source_id: None,
                text: "ready fixture".into(),
            },
        )
        .await
        .unwrap();
    let interrupted = store
        .execute(
            "interrupted-root",
            AgentCommand::CreateRoot {
                name: "interrupted".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "interrupted-send",
            AgentCommand::Send {
                target_id: interrupted.clone(),
                source_id: None,
                text: "interrupted fixture".into(),
            },
        )
        .await
        .unwrap();
    let claimed = store.claim(&interrupted).await.unwrap().unwrap();
    store
        .prepare_invocation(effect_intent(
            &claimed,
            "not-yet-recovered",
            EffectClass::ProviderBillable,
        ))
        .await
        .unwrap();
    assert!(store.start_invocation("not-yet-recovered").await.unwrap());
    let unsupported = {
        let mut descriptor: serde_json::Value = serde_json::from_str(&valid.descriptor).unwrap();
        descriptor["version"] = serde_json::json!(999);
        store
            .register_workspace(valid.root.as_str(), &descriptor.to_string())
            .await
            .unwrap()
            .scope
    };
    let initial_events = store.events(0, 100).await.unwrap();
    drop(store);
    // Every subprocess explicitly removes the key, without inspecting any real credentials.
    let launch = |scope: &str| {
        Command::new(env!("CARGO_BIN_EXE_demi"))
            .arg("--db")
            .arg(&db)
            .args([
                "tui",
                "--read-workspace",
                scope,
                "--provider",
                "openai",
                "--model",
                "offline-fixture",
            ])
            .env_remove("OPENAI_API_KEY")
            .output()
            .unwrap()
    };
    let help = demi(&db, &["tui", "--help"]);
    assert!(help.status.success());
    assert!(stdout(&help).contains("--read-workspace"));
    let missing_argument = demi(&db, &["tui", "--read-workspace"]);
    assert!(!missing_argument.status.success());
    let misplaced = demi(&db, &["demo", "--read-workspace", &valid.scope]);
    assert!(
        !misplaced.status.success(),
        "demo never accepts a read host"
    );
    let unknown = launch("missing-scope");
    assert!(!unknown.status.success());
    assert!(!String::from_utf8_lossy(&unknown.stderr).contains("OPENAI_API_KEY"));
    let unsupported_output = launch(&unsupported);
    assert!(!unsupported_output.status.success());
    assert!(
        String::from_utf8_lossy(&unsupported_output.stderr)
            .contains("workspace startup validation failed")
    );
    assert!(!String::from_utf8_lossy(&unsupported_output.stderr).contains("OPENAI_API_KEY"));
    let valid_output = launch(&valid.scope);
    assert!(!valid_output.status.success());
    assert!(
        String::from_utf8_lossy(&valid_output.stderr).contains("OPENAI_API_KEY"),
        "a valid reconstructed scope proceeds as far as provider construction"
    );
    fs::rename(&root, temp.0.join("moved")).unwrap();
    fs::create_dir(&root).unwrap();
    let replaced = launch(&valid.scope);
    assert!(!replaced.status.success());
    assert!(!String::from_utf8_lossy(&replaced.stderr).contains("OPENAI_API_KEY"));
    fs::remove_dir(&root).unwrap();
    let missing_root = launch(&valid.scope);
    assert!(!missing_root.status.success());
    assert!(!String::from_utf8_lossy(&missing_root.stderr).contains("OPENAI_API_KEY"));
    let store = Store::open(&db).await.unwrap();
    assert_eq!(
        serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap(),
        serde_json::to_value(initial_events).unwrap()
    );
    assert_eq!(
        store.snapshot(&ready).await.unwrap().agent.state,
        demi_core::AgentState::Ready
    );
    assert_eq!(
        store.snapshot(&interrupted).await.unwrap().agent.state,
        demi_core::AgentState::Running
    );
    assert_eq!(
        store.invocations(&interrupted, 0, 10).await.unwrap()[0].state,
        demi_core::InvocationState::Started
    );
    assert_eq!(
        store.agents().await.unwrap().len(),
        2,
        "startup failure did not create the frontend root"
    );
}

#[test]
fn opt_in_requires_model_and_environment_key_without_network_or_secret_diagnostic() {
    let temp = TempDir::new();
    let db = temp.0.join("optin.sqlite");
    let missing_model = demi(&db, &["tui", "--provider", "openai"]);
    assert!(!missing_model.status.success());
    assert!(String::from_utf8_lossy(&missing_model.stderr).contains("requires --model"));
    let missing_key = Command::new(env!("CARGO_BIN_EXE_demi"))
        .arg("--db")
        .arg(temp.0.join("without-key.sqlite"))
        .args(["tui", "--provider", "openai", "--model", "gpt-test"])
        .env_remove("OPENAI_API_KEY")
        .output()
        .unwrap();
    assert!(!missing_key.status.success());
    let diagnostic = String::from_utf8_lossy(&missing_key.stderr);
    assert!(diagnostic.contains("OPENAI_API_KEY"));
    assert!(!diagnostic.contains("synthetic-token"));
}

#[test]
fn demo_inspection_commands_and_cross_process_lock_smoke() {
    let temp = TempDir::new();
    let db = temp.0.join("state.sqlite");

    let demo = demi(&db, &["demo"]);
    assert!(
        demo.status.success(),
        "{}",
        String::from_utf8_lossy(&demo.stderr)
    );
    let demo_output = stdout(&demo);
    let root_id = field(&demo_output, "root_id");
    let child_id = field(&demo_output, "child_id");

    assert_eq!(
        workspace_grant(&db, &root_id),
        serde_json::json!({"agent_id": root_id, "scope": null, "epoch": 0})
    );
    assert_eq!(
        workspace_grant(&db, &child_id),
        serde_json::json!({"agent_id": child_id, "scope": null, "epoch": 0})
    );
    let unknown = demi(&db, &["workspace-grant", "missing-agent"]);
    assert!(!unknown.status.success());
    assert!(unknown.stdout.is_empty());
    assert!(serde_json::from_slice::<serde_json::Value>(&unknown.stdout).is_err());

    let agents = demi(&db, &["agents"]);
    assert!(
        agents.status.success(),
        "{}",
        String::from_utf8_lossy(&agents.stderr)
    );
    let agents_output = stdout(&agents);
    assert!(agents_output.contains(&root_id));
    assert!(agents_output.contains(&child_id));

    let transcript = demi(&db, &["transcript", &child_id]);
    assert!(
        transcript.status.success(),
        "{}",
        String::from_utf8_lossy(&transcript.stderr)
    );
    assert!(stdout(&transcript).contains("Echo: Report the durable milestone ID."));

    let search = demi(&db, &["search", &root_id, "milestone"]);
    assert!(
        search.status.success(),
        "{}",
        String::from_utf8_lossy(&search.stderr)
    );
    assert!(stdout(&search).contains("milestone"));

    let ready = temp.0.join("lock-ready");
    let mut lock_holder = ChildGuard(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "hold_db_lock_child_process", "--nocapture"])
            .env("DEMI_LOCK_TEST_DB", &db)
            .env("DEMI_LOCK_TEST_READY", &ready)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn lock-holding process"),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready.exists() {
        if let Some(status) = lock_holder.0.try_wait().unwrap() {
            panic!("lock-holding child exited before acquiring lock: {status}");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for child DB lock"
        );
        thread::sleep(Duration::from_millis(10));
    }

    let second_process = demi(&db, &["agents"]);
    assert!(
        !second_process.status.success(),
        "second process opened the locked DB"
    );
    let error = String::from_utf8_lossy(&second_process.stderr);
    assert!(error.contains("already open by another store"), "{error}");
}

fn effect_intent(work: &demi_core::Work, id: &str, class: EffectClass) -> InvocationIntent {
    InvocationIntent {
        id: id.to_owned(),
        run_id: work.run_id.clone(),
        agent_id: work.agent.id.clone(),
        generation: work.generation,
        class,
        version: "v1".to_owned(),
        target: "scripted-provider".to_owned(),
        scope: "test".to_owned(),
        policy: "explicit-retry".to_owned(),
        operation_fingerprint: format!("fingerprint-{id}"),
        recipient_key: None,
        retry_of: None,
    }
}

async fn seed_effect_history(db: &std::path::Path) -> String {
    let store = Store::open(db).await.unwrap();
    let root = store
        .execute(
            "seed-root",
            demi_core::Command::CreateRoot {
                name: "seed-root".to_owned(),
            },
        )
        .await
        .unwrap();
    let child = store
        .execute(
            "seed-child",
            demi_core::Command::Spawn {
                parent_id: root.agent_id,
                name: "seed-child".to_owned(),
                prompt: "initial prompt".to_owned(),
            },
        )
        .await
        .unwrap();
    let agent_id = child.agent_id;

    let known = store.claim(&agent_id).await.unwrap().unwrap();
    store
        .prepare_invocation(effect_intent(
            &known,
            KNOWN_ID,
            EffectClass::ProviderBillable,
        ))
        .await
        .unwrap();
    assert!(store.start_invocation(KNOWN_ID).await.unwrap());
    assert!(
        store
            .finish_invocation(KNOWN_ID, "known seeded result", false)
            .await
            .unwrap()
    );

    store
        .execute(
            "seed-second-input",
            demi_core::Command::Send {
                target_id: agent_id.clone(),
                source_id: None,
                text: "second run".to_owned(),
            },
        )
        .await
        .unwrap();
    let intent_only = store.claim(&agent_id).await.unwrap().unwrap();
    store
        .prepare_invocation(effect_intent(
            &intent_only,
            "not-started-result",
            EffectClass::Unsafe,
        ))
        .await
        .unwrap();
    assert!(
        store
            .interrupt(&intent_only, "seed intent-only recovery")
            .await
            .unwrap()
    );

    store
        .execute(
            "seed-retry",
            demi_core::Command::Retry {
                target_id: agent_id.clone(),
            },
        )
        .await
        .unwrap();
    let crashed = store.claim(&agent_id).await.unwrap().unwrap();
    store
        .prepare_invocation(effect_intent(
            &crashed,
            "crashed-unknown",
            EffectClass::Unsafe,
        ))
        .await
        .unwrap();
    assert!(store.start_invocation("crashed-unknown").await.unwrap());
    drop(store);
    agent_id
}

fn json_lines(output: &std::process::Output) -> Vec<serde_json::Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout(output)
        .lines()
        .map(|line| serde_json::from_str(line).expect("each effect row is a JSON line"))
        .collect()
}

#[tokio::test]
async fn effects_recover_and_resolve_cli_is_bounded_auditable_and_never_replays() {
    let temp = TempDir::new();
    let db = temp.0.join("effects.sqlite");
    let agent_id = seed_effect_history(&db).await;

    let first_page_output = demi_wait_unlocked(
        &db,
        &[
            "effects", "--agent", &agent_id, "--after", "0", "--limit", "2",
        ],
    );
    assert_eq!(stdout(&first_page_output).lines().count(), 2);
    let first_page = json_lines(&first_page_output);
    assert_eq!(first_page.len(), 2);
    assert_eq!(first_page[0]["intent"]["id"], KNOWN_ID);
    assert_eq!(first_page[0]["state"], "succeeded");
    assert_eq!(first_page[1]["intent"]["id"], "not-started-result");
    assert_eq!(first_page[1]["state"], "not_started");

    let cursor = first_page[1]["sequence"].as_i64().unwrap().to_string();
    let second_page = demi(
        &db,
        &[
            "effects", "--agent", &agent_id, "--after", &cursor, "--limit", "2",
        ],
    );
    let second_page = json_lines(&second_page);
    assert_eq!(second_page.len(), 1);
    assert_eq!(second_page[0]["intent"]["id"], "crashed-unknown");
    assert_eq!(second_page[0]["state"], "started");

    // Read-only inspection does not classify a crash or expose a merely-started call
    // as unresolved. Only explicit recover changes it to unknown.
    let unresolved_before_recovery = demi(&db, &["effects", "--after", "0", "--limit", "100"]);
    assert!(unresolved_before_recovery.status.success());
    assert!(stdout(&unresolved_before_recovery).is_empty());

    let bad_limit = demi(&db, &["effects", "--limit", "101"]);
    assert!(!bad_limit.status.success());
    assert!(String::from_utf8_lossy(&bad_limit.stderr).contains("between 1 and 100"));

    let recovery = demi(&db, &["recover"]);
    assert!(
        recovery.status.success(),
        "{}",
        String::from_utf8_lossy(&recovery.stderr)
    );
    assert!(stdout(&recovery).contains("Classified 1 interrupted agent run(s)"));
    assert!(stdout(&recovery).contains("no external effects were replayed"));
    let repeated_recovery = demi(&db, &["recover"]);
    assert!(repeated_recovery.status.success());
    assert!(stdout(&repeated_recovery).contains("Classified 0 interrupted agent run(s)"));

    let unresolved = demi(&db, &["effects", "--limit", "10"]);
    let unresolved = json_lines(&unresolved);
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0]["intent"]["id"], "crashed-unknown");
    assert_eq!(unresolved[0]["state"], "unknown");

    let missing_confirmation = demi(
        &db,
        &[
            "resolve-effect",
            "crashed-unknown",
            "succeeded",
            "--evidence",
            "checked receipt",
        ],
    );
    assert!(!missing_confirmation.status.success());
    let still_unresolved = json_lines(&demi(&db, &["effects", "--limit", "10"]));
    assert_eq!(still_unresolved[0]["state"], "unknown");

    let evidence = "checked receipt \"external #42\"\noperator note";
    let resolved = demi(
        &db,
        &[
            "resolve-effect",
            "crashed-unknown",
            "succeeded",
            "--evidence",
            evidence,
            "--confirm",
        ],
    );
    let resolved_json = json_lines(&resolved);
    assert_eq!(resolved_json.len(), 1);
    assert_eq!(resolved_json[0]["state"], "succeeded");
    assert_eq!(resolved_json[0]["evidence"], evidence);
    assert!(
        String::from_utf8_lossy(&resolved.stderr)
            .contains("does not roll back or externally verify")
    );
    assert_eq!(
        stdout(&resolved).lines().count(),
        1,
        "JSON Lines escapes newlines"
    );

    let repeated = demi(
        &db,
        &[
            "resolve-effect",
            "crashed-unknown",
            "succeeded",
            "--evidence",
            evidence,
            "--confirm",
        ],
    );
    let repeated_json = json_lines(&repeated);
    assert_eq!(repeated_json[0]["sequence"], resolved_json[0]["sequence"]);
    assert_eq!(repeated_json[0]["evidence"], evidence);

    let conflict = demi(
        &db,
        &[
            "resolve-effect",
            "crashed-unknown",
            "failed",
            "--evidence",
            "contradictory operator evidence",
            "--confirm",
        ],
    );
    assert!(!conflict.status.success());
    let after_conflict = demi(&db, &["effects", "--agent", &agent_id, "--limit", "10"]);
    let after_conflict = json_lines(&after_conflict);
    assert_eq!(after_conflict.len(), 3);
    assert_eq!(after_conflict[0]["state"], "succeeded");
    assert_eq!(after_conflict[1]["state"], "not_started");
    assert_eq!(after_conflict[2]["state"], "succeeded");
    assert_eq!(after_conflict[2]["evidence"], evidence);
}

#[tokio::test]
async fn native_closure_cli_requires_confirmation_and_preserves_unknown_effect() {
    use demi_core::{ProposedToolCall, ProviderResponse, ProviderSelection, ProviderUsage};

    let temp = TempDir::new();
    let db = temp.0.join("native-recovery.sqlite");
    let store = Store::open(&db).await.unwrap();
    let agent = store
        .execute(
            "root",
            demi_core::Command::CreateRoot {
                name: "root".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .set_workspace_grant(&agent, Some("fixture-scope"))
        .await
        .unwrap();
    store
        .execute(
            "send",
            demi_core::Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "read fixture".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(&agent).await.unwrap().unwrap();
    store
        .prepare_provider_invocation(
            effect_intent(&work, "fixture-provider", EffectClass::ProviderBillable),
            Some(ProviderSelection {
                provider: "mock".into(),
                model: "fixture".into(),
            }),
        )
        .await
        .unwrap();
    assert!(store.start_invocation("fixture-provider").await.unwrap());
    assert!(
        store
            .finish_authorized_native_provider_invocation(
                &authority,
                "fixture-provider",
                "read",
                false,
                Some(ProviderResponse {
                    text: "read".into(),
                    response_id: None,
                    usage: ProviderUsage {
                        input_tokens: None,
                        output_tokens: None,
                        total_tokens: None
                    },
                    tool_calls: vec![ProposedToolCall {
                        id: "original-call".into(),
                        name: "read_file".into(),
                        arguments_json: r#"{"path":"fixture.txt","max_bytes":64}"#.into(),
                    }],
                }),
            )
            .await
            .unwrap()
    );
    let native_id = store.pending_native(&work.run_id).await.unwrap().unwrap();
    // Persist dispatch, but execute no host or filesystem operation.
    assert!(store.start_native(&native_id).await.unwrap().is_some());
    drop(authority);
    drop(store);

    let evidence = "owner inspected \"interrupted\" read\nclosure note";
    let args = [
        "close-native-call",
        &native_id,
        "--evidence",
        evidence,
        "--confirm",
    ];
    let active = demi_wait_unlocked(&db, &args);
    assert!(
        !active.status.success(),
        "closure must not implicitly recover"
    );
    let recovered = demi(&db, &["recover"]);
    assert!(recovered.status.success());
    let unconfirmed = demi(&db, &args[..4]);
    assert!(!unconfirmed.status.success());
    let pending = json_lines(&demi(&db, &["effects", "--agent", &agent]));
    assert_eq!(pending[1]["native_call"]["status"], "pending");

    let output = demi(&db, &args);
    assert!(String::from_utf8_lossy(&output.stderr).contains("does not verify the effect"));
    let closed = json_lines(&output);
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0]["state"], "unknown");
    assert!(closed[0]["evidence"].is_null());
    assert_eq!(closed[0]["native_call"]["error"], "interrupted");
    assert_eq!(closed[0]["native_call"]["recovery_evidence"], evidence);
    assert_eq!(json_lines(&demi(&db, &args)), closed);
    let conflict = demi(
        &db,
        &[
            "close-native-call",
            &native_id,
            "--evidence",
            "different",
            "--confirm",
        ],
    );
    assert!(!conflict.status.success());
    assert_eq!(json_lines(&demi(&db, &["effects"])), closed);
    let transcript = stdout(&demi(&db, &["transcript", &agent]));
    assert!(transcript.contains("state=needs_attention"));
    assert_eq!(transcript.matches("[tool_result #").count(), 1);
    assert!(transcript.contains("original-call"));
    assert!(!transcript.contains("closure note"));
}

#[tokio::test]
async fn hold_db_lock_child_process() {
    let (Some(db), Some(ready)) = (
        std::env::var_os("DEMI_LOCK_TEST_DB"),
        std::env::var_os("DEMI_LOCK_TEST_READY"),
    ) else {
        return;
    };

    let _store = Store::open(db)
        .await
        .expect("open DB and hold its process lock");
    fs::write(ready, "locked").unwrap();
    tokio::time::sleep(Duration::from_secs(30)).await;
}
