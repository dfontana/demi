//! Explicit owner CLI context workflow; isolated stores/files, no provider/network.
use demi_core::{Command, Store};
use serde_json::Value;
use std::{
    io::{self, Read},
    path::Path,
    process::{Child, Command as Process, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tokio::time::{sleep, timeout};

const CONTEXT_PARSE: &str = "invalid context arguments; use context --help\n";
const SEARCH_PARSE: &str = "invalid search arguments; use search --help\n";
const CONTEXT_DB: &str = "Error: context database unavailable\n";
const SEARCH_DB: &str = "Error: search database unavailable\n";
const CONTEXT_OP: &str =
    "Error: context operation failed; inspect saved state before resubmitting\n";
const SEARCH_OP: &str = "Error: search operation failed\n";
const PRIVATE: &str = "PRIVATE_SOURCE_ID_MARKER\x1b[31m";

async fn closed(path: &Path) {
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(format!("{}.lock", path.display()))
        .unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            match lock.try_lock() {
                Ok(()) => {
                    lock.unlock().unwrap();
                    break;
                }
                Err(std::fs::TryLockError::WouldBlock) => sleep(Duration::from_millis(2)).await,
                Err(e) => panic!("lock failed: {e}"),
            }
        }
    })
    .await
    .unwrap();
}
async fn open(path: &Path) -> Store {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match Store::open(path).await {
            Ok(store) => return store,
            // Retry only definite pre-operation contention, never a command/effect.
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
                sleep(Duration::from_millis(2)).await;
            }
            Err(error) => panic!("fixture Store open: {error:#}"),
        }
    }
}
fn command(path: &Path, args: &[&str]) -> Process {
    let mut command = Process::new(env!("CARGO_BIN_EXE_demi"));
    command
        .env_clear()
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LIB_BACKTRACE", "1")
        .arg("--db")
        .arg(path)
        .args(args);
    command
}
struct KillOnDrop(Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn drain(mut pipe: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        (&mut pipe)
            .take(64 * 1024 + 1)
            .read_to_end(&mut bytes)
            .unwrap();
        // Keep draining oversized diagnostics without unbounded allocation or
        // inducing SIGPIPE; the assertion below still detects overflow.
        io::copy(&mut pipe, &mut io::sink()).unwrap();
        bytes
    })
}
fn run(mut command: Process) -> Output {
    let mut child = KillOnDrop(
        command
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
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
    assert!(
        output.stdout.len() <= 64 * 1024,
        "stdout exceeded capture bound"
    );
    output
}
async fn output(mut command: Process) -> Output {
    command.stdout(Stdio::piped());
    tokio::task::spawn_blocking(move || run(command))
        .await
        .unwrap()
}
async fn cli(path: &Path, args: &[&str]) -> Output {
    output(command(path, args)).await
}
fn failure(output: Output, code: i32, expected: &str) {
    assert_eq!(output.status.code(), Some(code));
    assert!(output.stdout.is_empty());
    assert!(
        output.stderr.len() <= 256,
        "stderr was {} bytes (capture capped at 64 KiB + 1)",
        output.stderr.len()
    );
    assert!(output.stderr.is_ascii());
    assert_eq!(output.stderr, expected.as_bytes());
}
fn json(out: Output) -> Value {
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
async fn seeded(path: &Path) -> (String, i64) {
    let s = open(path).await;
    let a = s
        .execute(
            "root",
            Command::CreateRoot {
                name: "context fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    s.execute(
        "input",
        Command::Send {
            target_id: a.clone(),
            source_id: None,
            text: "Unicode café original source".into(),
        },
    )
    .await
    .unwrap();
    let w = s.claim(&a).await.unwrap().unwrap();
    s.finish(&w, "original answer", false).await.unwrap();
    let end = s.snapshot(&a).await.unwrap().messages.last().unwrap().id;
    drop(s);
    closed(path).await;
    (a, end)
}

#[tokio::test]
async fn offline_source_compact_inspect_select_retention_rebuild_and_paged_search() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("context.db");
    let (a, end) = seeded(&path).await;
    let source = json(cli(&path, &["context", "source", &a, &end.to_string()]).await);
    assert_eq!(source["basis"]["generation"], 0);
    assert_eq!(source["messages"].as_array().unwrap().len(), 2);
    let source_file = dir.path().join("source.json");
    std::fs::write(&source_file, serde_json::to_vec(&source).unwrap()).unwrap();
    let summary_file = dir.path().join("summary.txt");
    std::fs::write(&summary_file, "Local owner summary, not a model answer 🍰").unwrap();
    let args = [
        "context",
        "compact",
        "summary-cli",
        "--source",
        source_file.to_str().unwrap(),
        "--summary",
        summary_file.to_str().unwrap(),
        "--provenance",
        "owner/local-v1",
        "--confirm",
    ];
    let summary = json(cli(&path, &args).await);
    assert_eq!(summary["version"], 1);
    assert_eq!(summary["revision"], 1);
    assert!(summary["metadata"]["model"].is_null());
    assert_eq!(json(cli(&path, &args).await), summary);
    assert_eq!(
        json(cli(&path, &["context", "selected", &a]).await),
        summary
    );
    json(
        cli(
            &path,
            &["context", "select", "clear-cli", &a, "0", "--confirm"],
        )
        .await,
    );
    assert!(json(cli(&path, &["context", "selected", &a]).await).is_null());
    json(
        cli(
            &path,
            &[
                "context",
                "select",
                "choose-cli",
                &a,
                "0",
                "--summary",
                "summary-cli",
                "--confirm",
            ],
        )
        .await,
    );
    let first = json(
        cli(
            &path,
            &["search", &a, "original", "--agent", &a, "--limit", "1"],
        )
        .await,
    );
    assert_eq!(first["hits"].as_array().unwrap().len(), 1);
    let cursor = first["next_after"].as_i64().unwrap();
    let watermark = first["through"].as_i64().unwrap();
    let second = json(
        cli(
            &path,
            &[
                "search",
                &a,
                "original",
                "--after",
                &cursor.to_string(),
                "--through",
                &watermark.to_string(),
                "--limit",
                "1",
            ],
        )
        .await,
    );
    assert_eq!(second["hits"].as_array().unwrap().len(), 1);
    assert!(second["next_after"].is_null());
    assert_eq!(
        json(cli(&path, &["search", &a, "café"]).await)["hits"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    json(
        cli(
            &path,
            &[
                "context",
                "retain-search",
                "retention-cli",
                &a,
                "0",
                &end.to_string(),
                "--confirm",
            ],
        )
        .await,
    );
    assert_eq!(
        json(cli(&path, &["search", &a, "original"]).await)["hits"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    json(cli(&path, &["context", "rebuild-search", "--confirm"]).await);
    assert_eq!(
        json(cli(&path, &["search", &a, "original"]).await)["hits"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        json(cli(&path, &["context", "source", &a, &end.to_string()]).await),
        source
    );
    assert_eq!(
        json(cli(&path, &["context", "selected", &a]).await),
        summary
    );
    let s = open(&path).await;
    assert!(s.invocations(&a, 0, 100).await.unwrap().is_empty());
    assert_eq!(s.snapshot(&a).await.unwrap().messages.len(), 2);
}

#[tokio::test]
async fn cli_rejects_missing_confirmation_stale_source_oversize_and_changed_commands() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rejections.db");
    let (a, end) = seeded(&path).await;
    let mut source = json(cli(&path, &["context", "source", &a, &end.to_string()]).await);
    let source_file = dir.path().join("source.json");
    let summary_file = dir.path().join("summary.txt");
    std::fs::write(&summary_file, "PRIVATE_LOCAL_SUMMARY_INPUT").unwrap();
    source["basis"]["source_sha256"] = Value::String("0".repeat(64));
    std::fs::write(&source_file, serde_json::to_vec(&source).unwrap()).unwrap();
    let args = [
        "context",
        "compact",
        "summary-cli",
        "--source",
        source_file.to_str().unwrap(),
        "--summary",
        summary_file.to_str().unwrap(),
        "--provenance",
        "owner/local-v1",
        "--confirm",
    ];
    let out = cli(&path, &args[..args.len() - 1]).await;
    assert!(!out.status.success());
    let out = cli(&path, &args).await;
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("PRIVATE_LOCAL_SUMMARY_INPUT"));
    assert!(json(cli(&path, &["context", "selected", &a]).await).is_null());
    let source = json(cli(&path, &["context", "source", &a, &end.to_string()]).await);
    std::fs::write(&source_file, serde_json::to_vec(&source).unwrap()).unwrap();
    std::fs::write(&summary_file, "x".repeat(8193)).unwrap();
    assert!(!cli(&path, &args).await.status.success());
    std::fs::write(&summary_file, "valid local text").unwrap();
    let summary = json(cli(&path, &args).await);
    std::fs::write(&summary_file, "changed local text").unwrap();
    assert!(!cli(&path, &args).await.status.success());
    assert_eq!(
        json(cli(&path, &["context", "selected", &a]).await),
        summary
    );
    assert!(
        !cli(&path, &["context", "select", "stale", &a, "9", "--confirm"])
            .await
            .status
            .success()
    );
    assert!(
        !cli(&path, &["search", &a, "original", "--limit", "101"])
            .await
            .status
            .success()
    );
    assert!(
        !cli(&path, &["search", &a, "original", "--after", "-1"])
            .await
            .status
            .success()
    );
    let s = open(&path).await;
    s.execute(
        "followup",
        Command::Send {
            target_id: a.clone(),
            source_id: None,
            text: "continue".into(),
        },
    )
    .await
    .unwrap();
    let w = s.claim(&a).await.unwrap().unwrap();
    s.interrupt(&w, "fixture interruption").await.unwrap();
    drop(s);
    closed(&path).await;
    let state = json(cli(&path, &["context", "state", &a]).await);
    assert_eq!(state["state"], "needs_attention");
    assert_eq!(state["generation"], 1);
    json(
        cli(
            &path,
            &["context", "select", "clear-fenced", &a, "1", "--confirm"],
        )
        .await,
    );
    assert!(json(cli(&path, &["context", "selected", &a]).await).is_null());
    assert_eq!(json(cli(&path, &["context", "state", &a]).await), state);
}

#[tokio::test]
async fn parser_confirmation_invalid_utf8_and_malformed_prefixes_are_fixed_before_open() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("must-not-create/PRIVATE_DB_PATH_MARKER");
    let cases = [
        (vec!["context", "source", "agent", PRIVATE], CONTEXT_PARSE),
        (vec!["context", "PRIVATE_SUBCOMMAND_MARKER"], CONTEXT_PARSE),
        (
            vec![
                "context",
                "compact",
                PRIVATE,
                "--source",
                PRIVATE,
                "--summary",
                PRIVATE,
                "--provenance",
                PRIVATE,
            ],
            CONTEXT_PARSE,
        ),
        (
            vec!["context", "select", PRIVATE, PRIVATE, "0"],
            CONTEXT_PARSE,
        ),
        (
            vec!["context", "retain-search", PRIVATE, PRIVATE, "0", "1"],
            CONTEXT_PARSE,
        ),
        (vec!["context", "rebuild-search"], CONTEXT_PARSE),
        (
            vec![
                "context",
                "rebuild-search",
                "--confirm=PRIVATE_CONFIRM_MARKER",
            ],
            CONTEXT_PARSE,
        ),
        (vec!["context", "source", "search", PRIVATE], CONTEXT_PARSE),
        (vec!["search", "context"], SEARCH_PARSE),
        (
            vec!["search", PRIVATE, "query", "--after", PRIVATE],
            SEARCH_PARSE,
        ),
        (
            vec!["search", PRIVATE, "query", "--through", PRIVATE],
            SEARCH_PARSE,
        ),
        (
            vec!["search", PRIVATE, "query", "--limit", PRIVATE],
            SEARCH_PARSE,
        ),
        (vec!["search", PRIVATE, "query", "--confirm"], SEARCH_PARSE),
        (
            vec!["search", PRIVATE, "query", "--PRIVATE_OPTION_MARKER"],
            SEARCH_PARSE,
        ),
    ];
    for backtrace in ["1", "full"] {
        for (args, expected) in &cases {
            let mut cmd = command(&db, args);
            cmd.env("RUST_BACKTRACE", backtrace)
                .env("RUST_LIB_BACKTRACE", backtrace);
            failure(output(cmd).await, 2, expected);
        }
        for (args, expected) in [
            (vec!["context", "source", PRIVATE], CONTEXT_PARSE),
            (
                vec!["context", "select", PRIVATE, PRIVATE, "0", "--summary"],
                CONTEXT_PARSE,
            ),
            (vec!["search", PRIVATE], SEARCH_PARSE),
            (vec!["search", PRIVATE, "query", "--agent"], SEARCH_PARSE),
        ] {
            let mut cmd = command(&db, &args);
            cmd.arg(OsStr::from_bytes(b"PRIVATE_INVALID_UTF8\xff\x1b[31m"))
                .env("RUST_BACKTRACE", backtrace)
                .env("RUST_LIB_BACKTRACE", backtrace);
            failure(output(cmd).await, 2, expected);
        }
        for (args, expected) in [
            (vec!["context", "source", PRIVATE, "1"], CONTEXT_PARSE),
            (vec!["search", PRIVATE, "query"], SEARCH_PARSE),
        ] {
            for prefix in [
                vec!["--PRIVATE_PREFIX_MARKER", PRIVATE],
                vec!["PRIVATE_COMMAND_PREFIX_MARKER"],
            ] {
                let mut cmd = command(&db, &prefix);
                cmd.args(&args)
                    .env("RUST_BACKTRACE", backtrace)
                    .env("RUST_LIB_BACKTRACE", backtrace);
                failure(output(cmd).await, 2, expected);
            }
            let mut cmd = command(&db, &[]);
            cmd.arg(OsStr::from_bytes(b"PRIVATE_PREFIX\xff\x1b[31m"))
                .args(args);
            failure(output(cmd).await, 2, expected);
        }
    }
    for args in [
        vec!["context", "--help"],
        vec!["context", "compact", "--help"],
        vec!["context", "select", "--help"],
        vec!["context", "retain-search", "--help"],
        vec!["context", "rebuild-search", "--help"],
        vec!["search", "--help"],
        vec!["--version", "context"],
    ] {
        let out = cli(&db, &args).await;
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
        assert!(!out.stdout.is_empty());
    }
    // Preserve the accepted command-aware policy: names in data/DB paths
    // must not replace the actual command's diagnostic.
    for name in ["context", "search"] {
        failure(
            cli(&db, &["close-approval-call", name]).await,
            2,
            "invalid close-approval-call arguments; use close-approval-call --help\n",
        );
        failure(
            cli(&db, &["grant-write-workspace", "agent", name]).await,
            2,
            "invalid write workspace grant arguments; use --help\n",
        );
    }
    let mut equals = Process::new(env!("CARGO_BIN_EXE_demi"));
    equals
        .env_clear()
        .arg(format!("--db={}", db.display()))
        .args(["context", "source", PRIVATE, PRIVATE]);
    failure(output(equals).await, 2, CONTEXT_PARSE);
    let mut db_name = Process::new(env!("CARGO_BIN_EXE_demi"));
    db_name.env_clear().args([
        "--db", "context", "search", PRIVATE, "query", "--limit", PRIVATE,
    ]);
    failure(output(db_name).await, 2, SEARCH_PARSE);
    assert!(!db.parent().unwrap().exists());
}

#[tokio::test]
async fn long_invalid_values_have_constant_sized_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("must-not-create/PRIVATE_DB_PATH_MARKER");
    let long = "PRIVATE_LONG_VALUE_MARKER".repeat(1667);
    assert!(long.len() >= 40_000);
    for args in [
        vec!["context", "source", "agent", &long],
        vec!["search", "agent", "query", "--after", &long],
    ] {
        let expected = if args[0] == "context" {
            CONTEXT_PARSE
        } else {
            SEARCH_PARSE
        };
        failure(cli(&db, &args).await, 2, expected);
    }
    assert!(!db.parent().unwrap().exists());
}

#[tokio::test]
async fn database_errors_are_fixed_for_context_and_search_with_backtraces() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("owned-PRIVATE_DB_PATH_MARKER");
    let (agent, _) = seeded(&db).await;
    let store = open(&db).await;
    let before = serde_json::to_value(store.snapshot(&agent).await.unwrap()).unwrap();
    let events = serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap();
    let corrupt = dir.path().join("corrupt-PRIVATE_DB_PATH_MARKER\x1b[31m");
    std::fs::write(&corrupt, b"PRIVATE_CORRUPT_CONTENT_MARKER").unwrap();
    let blocked = dir.path().join("blocked-PRIVATE_DB_PATH_MARKER");
    std::fs::write(&blocked, b"not a directory").unwrap();
    let directory = dir.path().join("directory-PRIVATE_DB_PATH_MARKER");
    std::fs::create_dir(&directory).unwrap();
    let invalid = dir
        .path()
        .join(OsStr::from_bytes(b"PRIVATE_DB_PATH\xff\x1b[31m"));
    std::fs::create_dir(&invalid).unwrap();
    for backtrace in ["1", "full"] {
        for path in [
            &corrupt,
            &db,
            &blocked.join("private.db"),
            &directory,
            &invalid,
        ] {
            for args in [
                vec!["context", "selected", PRIVATE],
                vec!["context", "state", PRIVATE],
                vec!["context", "source", PRIVATE, "1"],
                vec![
                    "context",
                    "compact",
                    PRIVATE,
                    "--source",
                    PRIVATE,
                    "--summary",
                    PRIVATE,
                    "--provenance",
                    PRIVATE,
                    "--confirm",
                ],
                vec!["context", "select", PRIVATE, PRIVATE, "0", "--confirm"],
                vec![
                    "context",
                    "retain-search",
                    PRIVATE,
                    PRIVATE,
                    "0",
                    "1",
                    "--confirm",
                ],
                vec!["context", "rebuild-search", "--confirm"],
                vec!["search", PRIVATE, PRIVATE],
            ] {
                let expected = if args[0] == "context" {
                    CONTEXT_DB
                } else {
                    SEARCH_DB
                };
                let mut cmd = command(path, &args);
                cmd.env("RUST_BACKTRACE", backtrace)
                    .env("RUST_LIB_BACKTRACE", backtrace);
                failure(output(cmd).await, 1, expected);
            }
        }
    }
    assert_eq!(
        std::fs::read(&corrupt).unwrap(),
        b"PRIVATE_CORRUPT_CONTENT_MARKER"
    );
    assert_eq!(
        serde_json::to_value(store.snapshot(&agent).await.unwrap()).unwrap(),
        before
    );
    assert_eq!(
        serde_json::to_value(store.events(0, 100).await.unwrap()).unwrap(),
        events
    );
}

#[tokio::test]
async fn operation_errors_hide_ids_queries_paths_and_error_backtraces() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("PRIVATE_DB_PATH_MARKER");
    let (agent, _) = seeded(&db).await;
    let large_query = "PRIVATE_QUERY_MARKER".repeat(30);
    for backtrace in ["1", "full"] {
        for args in [
            vec!["search", PRIVATE, PRIVATE],
            vec!["search", &agent, "query", "--agent", PRIVATE],
            vec!["search", &agent, &large_query],
            vec!["search", &agent, "query", "--limit", "101"],
            vec!["search", &agent, "query", "--after", "2", "--through", "1"],
            vec!["context", "source", PRIVATE, "1"],
            vec!["context", "selected", PRIVATE],
            vec!["context", "state", PRIVATE],
            vec!["context", "select", PRIVATE, PRIVATE, "0", "--confirm"],
            vec![
                "context",
                "retain-search",
                PRIVATE,
                PRIVATE,
                "0",
                "1",
                "--confirm",
            ],
            vec![
                "context",
                "compact",
                PRIVATE,
                "--source",
                PRIVATE,
                "--summary",
                PRIVATE,
                "--provenance",
                PRIVATE,
                "--confirm",
            ],
        ] {
            let expected = if args[0] == "context" {
                CONTEXT_OP
            } else {
                SEARCH_OP
            };
            let mut cmd = command(&db, &args);
            cmd.env("RUST_BACKTRACE", backtrace)
                .env("RUST_LIB_BACKTRACE", backtrace);
            failure(output(cmd).await, 1, expected);
        }
    }
    // PathBuf arguments accept non-UTF-8 on Unix. File-operation errors still
    // must not disclose these bytes or their OS error chain.
    let mut cmd = command(&db, &["context", "compact", PRIVATE, "--source"]);
    cmd.arg(
        dir.path()
            .join(OsStr::from_bytes(b"PRIVATE_SOURCE_PATH\xff\x1b[31m")),
    )
    .args(["--summary", PRIVATE, "--provenance", PRIVATE, "--confirm"]);
    failure(output(cmd).await, 1, CONTEXT_OP);
    let store = open(&db).await;
    assert!(
        store
            .selected_context_summary(&agent)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(store.snapshot(&agent).await.unwrap().messages.len(), 2);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn failed_stdout_is_fixed_after_commit_without_automatic_resubmission() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("PRIVATE_DB_PATH_MARKER");
    let (agent, end) = seeded(&db).await;
    let source = json(cli(&db, &["context", "source", &agent, &end.to_string()]).await);
    let source_file = dir.path().join("PRIVATE_SOURCE_PATH_MARKER");
    std::fs::write(&source_file, serde_json::to_vec(&source).unwrap()).unwrap();
    let summary_file = dir.path().join("PRIVATE_SUMMARY_PATH_MARKER");
    std::fs::write(&summary_file, "PRIVATE_SUMMARY_TEXT_MARKER").unwrap();
    for backtrace in ["1", "full"] {
        let key = format!("private-summary-{backtrace}");
        let mut cmd = command(
            &db,
            &[
                "context",
                "compact",
                &key,
                "--source",
                source_file.to_str().unwrap(),
                "--summary",
                summary_file.to_str().unwrap(),
                "--provenance",
                "owner/local",
                "--confirm",
            ],
        );
        cmd.env("RUST_BACKTRACE", backtrace)
            .env("RUST_LIB_BACKTRACE", backtrace)
            .stdout(
                std::fs::File::options()
                    .write(true)
                    .open("/dev/full")
                    .unwrap(),
            );
        failure(
            tokio::task::spawn_blocking(move || run(cmd)).await.unwrap(),
            1,
            CONTEXT_OP,
        );
        let saved = json(cli(&db, &["context", "selected", &agent]).await);
        assert_eq!(saved["id"], key);
        assert_eq!(saved["text"], "PRIVATE_SUMMARY_TEXT_MARKER");
        let mut cmd = command(&db, &["search", &agent, "original"]);
        cmd.env("RUST_BACKTRACE", backtrace)
            .env("RUST_LIB_BACKTRACE", backtrace)
            .stdout(
                std::fs::File::options()
                    .write(true)
                    .open("/dev/full")
                    .unwrap(),
            );
        failure(
            tokio::task::spawn_blocking(move || run(cmd)).await.unwrap(),
            1,
            SEARCH_OP,
        );
        assert_eq!(
            json(cli(&db, &["context", "selected", &agent]).await),
            saved
        );
        let store = open(&db).await;
        assert_eq!(
            store
                .events(0, 100)
                .await
                .unwrap()
                .iter()
                .filter(|e| e.kind == "context_compacted")
                .count(),
            if backtrace == "1" { 1 } else { 2 }
        );
        drop(store);
        closed(&db).await;
    }
}
