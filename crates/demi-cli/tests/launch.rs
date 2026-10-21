//! Minimal public product surface; current TUI/core fixtures own execution invariants.
use std::{
    path::Path,
    process::{Command, Output},
};
fn run(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_demi"))
        .current_dir(cwd)
        .env_clear()
        .env("HOME", cwd.join("fake-home"))
        .env("XDG_CONFIG_HOME", cwd.join("fake-config"))
        .env("TERM", "dumb")
        .args(args)
        .output()
        .unwrap()
}
#[test]
fn help_is_tui_first_and_retired_commands_are_rejected_without_opening_state() {
    let temp = tempfile::tempdir().unwrap();
    let help = run(temp.path(), &["--help"]);
    assert!(help.status.success());
    let text = String::from_utf8(help.stdout).unwrap();
    assert!(text.contains("Usage: demi [OPTIONS]"));
    assert!(
        text.contains("--db") && text.contains("--provider") && text.contains("--model-config")
    );
    assert!(
        !text.contains("Commands:")
            && !text.contains("dispatch-file-edit")
            && !text.contains("close-native-call")
    );
    for old in [
        "tui",
        "demo",
        "context",
        "search",
        "resources",
        "agents",
        "transcript",
        "register-workspace",
        "workspace-grant",
        "grant-workspace",
        "revoke-workspace",
        "write-workspace-grant",
        "grant-write-workspace",
        "revoke-write-workspace",
        "check-write-workspace",
        "process-workspace-grant",
        "grant-process-workspace",
        "revoke-process-workspace",
        "review-file-edit",
        "dispatch-file-edit",
        "review-process",
        "dispatch-process",
        "effects",
        "recover",
        "resolve-effect",
        "close-native-call",
        "close-approval-call",
    ] {
        let out = run(temp.path(), &[old]);
        assert_eq!(out.status.code(), Some(2), "{old}");
        assert_eq!(out.stderr, b"Invalid launch options; run demi --help.\n");
        assert!(!temp.path().join(".demi").exists());
    }
}
#[test]
fn configuration_failures_are_clear_and_never_start_a_provider_or_echo_credentials() {
    let temp = tempfile::tempdir().unwrap();
    for args in [
        vec!["--model", "PRIVATE_MODEL"],
        vec!["--provider", "openai", "--model-config", "PRIVATE_CONFIG"],
        vec!["--max-workers", "0"],
        vec!["--max-fanout", "33"],
    ] {
        let out = run(temp.path(), &args);
        assert!(!out.status.success());
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(!text.contains("PRIVATE_"));
        assert!(text.len() < 256);
    }
}
#[test]
fn unsupported_nonempty_state_is_preserved_without_conversion_or_deletion() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("state.sqlite");
    std::fs::write(&path, b"not a supported database; PRIVATE_SENTINEL").unwrap();
    let original = std::fs::read(&path).unwrap();
    let out = run(temp.path(), &["--db", path.to_str().unwrap()]);
    assert!(!out.status.success());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(
        !String::from_utf8(out.stderr)
            .unwrap()
            .contains("PRIVATE_SENTINEL")
    );
}
