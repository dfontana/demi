#![cfg(any(target_os = "linux", target_os = "macos"))]
//! Portable Unix CLI parser/error privacy checks; no native Process backend is used.
use std::{
    ffi::OsStr,
    fs,
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, Output},
};

#[allow(dead_code)]
#[path = "support/owner_cli.rs"]
mod owner_cli;
use owner_cli::run;

fn command(db: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_demi"));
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

#[test]
fn parser_utf8_prefixes_flags_and_database_errors_are_fixed_ascii() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("private-do-not-create/db");
    for args in [
        vec!["process-workspace-grant"],
        vec!["grant-process-workspace", "private-id", "private-scope"],
        vec!["revoke-process-workspace", "private-id"],
        vec!["review-process"],
        vec!["dispatch-process", "private-id", "--confirm"],
        vec![
            "dispatch-process",
            "private-id",
            "--process-workspace",
            "private-scope",
        ],
        vec![
            "--private-prefix\x1b[31m",
            "review-process",
            "private-id",
            "--bad",
        ],
        vec![
            "private-prefix\x1b[31m",
            "process-workspace-grant",
            "private-id",
        ],
        vec![
            "dispatch-process",
            "id",
            "--process-workspace",
            "scope",
            "--confirm",
            "--provider",
            "openai",
        ],
    ] {
        failure(
            run(command(&db, &args), b""),
            "invalid process arguments; use --help\n",
        );
    }
    for name in [
        "review-process",
        "process-workspace-grant",
        "grant-process-workspace",
        "revoke-process-workspace",
        "dispatch-process",
    ] {
        let mut cmd = command(&db, &[name]);
        cmd.arg(OsStr::from_bytes(b"private\xff\x1b"));
        failure(run(cmd, b""), "invalid process arguments; use --help\n");
    }
    assert!(!db.parent().unwrap().exists());
    let corrupt = temp.path().join("private-corrupt");
    fs::write(&corrupt, b"private database sentinel").unwrap();
    failure(
        run(command(&corrupt, &["review-process", "private-id"]), b""),
        "Error: process command database unavailable\n",
    );
    // A command name used as another command's data must not change sanitization.
    failure(
        run(command(&db, &["dispatch-file-edit", "review-process"]), b""),
        "invalid dispatch-file-edit arguments; use dispatch-file-edit --help\n",
    );
}
