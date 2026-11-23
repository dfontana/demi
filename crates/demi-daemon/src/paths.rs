//! Where demid keeps things (DESIGN §4 Filesystem). XDG paths on both OSes,
//! never `~/Library`; one short runtime directory for sockets.

use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};

use demi_protocol::env;
use demi_protocol::ids::AgentId;
use etcetera::base_strategy::{BaseStrategy, Xdg};

use crate::util::Result;

#[derive(Debug, Clone)]
pub struct Paths {
    /// Sockets and locks: `$DEMI_RUNTIME_DIR`, else `/tmp/demi-$UID`.
    pub runtime: PathBuf,
    /// Registry and per-agent logs: `$XDG_STATE_HOME/demi`.
    pub state: PathBuf,
    /// Harness sessions and workspaces: `$XDG_DATA_HOME/demi`.
    pub data: PathBuf,
    /// Agents' cache directories (`DEMI_CACHE_DIR`): `$XDG_CACHE_HOME/demi`.
    pub cache: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Paths> {
        let xdg = Xdg::new().map_err(|e| format!("home directory: {e}"))?;
        let uid = nix::unistd::getuid().as_raw();
        let runtime = std::env::var_os(env::RUNTIME_DIR)
            .map_or_else(|| env::default_runtime_dir(uid), PathBuf::from);
        let state = xdg
            .state_dir()
            .unwrap_or_else(|| xdg.home_dir().join(".local/state"));
        Ok(Paths {
            runtime,
            state: state.join("demi"),
            data: xdg.data_dir().join("demi"),
            cache: xdg.cache_dir().join("demi"),
        })
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime.join("demid.sock")
    }

    pub fn lock(&self) -> PathBuf {
        self.runtime.join("demid.lock")
    }

    /// Serializes clients that start demid.
    pub fn start_lock(&self) -> PathBuf {
        self.runtime.join("start.lock")
    }

    /// demid's stdout and stderr when a client starts it.
    pub fn daemon_log(&self) -> PathBuf {
        self.state.join("demid.log")
    }

    pub(crate) fn zmx_dir(&self) -> PathBuf {
        self.runtime.join("zmx")
    }

    pub fn db(&self) -> PathBuf {
        self.state.join("demi.db")
    }

    /// Durable owner feature-review records (separate from rebuildable registry).
    pub fn review_db(&self) -> PathBuf {
        self.state.join("reviews.db")
    }

    pub fn agent_dir(&self, id: &AgentId) -> PathBuf {
        self.state.join("agents").join(&id.0)
    }

    pub fn workspaces(&self) -> PathBuf {
        self.data.join("workspaces")
    }

    /// Root of the per-workspace cache directories: `cache/ws`.
    pub(crate) fn workspace_caches(&self) -> PathBuf {
        self.cache.join("ws")
    }

    /// Root of the per-repository cache directories for agents outside a
    /// Demi workspace (shared mode): `cache/repo`.
    pub(crate) fn repo_caches(&self) -> PathBuf {
        self.cache.join("repo")
    }
}

// Keep the old filename: every session writer must contend for the same lock.
pub const SHIM_LOCK: &str = "shim.lock";

pub(crate) fn events_log(n: u32) -> PathBuf {
    format!("events.{n}.log").into()
}

pub(crate) fn stderr_log(n: u32) -> PathBuf {
    format!("stderr.{n}.log").into()
}

pub(crate) fn exit_json(n: u32) -> PathBuf {
    format!("exit.{n}.json").into()
}

pub(crate) fn launch_json(n: u32) -> PathBuf {
    format!("launch.{n}.json").into()
}

/// Creates an owner-only directory or checks a preexisting one without following links.
pub fn private_dir(dir: &Path) -> Result<()> {
    if let Err(e) = DirBuilder::new().mode(0o700).create(dir)
        && e.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(format!("mkdir {}: {e}", dir.display()));
    }
    let m = fs::symlink_metadata(dir).map_err(crate::util::ctx("stat runtime dir"))?;
    if !m.is_dir() || m.uid() != nix::unistd::getuid().as_raw() || m.mode() & 0o077 != 0 {
        return Err(format!(
            "{} must be a 0700 directory owned by us",
            dir.display()
        ));
    }
    Ok(())
}
