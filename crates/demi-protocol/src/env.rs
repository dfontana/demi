//! Environment variables Demi sets for, or reads from, the processes it
//! launches (DESIGN §5). demid writes them into every agent's environment; the
//! CLI and the bridge read them back. `demi-shim` depends on no Demi crate and
//! keeps its own copies of [`RUNTIME_DIR`] and [`default_runtime_dir`], pinned to
//! these by a daemon test.

use std::path::PathBuf;

/// The agent's own id.
pub const AGENT_ID: &str = "DEMI_AGENT_ID";
/// The agent's role (`director` or `worker`).
pub const ROLE: &str = "DEMI_ROLE";
/// The agent's depth below the director.
pub const DEPTH: &str = "DEMI_DEPTH";
/// demid's socket.
pub const SOCKET: &str = "DEMI_SOCKET";
/// Demi's runtime directory; it also overrides the default for demid and the shim.
pub const RUNTIME_DIR: &str = "DEMI_RUNTIME_DIR";
/// The parent's id, empty for the director.
pub const PARENT_ID: &str = "DEMI_PARENT_ID";
/// `1` for a headless launch, empty when attached.
pub const HEADLESS: &str = "DEMI_HEADLESS";
/// The agent's cache directory (DESIGN §4). A launch without one removes any
/// value inherited from demid's own environment.
pub const CACHE_DIR: &str = "DEMI_CACHE_DIR";

/// The runtime directory when [`RUNTIME_DIR`] is unset: `/tmp/demi-<uid>`.
pub fn default_runtime_dir(uid: u32) -> PathBuf {
    PathBuf::from(format!("/tmp/demi-{uid}"))
}
