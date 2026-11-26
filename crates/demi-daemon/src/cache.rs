//! Owned cache scopes (`DEMI_CACHE_DIR`, DESIGN §4).
//!
//! Managed generated data lives under the versioned `cache/scopes/v1` namespace.

pub(crate) mod fs;
mod witness;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use demi_protocol::agent::Role;
use demi_protocol::cache::{CacheEntry, CacheKind, CacheListResult, CachePruneResult};
use demi_protocol::ids::WorkspaceId;

use crate::config::Places;
use crate::daemon::Daemon;
use crate::registry::{
    AgentRecord, CacheDeleteIntent, CacheScopeRecord, CacheScopeState, WorkspaceRecord,
};
use crate::util::{Result, canonicalize_or_keep};

pub(crate) const SCOPES_DIR: &str = "scopes";
const NAMESPACE_VERSION: &str = "v1";

/// Where an agent's launch is placed:
/// - a registered workspace member uses `cache/scopes/v1/workspace/<id>`;
/// - any other agent in a jj checkout uses
///   `cache/scopes/v1/checkout/<path-hash>`;
/// - a director or a cwd in no jj repository has no cache.
///
/// Each cache is created with mode 0700 and its source, namespace and leaf
/// identities are independently pinned in the registry. A cwd by itself does
/// not grant membership in a managed workspace.
pub(crate) async fn places(d: &Daemon, rec: &AgentRecord) -> Result<Places> {
    if rec.role == Role::Director {
        return Ok(Places::default());
    }
    let workspace = launch_workspace(d, rec)?;
    let (kind, scope_id, leaf, source_root, workspace_path, repo) = if let Some(ws) = workspace {
        if !ws.state.is_active() {
            return Err(format!("agent workspace is {}", ws.state));
        }
        let leaf = valid_leaf(&ws.id.0)?;
        (
            CacheKind::Workspace,
            format!("workspace:{}", ws.id.0),
            leaf,
            ws.path.clone(),
            Some(ws.path),
            Some(ws.repo_root),
        )
    } else if let Some(root) = jj_root(&rec.cwd) {
        let source_root =
            std::fs::canonicalize(&root).map_err(crate::util::ctx("canonical checkout root"))?;
        let key = checkout_key(&source_root);
        (
            CacheKind::Checkout,
            format!("checkout:{key}"),
            key,
            source_root.clone(),
            None,
            Some(source_root),
        )
    } else {
        return Ok(Places::default());
    };

    // Managed callers have already acquired the repository gate before
    // entering this cache gate (repo -> cache is the one lock order).
    let _cache_guard = d.cache_gate.lock().await;
    let cache = ensure_scope(d, kind, &scope_id, &leaf, &source_root)?;
    Ok(Places {
        cache: Some(cache),
        workspace: workspace_path,
        repo,
    })
}

pub(crate) fn launch_workspace(d: &Daemon, rec: &AgentRecord) -> Result<Option<WorkspaceRecord>> {
    match &rec.workspace_id {
        Some(id) => d
            .reg
            .workspace(id)?
            .map(Some)
            .ok_or_else(|| format!("unknown workspace {id}")),
        // A cwd is not a workspace grant. In particular, a legacy shared
        // record pointed at a managed directory must not relaunch there.
        None => {
            let root = d.cfg.paths.workspaces();
            if rec.cwd.starts_with(&root)
                || canonicalize_or_keep(&rec.cwd).starts_with(canonicalize_or_keep(&root))
            {
                return Err(
                    "missing workspace membership for managed cwd; dispatch with join".into(),
                );
            }
            Ok(None)
        }
    }
}

