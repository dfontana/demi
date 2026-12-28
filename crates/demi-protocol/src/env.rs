//! Environment variables Demi sets for, or reads from, the processes it
//! launches. demid writes them into every agent's environment; the
//! CLI and the bridge read them back.

use std::{collections::BTreeMap, path::PathBuf};

/// The agent's own id.
pub const AGENT_ID: &str = "DEMI_AGENT_ID";
/// The agent's role (`director` or `worker`).
pub const ROLE: &str = "DEMI_ROLE";
/// The agent's depth below the director.
pub const DEPTH: &str = "DEMI_DEPTH";
/// demid's socket.
pub const SOCKET: &str = "DEMI_SOCKET";
/// Overrides the default Demi runtime directory.
pub const RUNTIME_DIR: &str = "DEMI_RUNTIME_DIR";
/// The parent's id, empty for the director.
pub const PARENT_ID: &str = "DEMI_PARENT_ID";
/// `1` for a headless launch, empty when attached.
pub const HEADLESS: &str = "DEMI_HEADLESS";
/// Retired launch-profile marker; cleared from the inherited environment.
pub const LIGHTWEIGHT_LEAD: &str = "DEMI_LIGHTWEIGHT_LEAD";
/// Immutable canonical source bound to a workspace-free project, otherwise unset.
/// This is launch context, not evidence of a current workspace or grant.
pub const PROJECT_REPOSITORY: &str = "DEMI_PROJECT_REPOSITORY";
/// Versioned one-session MCP scope. Only an explicitly configured lead gets it.
pub const PROJECT_MCP: &str = "DEMI_PROJECT_MCP";
/// Writer generation for live headless panel registration; empty when attached.
pub const PANEL_LAUNCH: &str = "DEMI_PANEL_LAUNCH";
/// The agent's cache directory. A launch without one removes any
/// value inherited from demid's own environment.
pub const CACHE_DIR: &str = "DEMI_CACHE_DIR";
/// Disposable scratch below [`CACHE_DIR`], separate from durable state.
pub const SCRATCH_DIR: &str = "DEMI_SCRATCH_DIR";
pub const ARTIFACT_STAGE: &str = "DEMI_ARTIFACT_STAGE";

#[derive(Clone, Copy)]
pub enum CommandEnv {
    /// Keep the daemon's existing fallback for non-Unicode overrides.
    Daemon,
    /// Report non-Unicode overrides instead of claiming to check the default.
    Caller,
}

/// Parse a command prefix without interpreting it as shell input.
pub fn command_override(
    var: &str,
    default: &str,
    scope: CommandEnv,
) -> Result<Vec<String>, String> {
    match std::env::var(var) {
        Ok(value) => serde_json::from_str(&value)
            .map_err(|_| format!("{var} must be a JSON array of strings")),
        Err(std::env::VarError::NotUnicode(_)) if matches!(scope, CommandEnv::Caller) => {
            Err(format!("{var} must be UTF-8"))
        }
        Err(_) => Ok(vec![default.into()]),
    }
}

/// Only validate the executable here, not the arguments supplied to a wrapper.
pub fn has_command_program(argv: &[String]) -> bool {
    argv.first()
        .is_some_and(|program| !program.trim().is_empty() && !program.contains('\0'))
}

/// Cargo's legacy environment alias for `build.target-dir`.
pub const CARGO_TARGET_DIR: &str = "CARGO_TARGET_DIR";
/// Cargo's config-key environment spelling for `build.target-dir`.
pub const CARGO_BUILD_TARGET_DIR: &str = "CARGO_BUILD_TARGET_DIR";
/// Cargo's `build.build-dir` override.
pub const CARGO_BUILD_BUILD_DIR: &str = "CARGO_BUILD_BUILD_DIR";
/// Process temporary-directory variables that Demi scopes for launches.
pub const TMPDIR: &str = "TMPDIR";
pub const TMP: &str = "TMP";
pub const TEMP: &str = "TEMP";

/// Names owned by Demi's storage policy. Dispatch-time values are refused for
/// new requests and stripped from legacy persisted specs before launch.
pub const STORAGE_ENV: &[&str] = &[
    CACHE_DIR,
    SCRATCH_DIR,
    ARTIFACT_STAGE,
    CARGO_TARGET_DIR,
    CARGO_BUILD_TARGET_DIR,
    CARGO_BUILD_BUILD_DIR,
    TMPDIR,
    TMP,
    TEMP,
];

/// Reject new dispatch-time values for launch variables controlled by Demi.
/// The names are returned in the error, but never the caller-provided values.
pub fn validate_dispatch_env(env: &BTreeMap<String, String>) -> Result<(), String> {
    let names: Vec<_> = env
        .keys()
        .filter(|name| {
            is_storage_env(name) || matches!(name.as_str(), PROJECT_REPOSITORY | PROJECT_MCP)
        })
        .map(String::as_str)
        .collect();
    if names.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "dispatch env may not override Demi-managed variables: {}",
            names.join(", ")
        ))
    }
}

/// Whether a name is governed by the storage environment policy.
pub fn is_storage_env(name: &str) -> bool {
    STORAGE_ENV.contains(&name)
}

/// The runtime directory when [`RUNTIME_DIR`] is unset: `/tmp/demi-<uid>`.
pub fn default_runtime_dir(uid: u32) -> PathBuf {
    PathBuf::from(format!("/tmp/demi-{uid}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_rejects_storage_overrides_without_echoing_values() {
        let mut env = BTreeMap::from([
            ("CARGO_BUILD_TARGET_DIR".into(), "/private/build".into()),
            ("TOKEN".into(), "not rejected".into()),
        ]);
        let error = validate_dispatch_env(&env).unwrap_err();
        assert!(error.contains("CARGO_BUILD_TARGET_DIR"));
        assert!(!error.contains("/private/build"));
        env.remove("CARGO_BUILD_TARGET_DIR");
        env.insert(PROJECT_REPOSITORY.into(), "/spoof".into());
        let error = validate_dispatch_env(&env).unwrap_err();
        assert!(error.contains(PROJECT_REPOSITORY));
        assert!(!error.contains("/spoof"));
        env.remove(PROJECT_REPOSITORY);
        env.insert(PROJECT_MCP.into(), "spoof".into());
        let error = validate_dispatch_env(&env).unwrap_err();
        assert!(error.contains(PROJECT_MCP));
        assert!(!error.contains("spoof"));
        env.remove(PROJECT_MCP);
        assert_eq!(validate_dispatch_env(&env), Ok(()));
    }
}
