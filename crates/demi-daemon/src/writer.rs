//! Cross-process handoff fence. An atomic mkdir is shared by RPC launch and
//! the zmx shell wrapper, so even a late zmx create cannot start a second writer.
//! Unlike flock, it survives a coordinator crash. Unknown ownership is retained
//! (fail closed); stale known owners are removed only after their processes die.
use crate::{
    daemon::Config,
    registry::LaunchRecord,
    util::{Result, ctx},
};
use demi_protocol::ids::AgentId;
use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
use std::path::{Path, PathBuf};

pub(crate) fn dir(cfg: &Config, id: &AgentId) -> PathBuf {
    cfg.paths.agent_dir(id).join("writer")
}
fn gone(pid: i32) -> bool {
    pid > 0 && matches!(kill(Pid::from_raw(pid), None), Err(Errno::ESRCH))
}
fn clear(path: &Path) -> Result<()> {
    for file in ["owner", "pids"] {
        match std::fs::remove_file(path.join(file)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("writer fence: {e}")),
        }
    }
    std::fs::remove_dir(path).map_err(ctx("remove Demi writer fence"))
}

/// Does not delete unknown directories or infer death from zmx absence alone.
pub(crate) fn reap(cfg: &Config, id: &AgentId, launches: &[LaunchRecord]) -> Result<()> {
    let path = dir(cfg, id);
    if !path.exists() {
        return Ok(());
    }
    let owner = std::fs::read_to_string(path.join("owner")).unwrap_or_default();
    let safe = if owner.starts_with("rpc-") {
        launches.iter().any(|l| {
            owner == format!("rpc-{}", l.n)
                && (l.exit.as_ref().is_some_and(|e| e.get("code").is_some())
                    || l.child_pid.is_some_and(gone))
        })
    } else if owner.starts_with("attach-") {
        let pids = std::fs::read_to_string(path.join("pids")).unwrap_or_default();
        let pids: Vec<i32> = pids.lines().filter_map(|l| l.parse().ok()).collect();
        pids.len() == 2 && pids.into_iter().all(gone)
    } else {
        false
    };
    if safe {
        clear(&path)
    } else {
        Err(format!(
            "writer fence {} still owns the session (live or uncertain); refusing a second writer",
            path.display()
        ))
    }
}

pub(crate) fn claim_rpc(
    cfg: &Config,
    id: &AgentId,
    n: u32,
    launches: &[LaunchRecord],
) -> Result<()> {
    reap(cfg, id, launches)?;
    let path = dir(cfg, id);
    std::fs::create_dir(&path).map_err(ctx("claim writer fence"))?;
    std::fs::write(path.join("owner"), format!("rpc-{n}")).map_err(ctx("writer owner"))
}

pub(crate) fn release_rpc(cfg: &Config, id: &AgentId, n: u32) {
    let path = dir(cfg, id);
    if std::fs::read_to_string(path.join("owner")).ok().as_deref() == Some(&format!("rpc-{n}")) {
        let _ = clear(&path);
    }
}