fn ensure_scope(
    d: &Daemon,
    kind: CacheKind,
    scope_id: &str,
    leaf: &str,
    source_root: &Path,
) -> Result<PathBuf> {
    validate_scope_name(kind, scope_id, leaf)?;
    let base_path = configured_cache_base(d)?;
    let source_root = fs::canonical_with_missing(source_root)?;
    reject_cache_source_overlap(&base_path, &source_root)?;
    let current = d.reg.cache_scope(scope_id)?;
    if let Some(record) = &current
        && record.base_path != base_path
    {
        return Err(format!(
            "cache scope {scope_id} is recorded under historical root {}; current XDG cache root is {}; refusing reuse",
            record.base_path.display(),
            base_path.display()
        ));
    }
    let base = fs::open_dir_path(&base_path, current.is_none(), None)?;
    fs::verify_cache_base(&base, "Demi cache root")?;
    let base_identity = fs::identity(&base)?;
    let source = fs::open_dir_path(&source_root, false, None)?;
    let source_identity = fs::identity(&source)?;
    fs::verify_directory(&source, source_identity, "cache source root")?;

    let scope_path = base_path
        .join(SCOPES_DIR)
        .join(NAMESPACE_VERSION)
        .join(kind_dir(kind))
        .join(leaf);
    let root = if let Some(record) = &current {
        validate_record(record)?;
        if record.kind != kind
            || record.base_path != base_path
            || record.base_identity != base_identity
            || record.source_root != source_root
            || record.source_identity != source_identity
            || record.path != scope_path
            || record.leaf_name != leaf
        {
            return Err(format!(
                "cache scope {scope_id} source or path identity changed; refusing reuse"
            ));
        }
        open_scope_root(
            &base,
            kind,
            base_identity.device,
            false,
            Some(record.root_identity),
        )?
    } else {
        open_scope_root(&base, kind, base_identity.device, true, None)?
    };
    let root_identity = fs::identity(&root)?;
    let root_path = base_path
        .join(SCOPES_DIR)
        .join(NAMESPACE_VERSION)
        .join(kind_dir(kind));

    let mut record = if let Some(record) = current {
        if record.root_path != root_path || record.root_identity != root_identity {
            return Err(format!(
                "cache scope {scope_id} namespace identity changed; refusing reuse"
            ));
        }
        record
    } else {
        let record = CacheScopeRecord {
            scope_id: scope_id.to_owned(),
            kind,
            base_path,
            base_identity,
            root_path,
            root_identity,
            path: scope_path,
            leaf_name: leaf.to_owned(),
            source_root,
            source_identity,
            leaf_identity: None,
            generation: None,
            state: CacheScopeState::Creating,
            pending_intent: None,
        };
        d.reg.begin_cache_scope(&record)?;
        record
    };

    let present = fs::entry_identity(&root, OsStr::new(leaf))?;
    let create = match record.state {
        CacheScopeState::PendingDelete => {
            return Err(format!(
                "cache scope {scope_id} has a pending delete; retry `demi cache prune {scope_id} --apply`"
            ));
        }
        CacheScopeState::Creating => {
            if present.is_some() {
                return Err(format!(
                    "cache scope {scope_id} has an unproved directory; refusing adoption"
                ));
            }
            true
        }
        CacheScopeState::Ready if present.is_none() => {
            d.reg.begin_cache_scope_recreate(scope_id)?;
            true
        }
        CacheScopeState::Ready => false,
    };
    if create {
        let (fd, identity) = fs::create_leaf(&root, OsStr::new(leaf), base_identity.device)?;
        let token = crate::util::ulid();
        witness::create(&fd, &token)?;
        d.reg
            .finish_cache_scope_creation(scope_id, identity, &token)?;
        record.leaf_identity = Some(identity);
        record.generation = Some(token);
        record.state = CacheScopeState::Ready;
    }
    let leaf_identity = record
        .leaf_identity
        .ok_or_else(|| format!("cache scope {scope_id} has no leaf identity"))?;
    let leaf_fd = fs::open_leaf(
        &root,
        OsStr::new(leaf),
        base_identity.device,
        leaf_identity,
        "cache scope",
    )?;
    witness::verify(&leaf_fd, scope_generation(&record)?)?;
    let scratch =
        fs::open_private_child(&leaf_fd, OsStr::new("scratch"), base_identity.device, true)?;
    let temp = fs::open_private_child(&leaf_fd, OsStr::new("tmp"), base_identity.device, true)?;
    let leaf_id = fs::identity(&leaf_fd)?;
    let scratch_id = fs::identity(&scratch)?;
    let temp_id = fs::identity(&temp)?;
    if scratch_id == temp_id || scratch_id == leaf_id || temp_id == leaf_id {
        return Err(format!(
            "cache scope {scope_id} scratch/tmp identity aliases another directory"
        ));
    }
    Ok(record.path)
}

