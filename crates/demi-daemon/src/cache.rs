//! Agents' cache directories (`DEMI_CACHE_DIR`, DESIGN §4) and the places
//! `[launch] env` templates expand against (§10). Demi knows nothing about
//! what agents put there; it only gives each workspace one directory outside
//! its working copy, so jj never snapshots build outputs.

use std::path::{Path, PathBuf};

use demi_protocol::agent::Role;
use demi_protocol::ids::WorkspaceId;

use crate::config::Places;
use crate::daemon::Daemon;
use crate::registry::{AgentRecord, WorkspaceRecord};
use crate::util::{Result, canonicalize_or_keep};

/// Where an agent's launch is placed:
/// - in a Demi workspace (a member, or a cwd inside one): the workspace's
///   cache `cache/ws/<workspace id>`, shared by every agent there;
/// - elsewhere inside a jj repository (shared mode in the owner's checkout):
///   `cache/repo/<repo slug>`, shared by that repository's shared agents;
/// - the director, or a cwd in no jj repository: no cache directory.
///
/// The cache directory is created (0700) before it is returned.
pub(crate) fn places(d: &Daemon, rec: &AgentRecord) -> Result<Places> {
    if rec.role == Role::Director {
        return Ok(Places::default());
    }
    let ws = launch_workspace(d, rec)?;
    let places = if let Some(ws) = ws {
        Places {
            cache: crate::workspace::cache_dir(&d.cfg.paths.workspace_caches(), &ws.id.0),
            workspace: Some(ws.path),
            repo: Some(ws.repo_root),
        }
    } else if let Some(repo) = jj_root(&rec.cwd) {
        Places {
            cache: Some(
                d.cfg
                    .paths
                    .repo_caches()
                    .join(crate::workspace::repo_slug(&repo)),
            ),
            workspace: None,
            repo: Some(repo),
        }
    } else {
        Places::default()
    };
    if let Some(cache) = &places.cache {
        crate::util::private_dirs(cache)?;
    }
    Ok(places)
}

pub(crate) fn launch_workspace(d: &Daemon, rec: &AgentRecord) -> Result<Option<WorkspaceRecord>> {
    match &rec.workspace_id {
        Some(id) => d
            .reg
            .workspace(id)?
            .map(Some)
            .ok_or_else(|| format!("unknown workspace {id}")),
        None => containing_workspace(d, &rec.cwd),
    }
}

/// The Demi workspace whose directory (`workspaces/<repo slug>/<id>`)
/// contains `cwd`, canonical aliases included.
fn containing_workspace(d: &Daemon, cwd: &Path) -> Result<Option<WorkspaceRecord>> {
    let root = d.cfg.paths.workspaces();
    let (cwd, root) = (canonicalize_or_keep(cwd), canonicalize_or_keep(&root));
    let Some(id) = cwd
        .strip_prefix(&root)
        .ok()
        .and_then(|rest| rest.components().nth(1))
        .and_then(|c| c.as_os_str().to_str())
    else {
        return Ok(None);
    };
    Ok(d.reg
        .workspace(&WorkspaceId(id.to_owned()))?
        .filter(|ws| cwd.starts_with(canonicalize_or_keep(&ws.path))))
}

/// The nearest ancestor of `cwd` (canonical) holding a `.jj` directory.
fn jj_root(cwd: &Path) -> Option<PathBuf> {
    let cwd = std::fs::canonicalize(cwd).ok()?;
    cwd.ancestors()
        .find(|dir| dir.join(".jj").is_dir())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jj_root_is_the_nearest_jj_ancestor() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(repo.join(".jj")).unwrap();
        std::fs::create_dir_all(repo.join("src/deep")).unwrap();
        let repo = std::fs::canonicalize(repo).unwrap();
        assert_eq!(jj_root(&repo.join("src/deep")), Some(repo.clone()));
        assert_eq!(jj_root(&repo), Some(repo));
        assert_eq!(jj_root(&temp.path().join("missing")), None);
    }
}
