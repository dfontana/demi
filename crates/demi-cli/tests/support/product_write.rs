//! Product command coverage reuses the accepted offline proposer/private-review fixtures,
//! bounded subprocess wait/reap/drains and typed pre-operation Store-lock helpers.
use super::*;
use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

const NAME: &str = "dispatch-file-edit";
const PARSE: &str = "invalid dispatch-file-edit arguments; use dispatch-file-edit --help\n";
const UNAVAILABLE: &str =
    "Error: file-edit dispatch unavailable; inspect persisted effect before any new submission\n";
const UNKNOWN: &str =
    "Error: file-edit outcome unknown; inspect persisted effect; never automatically retry\n";
const DB_ERROR: &str = "Error: file-edit dispatch database unavailable\n";

fn command(db: &Path, args: &[&str]) -> ProcessCommand {
    let mut cmd = ProcessCommand::new(env!("CARGO_BIN_EXE_demi"));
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
        "no private review output on dispatch"
    );
    assert_eq!(output.stderr, expected.as_bytes());
    assert!(output.stderr.is_ascii());
}

#[test]
fn parser_confirmation_invalid_utf8_and_malformed_prefixes_never_echo_private_arguments() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("must-not-create/privateRoot\x1b[31m");
    let help = success(run(command(&db, &[NAME, "--help"]), b""));
    for text in [
        "--write-workspace",
        "--confirm",
        "Close TUI first",
        "no provider",
        "Never automatically retry",
    ] {
        assert!(help.contains(text));
    }
    for args in [
        vec![NAME],
        vec![NAME, "private-id\x1b[31m"],
        vec![NAME, "private-id", "--write-workspace", "private-scope"],
        vec![NAME, "private-id", "--confirm"],
        vec![
            NAME,
            "private-id",
            "--write-workspace",
            "scope",
            "--confirm",
            "--provider",
            "openai",
        ],
        vec![
            "--private-prefix\x1b[31m",
            NAME,
            "private-id",
            "--write-workspace",
            "private-scope",
            "--confirm",
        ],
        vec![
            "private-prefix\x1b[31m",
            NAME,
            "private-id",
            "--write-workspace",
            "private-scope",
            "--confirm",
        ],
    ] {
        failure(run(command(&db, &args), b""), PARSE);
    }
    for args in [
        vec![NAME],
        vec![NAME, "id", "--write-workspace"],
        vec!["--private-prefix", NAME],
    ] {
        let mut cmd = command(&db, &args);
        cmd.arg(OsStr::from_bytes(b"private\xff\x1b[31m"));
        failure(run(cmd, b""), PARSE);
    }
    // Command names used as another command's data are not dispatch requests.
    failure(
        run(command(&db, &["close-approval-call", NAME]), b""),
        "invalid close-approval-call arguments; use close-approval-call --help\n",
    );
    assert!(!db.parent().unwrap().exists());
}

#[tokio::test]
async fn database_and_independent_id_scope_or_unapproved_denials_are_fixed_and_event_free() {
    let f = Fixture::new().await;
    let parked = f.proposed().await;
    let id = &parked.approval.request.invocation_id;
    let store = open(&f.db).await;
    let before = records(&store, &f.agent).await;
    failure(
        run(
            f.cli_command(&[NAME, id, "--write-workspace", &f.scope, "--confirm"]),
            b"",
        ),
        DB_ERROR,
    );
    drop(store);
    for wrong in [
        &parked.provider_invocation_id,
        &parked.call_id,
        "",
        "private-unknown\x1b[31m",
    ] {
        failure(f.product_dispatch(wrong), UNAVAILABLE);
    }
    failure(f.product_dispatch(id), UNAVAILABLE);
    let store = open(&f.db).await;
    assert_eq!(records(&store, &f.agent).await, before);
    drop(store);
    approve(&f, &parked).await;
    let store = open(&f.db).await;
    let other = registration::register(&store, &f.root, vec![])
        .await
        .unwrap()
        .scope;
    let approved_before = records(&store, &f.agent).await;
    drop(store);
    failure(
        f.cli_output(&[NAME, id, "--write-workspace", &other, "--confirm"], b""),
        UNAVAILABLE,
    );
    let store = open(&f.db).await;
    assert_eq!(records(&store, &f.agent).await, approved_before);
    drop(store);
    for db in [
        f.temp.path().join("private-directory\x1b[31m"),
        f.temp
            .path()
            .join(OsStr::from_bytes(b"private\xff\x1b[31m")),
    ] {
        fs::create_dir(&db).unwrap();
        failure(
            run(
                command(&db, &[NAME, id, "--write-workspace", &f.scope, "--confirm"]),
                b"",
            ),
            DB_ERROR,
        );
    }
    let corrupt = f.temp.path().join("private-corrupt\x1b[31m");
    fs::write(&corrupt, b"privateDatabaseSentinel").unwrap();
    failure(
        run(
            command(
                &corrupt,
                &[NAME, id, "--write-workspace", &f.scope, "--confirm"],
            ),
            b"",
        ),
        DB_ERROR,
    );
    f.unchanged_file();
}