fn open_scope_root(
    base: &impl std::os::fd::AsFd,
    kind: CacheKind,
    device: u64,
    create: bool,
    expected: Option<fs::Identity>,
) -> Result<std::os::fd::OwnedFd> {
    let scopes = fs::open_private_child(base, OsStr::new(SCOPES_DIR), device, create)?;
    let version = fs::open_private_child(&scopes, OsStr::new(NAMESPACE_VERSION), device, create)?;
    let root = fs::open_private_child(&version, OsStr::new(kind_dir(kind)), device, create)?;
    let actual = fs::identity(&root)?;
    if expected.is_some_and(|expected| actual != expected) {
        return Err(format!(
            "cache namespace {} identity changed; refusing access",
            kind_dir(kind)
        ));
    }
    Ok(root)
}

fn workspace_scope_id(workspace: &WorkspaceId) -> String {
    format!("workspace:{}", workspace.0)
}

fn validate_scope_name(kind: CacheKind, scope_id: &str, leaf: &str) -> Result<()> {
    valid_leaf(leaf)?;
    let expected = match kind {
        CacheKind::Workspace => format!("workspace:{leaf}"),
        CacheKind::Checkout => format!("checkout:{leaf}"),
    };
    if scope_id != expected || kind == CacheKind::Checkout && !is_lower_hex_16(leaf) {
        return Err(format!("invalid {kind:?} cache scope id {scope_id:?}"));
    }
    Ok(())
}

fn validate_record(record: &CacheScopeRecord) -> Result<()> {
    validate_scope_name(record.kind, &record.scope_id, &record.leaf_name)?;
    if !record.base_path.is_absolute()
        || !record.root_path.is_absolute()
        || !record.path.is_absolute()
        || !record.source_root.is_absolute()
        || record.root_path
            != record
                .base_path
                .join(SCOPES_DIR)
                .join(NAMESPACE_VERSION)
                .join(kind_dir(record.kind))
        || record.path != record.root_path.join(&record.leaf_name)
    {
        return Err(format!(
            "cache scope {} has an invalid recorded path",
            record.scope_id
        ));
    }
    reject_cache_source_overlap(&record.base_path, &record.source_root)?;
    if (record.state == CacheScopeState::PendingDelete) != record.pending_intent.is_some()
        || record.generation.is_some() != record.leaf_identity.is_some()
        || record.state == CacheScopeState::Ready && record.leaf_identity.is_none()
        || record.state == CacheScopeState::Creating
            && (record.leaf_identity.is_some() || record.pending_intent.is_some())
    {
        return Err(format!(
            "cache scope {} has inconsistent ownership state",
            record.scope_id
        ));
    }
    Ok(())
}

fn valid_leaf(leaf: &str) -> Result<String> {
    let mut components = Path::new(leaf).components();
    if leaf.is_empty()
        || !matches!(components.next(), Some(std::path::Component::Normal(name)) if name == leaf)
        || components.next().is_some()
        || leaf
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b'\\')
    {
        return Err(format!("invalid cache scope directory {leaf:?}"));
    }
    Ok(leaf.to_owned())
}

fn kind_dir(kind: CacheKind) -> &'static str {
    match kind {
        CacheKind::Workspace => "workspace",
        CacheKind::Checkout => "checkout",
    }
}

