//! Canonical names and locations for files owned by a per-agent shim.

use std::path::{Path, PathBuf};

/// Lifetime lock shared by the RPC shim and the attach helper.
pub const SHIM_LOCK: &str = "shim.lock";
/// Per-agent shim control socket.
pub const SHIM_SOCKET: &str = "shim.sock";
/// Per-agent shim diagnostics log.
pub const SHIM_LOG: &str = "shim.log";
/// Directory containing the short per-agent control sockets.
pub const SHORT_SOCKETS_DIR: &str = "s";

/// Event log written by a shim for one launch.
pub fn events_log(launch: u32) -> PathBuf {
    format!("events.{launch}.log").into()
}

/// Captured harness stderr for one launch.
pub fn stderr_log(launch: u32) -> PathBuf {
    format!("stderr.{launch}.log").into()
}

/// Exit receipt written by a shim for one launch.
pub fn exit_json(launch: u32) -> PathBuf {
    format!("exit.{launch}.json").into()
}

/// Temporary path used while atomically writing an exit receipt.
pub fn exit_json_tmp(launch: u32) -> PathBuf {
    format!("exit.{launch}.json.tmp").into()
}

/// Launch manifest written by the daemon before starting the shim.
pub fn launch_json(launch: u32) -> PathBuf {
    format!("launch.{launch}.json").into()
}

/// Runtime-facing per-agent socket: `<runtime>/s/<id>.sock`.
pub fn shim_sock(runtime: &Path, id: &str) -> PathBuf {
    runtime.join(SHORT_SOCKETS_DIR).join(format!("{id}.sock"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_shim_file_layout() {
        assert_eq!(SHIM_LOCK, "shim.lock");
        assert_eq!(SHIM_SOCKET, "shim.sock");
        assert_eq!(SHIM_LOG, "shim.log");
        assert_eq!(SHORT_SOCKETS_DIR, "s");
        assert_eq!(events_log(7), PathBuf::from("events.7.log"));
        assert_eq!(stderr_log(7), PathBuf::from("stderr.7.log"));
        assert_eq!(exit_json(7), PathBuf::from("exit.7.json"));
        assert_eq!(exit_json_tmp(7), PathBuf::from("exit.7.json.tmp"));
        assert_eq!(launch_json(7), PathBuf::from("launch.7.json"));
    }

    #[test]
    fn preserves_runtime_socket_layout() {
        assert_eq!(
            shim_sock(Path::new("/tmp/demi-1000"), "01HABC"),
            PathBuf::from("/tmp/demi-1000/s/01HABC.sock")
        );
    }
}