#[tokio::test]
async fn stale_content_policy_root_and_revoke_are_rejected_before_product_durable_start() {
    for change in ["content", "policy", "root", "revoke", "deny"] {
        let f = Fixture::new().await;
        let parked = f.proposed().await;
        let parked = if change == "deny" {
            f.cli(
                &["review-file-edit", &parked.approval.request.invocation_id],
                b"deny\n",
            );
            let store = open(&f.db).await;
            store
                .parked_approval(&parked.approval.request.invocation_id)
                .await
                .unwrap()
        } else {
            approve(&f, &parked).await
        };
        match change {
            "content" => fs::write(f.root.join(TARGET), "external edit; not approved").unwrap(),
            "policy" => fs::write(f.root.join(".gitignore"), format!("{TARGET}\n")).unwrap(),
            "root" => {
                fs::rename(&f.root, f.temp.path().join("moved")).unwrap();
                fs::create_dir(&f.root).unwrap();
            }
            "revoke" => {
                f.cli(&["revoke-write-workspace", &f.agent, "--confirm"], b"");
            }
            _ => {}
        }
        let store = open(&f.db).await;
        let before = records(&store, &f.agent).await;
        drop(store);
        failure(
            f.product_dispatch(&parked.approval.request.invocation_id),
            UNAVAILABLE,
        );
        let store = open(&f.db).await;
        assert_eq!(
            records(&store, &f.agent).await,
            before,
            "{change}: no durable start, recovery, or unrelated scheduling"
        );
        let after = store
            .parked_approval(&parked.approval.request.invocation_id)
            .await
            .unwrap();
        assert_ne!(after.approval.invocation_state, InvocationState::Started);
        drop(store);
        if change == "content" {
            assert_eq!(
                fs::read_to_string(f.root.join(TARGET)).unwrap(),
                "external edit; not approved"
            );
        } else if change != "root" {
            assert_eq!(fs::read(f.root.join(TARGET)).unwrap(), BEFORE.as_bytes());
        }
        no_stage(&f.root);
    }
}

#[tokio::test]
async fn capacity_denial_keeps_intent_and_only_a_new_explicit_product_submission_can_write() {
    let f = Fixture::new().await;
    let parked = f.proposed().await;
    let approved = approve(&f, &parked).await;
    let store = open(&f.db).await;
    let held = ready_root(&store, "held-root").await;
    store.claim(&held).await.unwrap().unwrap();
    let held_before = records(&store, &held).await;
    let before = records(&store, &f.agent).await;
    drop(store);
    failure(
        f.product_dispatch(&approved.approval.request.invocation_id),
        "Error: file-edit dispatch not admitted; no automatic replay; submit explicitly only after inspecting capacity\n",
    );
    let store = open(&f.db).await;
    assert_eq!(records(&store, &f.agent).await, before);
    assert_eq!(records(&store, &held).await, held_before);
    assert_eq!(
        store
            .parked_approval(&approved.approval.request.invocation_id)
            .await
            .unwrap(),
        approved
    );
    store
        .execute("cancel-held", Command::Cancel { target_id: held })
        .await
        .unwrap();
    drop(store);
    f.unchanged_file();
    assert_eq!(
        success(f.product_dispatch(&approved.approval.request.invocation_id)),
        "File edit succeeded; follow-up requires a separate provider start.\n"
    );
    assert_eq!(fs::read(f.root.join(TARGET)).unwrap(), AFTER.as_bytes());
}

#[tokio::test]
async fn started_then_recovered_unknown_are_never_replayed_or_implicitly_recovered_by_product() {
    let f = Fixture::new().await;
    let parked = f.proposed().await;
    let approved = approve(&f, &parked).await;
    let store = open(&f.db).await;
    let dispatch = store
        .start_parked_effect(&approved.approval.request)
        .await
        .unwrap()
        .unwrap();
    drop(dispatch); // explicit crash/observation-loss fixture, no filesystem effect
    let before = records(&store, &f.agent).await;
    drop(store);
    failure(
        f.product_dispatch(&approved.approval.request.invocation_id),
        UNKNOWN,
    );
    let store = open(&f.db).await;
    assert_eq!(
        records(&store, &f.agent).await,
        before,
        "no implicit recovery"
    );
    store.recover().await.unwrap();
    let recovered = records(&store, &f.agent).await;
    assert_eq!(
        store
            .parked_approval(&approved.approval.request.invocation_id)
            .await
            .unwrap()
            .approval
            .invocation_state,
        InvocationState::Unknown
    );
    drop(store);
    failure(
        f.product_dispatch(&approved.approval.request.invocation_id),
        UNKNOWN,
    );
    let store = open(&f.db).await;
    assert_eq!(records(&store, &f.agent).await, recovered);
    f.unchanged_file();
}