fn is_lower_hex_16(value: &str) -> bool {
    value.len() == 16
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn checkout_key(path: &Path) -> String {
    let hash = path
        .as_os_str()
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    format!("{hash:016x}")
}

/// The nearest ancestor of `cwd` (canonical) holding a `.jj` directory.
fn jj_root(cwd: &Path) -> Option<PathBuf> {
    let cwd = std::fs::canonicalize(cwd).ok()?;
    cwd.ancestors()
        .find(|dir| dir.join(".jj").is_dir())
        .map(Path::to_path_buf)
}

fn configured_cache_base(d: &Daemon) -> Result<PathBuf> {
    let configured = &d.cfg.paths.cache;
    let name = configured
        .file_name()
        .ok_or_else(|| format!("invalid XDG cache root {}", configured.display()))?;
    let parent = configured
        .parent()
        .ok_or_else(|| format!("invalid XDG cache root {}", configured.display()))?;
    // The XDG parent is user configuration. Resolve that trusted parent, but
    // keep the app-owned `demi` leaf lexical so open_dir_path can reject a
    // symlink or substitution at that exact boundary.
    Ok(fs::canonical_with_missing(parent)?.join(name))
}

fn reject_cache_source_overlap(base: &Path, source: &Path) -> Result<()> {
    if base.starts_with(source) || source.starts_with(base) {
        return Err(format!(
            "Demi cache root {} overlaps source root {}; choose an XDG cache directory outside the source",
            base.display(),
            source.display()
        ));
    }
    if let Some(repo) = base
        .ancestors()
        .find(|ancestor| ancestor.join(".jj").is_dir())
    {
        return Err(format!(
            "Demi cache root {} is inside jj checkout {}; choose an XDG cache directory outside jj workspaces",
            base.display(),
            repo.display()
        ));
    }
    Ok(())
}

fn open_record_parent(record: &CacheScopeRecord) -> Result<std::os::fd::OwnedFd> {
    validate_record(record)?;
    let base = fs::open_dir_path(&record.base_path, false, None)?;
    fs::verify_cache_base(&base, "Demi cache root")?;
    if fs::identity(&base)? != record.base_identity {
        return Err(format!(
            "cache root identity changed for {}",
            record.scope_id
        ));
    }
    let root = open_scope_root(
        &base,
        record.kind,
        record.base_identity.device,
        false,
        Some(record.root_identity),
    )?;
    if fs::identity(&root)? != record.root_identity {
        return Err(format!(
            "cache namespace identity changed for {}",
            record.scope_id
        ));
    }
    Ok(root)
}

fn entry_for_record(record: &CacheScopeRecord) -> CacheEntry {
    let mut blockers = Vec::new();
    let allocated_bytes = match record.state {
        CacheScopeState::Creating => match open_record_parent(record)
            .and_then(|parent| fs::entry_identity(&parent, OsStr::new(&record.leaf_name)))
        {
            Ok(None) => None,
            Ok(Some(_)) => {
                blockers.push(
                    "cache creation has an unproved leaf; refusing adoption or deletion".into(),
                );
                None
            }
            Err(error) => {
                blockers.push(error);
                None
            }
        },
        CacheScopeState::Ready | CacheScopeState::PendingDelete => match record
            .leaf_identity
            .ok_or_else(|| format!("cache scope {} has no leaf identity", record.scope_id))
            .and_then(|identity| {
                let parent = open_record_parent(record)?;
                let Some((actual, is_dir)) =
                    fs::entry_identity(&parent, OsStr::new(&record.leaf_name))?
                else {
                    return Ok(None);
                };
                if actual != identity || !is_dir {
                    return Err(format!(
                        "cache scope {} leaf identity changed",
                        record.scope_id
                    ));
                }
                let leaf = fs::open_leaf(
                    &parent,
                    OsStr::new(&record.leaf_name),
                    record.base_identity.device,
                    identity,
                    "cache scope",
                )?;
                witness::verify(&leaf, scope_generation(record)?)?;
                fs::allocated_bytes(leaf, record.base_identity.device).map(Some)
            }) {
            Ok(allocated) => allocated,
            Err(error) => {
                blockers.push(error);
                None
            }
        },
    };
    CacheEntry {
        scope_id: record.scope_id.clone(),
        path: record.path.clone(),
        source_root: record.source_root.clone(),
        kind: record.kind,
        allocated_bytes,
        blockers,
        pending: record.state == CacheScopeState::PendingDelete,
    }
}

/// Owner-facing inventory of registered cache scopes.
pub(crate) async fn list(d: &Daemon) -> Result<CacheListResult> {
    let _cache_guard = d.cache_gate.lock().await;
    let records = d.reg.cache_scopes()?;
    let fs_records = records.clone();
    let mut entries = tokio::task::spawn_blocking(move || {
        fs_records.iter().map(entry_for_record).collect::<Vec<_>>()
    })
    .await
    .map_err(crate::util::ctx("cache inventory task"))?;
    let configured_root = configured_cache_base(d)?;
    for (record, entry) in records.iter().zip(&mut entries) {
        if record.base_path != configured_root {
            entry.blockers.push(format!(
                "recorded under historical cache root {}; current XDG cache root is {}",
                record.base_path.display(),
                configured_root.display()
            ));
        }
        entry.blockers.extend(cache_claim_blockers(d, record)?);
        entry.blockers.sort();
        entry.blockers.dedup();
    }
    Ok(CacheListResult { entries })
}

/// Preview or apply one named prune. Workspace pruning follows the existing
/// repository gate before cache_gate and uses `workspace_users` (including
/// writer-proof checks); checkout caches require no registered user claims,
/// including dormant and queued agents.
pub(crate) async fn prune(d: &Daemon, scope_id: &str, apply: bool) -> Result<CachePruneResult> {
    let initial = d
        .reg
        .cache_scope(scope_id)?
        .ok_or_else(|| format!("unknown cache scope {scope_id}"))?;
    validate_record(&initial)?;
    let _repo_guard = if initial.kind == CacheKind::Workspace {
        let workspace_id = workspace_id_for_scope(&initial)?;
        let workspace = d
            .reg
            .workspace(&workspace_id)?
            .ok_or_else(|| format!("workspace metadata missing for cache scope {scope_id}"))?;
        Some(d.repo_lock(&workspace.repo_root).await)
    } else {
        None
    };
    let _cache_guard = d.cache_gate.lock().await;
    let record = d
        .reg
        .cache_scope(scope_id)?
        .ok_or_else(|| format!("unknown cache scope {scope_id}"))?;
    validate_record(&record)?;
    let record_for_fs = record.clone();
    let mut entry = tokio::task::spawn_blocking(move || entry_for_record(&record_for_fs))
        .await
        .map_err(crate::util::ctx("cache inspection task"))?;
    let configured_root = configured_cache_base(d)?;
    if record.base_path != configured_root {
        entry.blockers.push(format!(
            "recorded under historical cache root {}; current XDG cache root is {}",
            record.base_path.display(),
            configured_root.display()
        ));
    }
    entry.blockers.extend(cache_claim_blockers(d, &record)?);
    entry.blockers.sort();
    entry.blockers.dedup();
    if !apply {
        return Ok(CachePruneResult {
            entry,
            removed: false,
        });
    }
    if !entry.blockers.is_empty() {
        return Err(format!(
            "cache scope {scope_id} cannot be pruned: {}",
            entry.blockers.join("; ")
        ));
    }
    if record.state == CacheScopeState::Creating {
        let scope_for_fs = record.clone();
        tokio::task::spawn_blocking(move || prove_creation_leaf_absent(&scope_for_fs))
            .await
            .map_err(crate::util::ctx("cache creation proof task"))??;
        d.reg.abandon_cache_scope_creation(scope_id)?;
        entry.pending = false;
        return Ok(CachePruneResult {
            entry,
            removed: true,
        });
    }
    let intent = match record.pending_intent {
        Some(CacheDeleteIntent::WorkspaceForget) => {
            let workspace_id = workspace_id_for_scope(&record)?;
            let workspace = d
                .reg
                .workspace(&workspace_id)?
                .ok_or_else(|| format!("workspace metadata missing for cache scope {scope_id}"))?;
            if workspace.state != crate::registry::WorkspaceState::Forgotten {
                return Err(format!(
                    "workspace-forget cache intent for {scope_id} can be retried only for a forgotten workspace"
                ));
            }
            CacheDeleteIntent::WorkspaceForget
        }
        _ => CacheDeleteIntent::ExplicitPrune,
    };
    let pending = d.reg.begin_cache_scope_delete(scope_id, intent)?;
    let pending_for_fs = pending.clone();
    tokio::task::spawn_blocking(move || delete_record_path(&pending_for_fs))
        .await
        .map_err(crate::util::ctx("cache prune task"))??;
    d.reg.finish_cache_scope_delete(scope_id, intent)?;
    entry.pending = false;
    Ok(CachePruneResult {
        entry,
        removed: true,
    })
}

fn prove_creation_leaf_absent(record: &CacheScopeRecord) -> Result<()> {
    validate_record(record)?;
    if record.state != CacheScopeState::Creating || record.leaf_identity.is_some() {
        return Err(format!(
            "cache scope {} is not an unproved creation",
            record.scope_id
        ));
    }
    let parent = open_record_parent(record)?;
    if fs::entry_identity(&parent, OsStr::new(&record.leaf_name))?.is_some() {
        return Err(format!(
            "cache scope {} has an unproved leaf; refusing deletion",
            record.scope_id
        ));
    }
    Ok(())
}

fn cache_claim_blockers(d: &Daemon, record: &CacheScopeRecord) -> Result<Vec<String>> {
    match record.kind {
        CacheKind::Workspace => {
            let workspace_id = workspace_id_for_scope(record)?;
            let Some(workspace) = d.reg.workspace(&workspace_id)? else {
                return Ok(vec![
                    "workspace metadata is missing; cannot prove cache users".into(),
                ]);
            };
            Ok(d.workspace_users(&workspace, None, false)?
                .into_iter()
                .map(|name| format!("workspace is still used by agent {name}"))
                .collect())
        }
        CacheKind::Checkout => {
            let mut users = Vec::new();
            for agent in d.reg.agents()? {
                if agent.workspace_id.is_some() {
                    continue;
                }
                if cwd_claims_checkout(&agent, &record.source_root) {
                    users.push(agent.name);
                }
            }
            users.sort();
            users.dedup();
            Ok(users
                .into_iter()
                .map(|name| format!("checkout is still claimed by agent {name}"))
                .collect())
        }
    }
}

fn cwd_claims_checkout(agent: &AgentRecord, checkout_root: &Path) -> bool {
    agent.cwd.starts_with(checkout_root)
        || std::fs::canonicalize(&agent.cwd).is_ok_and(|cwd| cwd.starts_with(checkout_root))
}

fn workspace_id_for_scope(record: &CacheScopeRecord) -> Result<WorkspaceId> {
    let Some(id) = record.scope_id.strip_prefix("workspace:") else {
        return Err(format!("invalid workspace cache scope {}", record.scope_id));
    };
    if record.kind != CacheKind::Workspace || id != record.leaf_name {
        return Err(format!("invalid workspace cache scope {}", record.scope_id));
    }
    Ok(WorkspaceId(id.to_owned()))
}

/// Called only after jj and the managed workspace directory have been
/// successfully forgotten while the caller holds that repository's gate.
/// No registry scope means no disposable cache to delete.
pub(crate) async fn forget(d: &Daemon, workspace_id: &WorkspaceId) -> Result<()> {
    let scope_id = workspace_scope_id(workspace_id);
    if d.reg.cache_scope(&scope_id)?.is_none() {
        return Ok(());
    }
    let _cache_guard = d.cache_gate.lock().await;
    let Some(record) = d.reg.cache_scope(&scope_id)? else {
        return Ok(());
    };
    validate_record(&record)?;
    if record.kind != CacheKind::Workspace || workspace_id_for_scope(&record)? != *workspace_id {
        return Err(format!(
            "workspace cache scope identity changed for {workspace_id}"
        ));
    }
    let configured_root = configured_cache_base(d)?;
    if record.base_path != configured_root {
        return Err(format!(
            "workspace cache is recorded under historical root {}; current XDG cache root is {}; refusing deletion",
            record.base_path.display(),
            configured_root.display()
        ));
    }
    let workspace = d
        .reg
        .workspace(workspace_id)?
        .ok_or_else(|| format!("workspace metadata missing for cache scope {scope_id}"))?;
    if workspace.state != crate::registry::WorkspaceState::Forgotten
        || !source_path_is_absent(&workspace.path)?
    {
        return Err(format!(
            "workspace {workspace_id} has not been verified forgotten and removed; cache retained"
        ));
    }
    if record.state == CacheScopeState::Creating {
        let pending = record.clone();
        tokio::task::spawn_blocking(move || prove_creation_leaf_absent(&pending))
            .await
            .map_err(crate::util::ctx("cache creation proof task"))??;
        return d.reg.abandon_cache_scope_creation(&scope_id);
    }
    let pending = d
        .reg
        .begin_cache_scope_delete(&scope_id, CacheDeleteIntent::WorkspaceForget)?;
    let pending_for_fs = pending.clone();
    tokio::task::spawn_blocking(move || delete_record_path(&pending_for_fs))
        .await
        .map_err(crate::util::ctx("workspace cache delete task"))??;
    d.reg
        .finish_cache_scope_delete(&scope_id, CacheDeleteIntent::WorkspaceForget)
}

/// Retry a previously persisted workspace-forget cache deletion. This does
/// not invoke jj or otherwise touch the source; only the exact pending intent
/// created after a verified source destruction is eligible.
pub(crate) async fn retry_forget(d: &Daemon, workspace_id: &WorkspaceId) -> Result<()> {
    // The caller already holds the repository gate, checked source absence
    // and ran the full user check (excluding the creator being removed).
    let scope_id = workspace_scope_id(workspace_id);
    let _cache_guard = d.cache_gate.lock().await;
    let Some(record) = d.reg.cache_scope(&scope_id)? else {
        return Ok(());
    };
    validate_record(&record)?;
    if record.kind != CacheKind::Workspace
        || record.state != CacheScopeState::PendingDelete
        || record.pending_intent != Some(CacheDeleteIntent::WorkspaceForget)
    {
        return Err(format!(
            "workspace cache scope {scope_id} has no verified pending forget; use `demi cache prune {scope_id} --apply`"
        ));
    }
    let configured_root = configured_cache_base(d)?;
    if record.base_path != configured_root {
        return Err(format!(
            "workspace cache is recorded under historical root {}; current XDG cache root is {}; set XDG_CACHE_HOME back to retry",
            record.base_path.display(),
            configured_root.display()
        ));
    }
    tokio::task::spawn_blocking(move || delete_record_path(&record))
        .await
        .map_err(crate::util::ctx("workspace cache retry task"))??;
    d.reg
        .finish_cache_scope_delete(&scope_id, CacheDeleteIntent::WorkspaceForget)
}

fn source_path_is_absent(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(true)
        }
        Err(error) => Err(format!(
            "check forgotten workspace {}: {error}",
            path.display()
        )),
    }
}

