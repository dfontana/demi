//! Where demid keeps things (DESIGN §4 Filesystem). XDG paths on both OSes,
//! never `~/Library`; one short runtime directory for sockets.

use std::path::PathBuf;

use demi_protocol::ids::AgentId;
use etcetera::base_strategy::{BaseStrategy, Xdg};

use crate::util::Result;

#[derive(Debug, Clone)]
pub struct Paths {
    /// Sockets and locks: `$DEMI_RUNTIME_DIR`, else `/tmp/demi-$UID`.
    pub runtime: PathBuf,
    /// Registry and per-agent logs: `$XDG_STATE_HOME/demi`.
    pub state: PathBuf,
    /// Pi sessions and workspaces: `$XDG_DATA_HOME/demi`.
    pub data: PathBuf,
}

impl Paths {
    pub fn from_env() -> Result<Paths> {
        let xdg = Xdg::new().map_err(|e| format!("home directory: {e}"))?;
        let uid = nix::unistd::getuid().as_raw();
        let runtime = std::env::var_os("DEMI_RUNTIME_DIR")
            .map_or_else(|| PathBuf::from(format!("/tmp/demi-{uid}")), PathBuf::from);
        let state = xdg
            .state_dir()
            .unwrap_or_else(|| xdg.home_dir().join(".local/state"));
        Ok(Paths {
            runtime,
            state: state.join("demi"),
            data: xdg.data_dir().join("demi"),
        })
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime.join("demid.sock")
    }

    pub fn lock(&self) -> PathBuf {
        self.runtime.join("demid.lock")
    }

    pub fn db(&self) -> PathBuf {
        self.state.join("demi.db")
    }

    pub fn agent_dir(&self, id: &AgentId) -> PathBuf {
        self.state.join("agents").join(&id.0)
    }

    /// Pi's `--session-dir` for one agent; never deleted automatically.
    pub fn pi_sessions(&self, id: &AgentId) -> PathBuf {
        self.data.join("pi-sessions").join(&id.0)
    }

    pub fn workspaces(&self) -> PathBuf {
        self.data.join("workspaces")
    }
}