#[tokio::test]
async fn output_failure_can_follow_real_product_commit_and_does_not_authorize_replay() {
    let f = Fixture::new().await;
    let parked = f.proposed().await;
    let approved = approve(&f, &parked).await;
    wait_unlocked(&f.db);
    let output = Running::spawn_with_stdout(
        f.cli_command(&[
            NAME,
            &approved.approval.request.invocation_id,
            "--write-workspace",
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
        "Error: file-edit dispatch output unavailable; inspect persisted effect; never automatically retry\n",
    );
    let store = open(&f.db).await;
    let completed = store
        .parked_approval(&approved.approval.request.invocation_id)
        .await
        .unwrap();
    assert_eq!(
        completed.approval.invocation_state,
        InvocationState::Succeeded
    );
    assert_snapshot_pair(&store, &f.agent, r#"{"ok":true}"#, false).await;
    let before = records(&store, &f.agent).await;
    drop(store);
    assert_eq!(
        success(f.product_dispatch(&approved.approval.request.invocation_id)),
        "File edit already completed; no effect repeated.\n"
    );
    let store = open(&f.db).await;
    assert_eq!(records(&store, &f.agent).await, before);
    assert_eq!(fs::read(f.root.join(TARGET)).unwrap(), AFTER.as_bytes());
    no_stage(&f.root);
}

#[tokio::test]
async fn actual_tui_write_startup_reconstructs_compatible_registration_before_provider_and_recovery()
 {
    let f = Fixture::new().await;
    let store = open(&f.db).await;
    let same_root_other = registration::register(&store, &f.root, vec![])
        .await
        .unwrap()
        .scope;
    let reg = store.registered_workspace(&f.scope).await.unwrap();
    let mut bad: Value = serde_json::from_str(&reg.descriptor).unwrap();
    bad["version"] = json!(999);
    let unsupported = store
        .register_workspace(&reg.root, &bad.to_string())
        .await
        .unwrap()
        .scope;
    let running = ready_root(&store, "not-recovered").await;
    let work = store.claim(&running).await.unwrap().unwrap();
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: "independent provider running @87".into(),
                run_id: work.run_id,
                agent_id: running.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "fixture-v1".into(),
                target: "offline".into(),
                scope: "provider".into(),
                policy: "explicit".into(),
                operation_fingerprint: "fixture".into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(selection()),
        )
        .await
        .unwrap();
    store
        .start_invocation("independent provider running @87")
        .await
        .unwrap();
    let before = json!({"agents":store.agents().await.unwrap(), "events":store.events(0,1000).await.unwrap(), "records":records(&store,&running).await});
    drop(store);
    let startup = |write: &str, read: Option<&str>, provider_args: &[&str]| {
        let mut args = vec!["tui", "--write-workspace", write];
        if let Some(read) = read {
            args.extend(["--read-workspace", read]);
        }
        args.extend(provider_args);
        f.cli_output(&args, b"")
    };
    for args in [
        vec!["--provider", "openai"],
        vec!["--provider", "openai", "--model", "offline"],
        vec!["--model", "private-model\x1b[31m"],
    ] {
        for (write, read) in [
            ("unknown-private-scope", None),
            (unsupported.as_str(), None),
            (f.scope.as_str(), Some(same_root_other.as_str())),
        ] {
            let expected = if read.is_some() {
                "Error: workspace startup scopes must match\n"
            } else {
                "Error: workspace startup validation failed\n"
            };
            failure(startup(write, read, &args), expected);
        }
    }
    failure(
        startup(&f.scope, None, &["--provider", "openai"]),
        "Error: --provider openai requires --model MODEL\n",
    );
    failure(
        startup(
            &f.scope,
            Some(&f.scope),
            &["--provider", "openai", "--model", "offline"],
        ),
        "Error: OpenAI configuration unavailable: set OPENAI_API_KEY and a valid --model (no credential is printed)\n",
    );
    fs::rename(&f.root, f.temp.path().join("moved-root")).unwrap();
    fs::create_dir(&f.root).unwrap();
    failure(
        startup(
            &f.scope,
            None,
            &["--provider", "openai", "--model", "offline"],
        ),
        "Error: workspace startup validation failed\n",
    );
    let store = open(&f.db).await;
    assert_eq!(
        json!({"agents":store.agents().await.unwrap(), "events":store.events(0,1000).await.unwrap(), "records":records(&store,&running).await}),
        before,
        "no recovery, scheduling or frontend root creation before startup validation/provider construction"
    );
}
