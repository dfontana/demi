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
    /// Harness sessions and workspaces: `$XDG_DATA_HOME/demi`.
    pub data: PathBuf,
    /// Agents' cache directories (`DEMI_CACHE_DIR`): `$XDG_CACHE_HOME/demi`.
    pub cache: PathBuf,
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
            cache: xdg.cache_dir().join("demi"),
        })
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime.join("demid.sock")
    }

    /// Per-agent shim control socket: `<runtime>/s/<id>.sock`.
    pub fn shim_sock(&self, id: &AgentId) -> PathBuf {
        demi_shim::paths::shim_sock(&self.runtime, &id.0)
    }

    pub fn lock(&self) -> PathBuf {
        self.runtime.join("demid.lock")
    }

    pub(crate) fn zmx_dir(&self) -> PathBuf {
        self.runtime.join("zmx")
    }

    pub fn db(&self) -> PathBuf {
        self.state.join("demi.db")
    }

    pub fn agent_dir(&self, id: &AgentId) -> PathBuf {
        self.state.join("agents").join(&id.0)
    }

    pub fn workspaces(&self) -> PathBuf {
        self.data.join("workspaces")
    }

    /// Root of the per-workspace cache directories: `cache/ws`.
    pub fn workspace_caches(&self) -> PathBuf {
        self.cache.join("ws")
    }

    /// Root of the per-repository cache directories for agents outside a
    /// Demi workspace (shared mode): `cache/repo`.
    pub fn repo_caches(&self) -> PathBuf {
        self.cache.join("repo")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shim_sock_uses_the_canonical_runtime_layout() {
        let paths = Paths {
            runtime: PathBuf::from("/tmp/demi-1000"),
            state: PathBuf::new(),
            data: PathBuf::new(),
            cache: PathBuf::new(),
        };
        assert_eq!(
            paths.shim_sock(&AgentId::from("01HABC")),
            PathBuf::from("/tmp/demi-1000/s/01HABC.sock")
        );
    }

    #[test]
    fn zmx_dir_uses_the_canonical_runtime_layout() {
        let paths = Paths {
            runtime: PathBuf::from("/tmp/demi-1000"),
            state: PathBuf::new(),
            data: PathBuf::new(),
            cache: PathBuf::new(),
        };
        assert_eq!(paths.zmx_dir(), PathBuf::from("/tmp/demi-1000/zmx"));
    }
}