fn delete_record_path(record: &CacheScopeRecord) -> Result<()> {
    validate_record(record)?;
    if record.state != CacheScopeState::PendingDelete || record.pending_intent.is_none() {
        return Err(format!(
            "cache scope {} has no pending delete intent",
            record.scope_id
        ));
    }
    let parent = open_record_parent(record)?;
    let leaf = record.leaf_identity.ok_or_else(|| {
        format!(
            "cache scope {} has no recorded leaf identity",
            record.scope_id
        )
    })?;
    fs::remove_leaf(
        &parent,
        OsStr::new(&record.leaf_name),
        leaf,
        record.base_identity.device,
        scope_generation(record)?,
    )
    .map_err(|error| format!("{}: {error}", record.path.display()))
}

fn scope_generation(record: &CacheScopeRecord) -> Result<&str> {
    record
        .generation
        .as_deref()
        .filter(|s| {
            s.len() == 26
                && s.bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        })
        .ok_or_else(|| {
            format!(
                "cache scope {} has no valid ownership witness",
                record.scope_id
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkout_scope_ids_are_stable_and_path_component_safe() {
        let one = Path::new("/tmp/project-a");
        let two = Path::new("/tmp/project-b");
        let key = checkout_key(one);
        assert_eq!(key.len(), 16);
        assert!(is_lower_hex_16(&key));
        assert_ne!(key, checkout_key(two));
        validate_scope_name(CacheKind::Checkout, &format!("checkout:{key}"), &key).unwrap();
        assert!(validate_scope_name(CacheKind::Checkout, "checkout:../x", "../x").is_err());
    }

    #[test]
    fn managed_scope_ids_never_allow_path_components() {
        assert!(valid_leaf("01ABC").is_ok());
        for bad in ["", ".", "..", "a/b", "a\\b", "../../target"] {
            assert!(valid_leaf(bad).is_err(), "{bad:?}");
        }
        assert!(
            validate_scope_name(CacheKind::Workspace, "workspace:../target", "../target").is_err()
        );
    }
}
