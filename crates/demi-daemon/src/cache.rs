//! Owned cache scopes (`DEMI_CACHE_DIR`).
//!
//! Managed generated data lives under the versioned `cache/scopes/v1` namespace.

pub(crate) mod fs;
pub(crate) mod witness;

use std::ffi::OsStr;
use std::os::fd::OwnedFd;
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
    let source = fs::open_dir_path(&source_root, false, None)?;
    let source_identity = fs::identity(&source)?;
    fs::verify_directory(&source, source_identity, "cache source root")?;

    let (mut record, root) = if let Some(record) = current {
        if record.kind != kind
            || record.source_root != source_root
            || record.source_identity != source_identity
            || record.leaf_name != leaf
        {
            return Err(format!(
                "cache scope {scope_id} source or path identity changed; refusing reuse"
            ));
        }
        let root = open_record_parent(&record)
            .map_err(|error| format!("cache scope {scope_id} refusing reuse: {error}"))?;
        (record, root)
    } else {
        let (root, base_identity) = open_scope_parent(&base_path, kind, None)?;
        let root_path = scope_root_path(&base_path, kind);
        let record = CacheScopeRecord {
            scope_id: scope_id.to_owned(),
            kind,
            base_path,
            base_identity,
            path: root_path.join(leaf),
            root_path,
            root_identity: fs::identity(&root)?,
            leaf_name: leaf.to_owned(),
            source_root,
            source_identity,
            leaf_identity: None,
            generation: None,
            state: CacheScopeState::Creating,
            pending_intent: None,
        };
        d.reg.begin_cache_scope(&record)?;
        (record, root)
    };

    let device = record.base_identity.device;
    let present = fs::entry_identity(&root, OsStr::new(leaf))?;
    let create = match record.state {
        CacheScopeState::PendingDelete => {
            return Err(format!(
                "cache scope {scope_id} has a pending delete; retry `demi repair cache prune {scope_id} --apply`"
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
        let (fd, identity) = fs::create_leaf(&root, OsStr::new(leaf), device)?;
        let token = crate::util::ulid();
        witness::create(&fd, &token)?;
        d.reg
            .finish_cache_scope_creation(scope_id, identity, &token)?;
        record.leaf_identity = Some(identity);
        record.generation = Some(token);
        record.state = CacheScopeState::Ready;
    }
    // Reopen by name even after creation so a detached descriptor cannot
    // authorize returning a substituted path to the launch.
    let leaf_fd = open_owned_leaf(&record, &root, leaf_identity(&record)?)?;
    let scratch = fs::open_private_child(&leaf_fd, OsStr::new("scratch"), device, true)?;
    let temp = fs::open_private_child(&leaf_fd, OsStr::new("tmp"), device, true)?;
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

/// Open the cache base and kind namespace. Only a new scope can provision
/// missing directories; a registered scope must match both recorded identities.
fn open_scope_parent(
    base_path: &Path,
    kind: CacheKind,
    record: Option<&CacheScopeRecord>,
) -> Result<(OwnedFd, fs::Identity)> {
    const IDENTITY_HINT: &str =
        "the original filesystem identity is required; a copied generation marker is not enough";
    let create = record.is_none();
    let base = fs::open_dir_path(base_path, create, None)?;
    fs::verify_cache_base(&base, "Demi cache root")?;
    let base_identity = fs::identity(&base)?;
    if let Some(record) = record
        && base_identity != record.base_identity
    {
        return Err(format!(
            "cache root identity changed for {}; {IDENTITY_HINT}",
            record.scope_id
        ));
    }
    let device = base_identity.device;
    let scopes = fs::open_private_child(&base, OsStr::new(SCOPES_DIR), device, create)?;
    let version = fs::open_private_child(&scopes, OsStr::new(NAMESPACE_VERSION), device, create)?;
    let root = fs::open_private_child(&version, OsStr::new(kind_dir(kind)), device, create)?;
    if let Some(record) = record
        && fs::identity(&root)? != record.root_identity
    {
        return Err(format!(
            "cache namespace {} identity changed; {IDENTITY_HINT}",
            kind_dir(kind)
        ));
    }
    Ok((root, base_identity))
}

fn scope_root_path(base: &Path, kind: CacheKind) -> PathBuf {
    base.join(SCOPES_DIR)
        .join(NAMESPACE_VERSION)
        .join(kind_dir(kind))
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
        || record.root_path != scope_root_path(&record.base_path, record.kind)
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

fn open_record_parent(record: &CacheScopeRecord) -> Result<OwnedFd> {
    validate_record(record)?;
    open_scope_parent(&record.base_path, record.kind, Some(record)).map(|(root, _)| root)
}

fn leaf_identity(record: &CacheScopeRecord) -> Result<fs::Identity> {
    record
        .leaf_identity
        .ok_or_else(|| format!("cache scope {} has no leaf identity", record.scope_id))
}

fn open_owned_leaf(
    record: &CacheScopeRecord,
    parent: &OwnedFd,
    identity: fs::Identity,
) -> Result<OwnedFd> {
    let leaf = fs::open_leaf(
        parent,
        OsStr::new(&record.leaf_name),
        record.base_identity.device,
        identity,
        "cache scope",
    )?;
    witness::verify(&leaf, scope_generation(record)?)?;
    Ok(leaf)
}

fn inspect_record(record: &CacheScopeRecord) -> Result<Option<u64>> {
    let parent = open_record_parent(record)?;
    let entry = fs::entry_identity(&parent, OsStr::new(&record.leaf_name))?;
    if record.state == CacheScopeState::Creating {
        return match entry {
            None => Ok(None),
            Some(_) => {
                Err("cache creation has an unproved leaf; refusing adoption or deletion".into())
            }
        };
    }
    let identity = leaf_identity(record)?;
    let Some((actual, is_dir)) = entry else {
        return Ok(None);
    };
    if actual != identity || !is_dir {
        return Err(format!(
            "cache scope {} leaf identity changed",
            record.scope_id
        ));
    }
    let leaf = open_owned_leaf(record, &parent, identity)?;
    fs::allocated_bytes(leaf, record.base_identity.device).map(Some)
}

fn entry_for_record(record: &CacheScopeRecord) -> CacheEntry {
    let (allocated_bytes, blockers) = match inspect_record(record) {
        Ok(bytes) => (bytes, Vec::new()),
        Err(error) => (None, vec![error]),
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
        add_inventory_blockers(d, record, entry, &configured_root)?;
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
        Some(d.repo_lock(&workspace.repo_key()).await)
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
    add_inventory_blockers(d, &record, &mut entry, &configured_cache_base(d)?)?;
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
    remove_scope(d, record, intent, "cache prune task").await?;
    entry.pending = false;
    Ok(CachePruneResult {
        entry,
        removed: true,
    })
}

fn add_inventory_blockers(
    d: &Daemon,
    record: &CacheScopeRecord,
    entry: &mut CacheEntry,
    configured_root: &Path,
) -> Result<()> {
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

const NO_PENDING_FORGET: &str =
    "no pending forget; only an explicit owner prune can delete this cache";

fn pending_forget(record: &CacheScopeRecord) -> bool {
    record.kind == CacheKind::Workspace
        && record.state == CacheScopeState::PendingDelete
        && record.pending_intent == Some(CacheDeleteIntent::WorkspaceForget)
}

/// A failed final registry write can follow a successful rmdir. Report the
/// exact retry only if still recorded; don't infer it from the filesystem.
pub(crate) fn forget_warning(
    d: &Daemon,
    workspace_id: &WorkspaceId,
    combined: bool,
    error: String,
) -> String {
    let scope_id = workspace_scope_id(workspace_id);
    let retry = if combined
        && let Ok(Some(record)) = d.reg.cache_scope(&scope_id)
        && pending_forget(&record)
    {
        "; cache deletion pending; once unblocked, retry removal with the source path still absent"
    } else {
        ""
    };
    format!(
        "cache cleanup incomplete: {error}{retry}; owner preview: `demi repair cache prune {scope_id}`"
    )
}

/// Called only after jj and the managed workspace directory have been
/// successfully forgotten while the caller holds that repository's gate.
/// No registry scope means no disposable cache to delete.
pub(crate) async fn forget(d: &Daemon, workspace_id: &WorkspaceId) -> Result<()> {
    let scope_id = workspace_scope_id(workspace_id);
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
    // A matching path alone cannot authorize a new intent under a copied
    // base or namespace. Leave Ready untouched on failure. Leaf failures
    // remain retryable: remove_record_path reopens the parent and verifies
    // the leaf and generation only after recording the intent.
    if record.state == CacheScopeState::Ready {
        open_record_parent(&record).map_err(|error| format!("{error}; {NO_PENDING_FORGET}"))?;
    }
    remove_scope(
        d,
        record,
        CacheDeleteIntent::WorkspaceForget,
        "workspace cache delete task",
    )
    .await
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
    if !pending_forget(&record) {
        return Err(NO_PENDING_FORGET.into());
    }
    let configured_root = configured_cache_base(d)?;
    if record.base_path != configured_root {
        return Err(format!(
            "workspace cache is recorded under historical root {}; current XDG cache root is {}; set XDG_CACHE_HOME back to retry",
            record.base_path.display(),
            configured_root.display()
        ));
    }
    remove_scope(
        d,
        record,
        CacheDeleteIntent::WorkspaceForget,
        "workspace cache retry task",
    )
    .await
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

/// Callers have already applied their own policy under the cache gate.
/// Persist a delete intent unless the row already has that exact intent.
/// A creation has no deletion authority and may only be retired if absent.
async fn remove_scope(
    d: &Daemon,
    record: CacheScopeRecord,
    intent: CacheDeleteIntent,
    delete_task: &'static str,
) -> Result<()> {
    let scope_id = record.scope_id.clone();
    let creating = record.state == CacheScopeState::Creating;
    let task = if creating {
        "cache creation proof task"
    } else {
        d.reg.begin_cache_scope_delete(&record, intent)?;
        delete_task
    };
    tokio::task::spawn_blocking(move || remove_record_path(&record))
        .await
        .map_err(crate::util::ctx(task))??;
    if creating {
        d.reg.abandon_cache_scope_creation(&scope_id)
    } else {
        d.reg.finish_cache_scope_delete(&scope_id, intent)
    }
}

/// The caller has persisted the exact delete intent for a proved scope.
/// That transition doesn't change the filesystem identities in its snapshot.
fn remove_record_path(record: &CacheScopeRecord) -> Result<()> {
    let parent = open_record_parent(record)?;
    if record.state == CacheScopeState::Creating {
        if fs::entry_identity(&parent, OsStr::new(&record.leaf_name))?.is_some() {
            return Err(format!(
                "cache scope {} has an unproved leaf; refusing deletion",
                record.scope_id
            ));
        }
        return Ok(());
    }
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

    fn creating_scope(dir: &Path) -> (CacheScopeRecord, OwnedFd) {
        let dir = dir.canonicalize().unwrap();
        let base_path = dir.join("cache");
        let kind = CacheKind::Workspace;
        let (root, base_identity) = open_scope_parent(&base_path, kind, None).unwrap();
        let root_path = scope_root_path(&base_path, kind);
        let record = CacheScopeRecord {
            scope_id: "workspace:test".into(),
            kind,
            base_path,
            base_identity,
            path: root_path.join("test"),
            root_path,
            root_identity: fs::identity(&root).unwrap(),
            leaf_name: "test".into(),
            source_root: dir.join("source"),
            source_identity: fs::Identity {
                device: 1,
                inode: 1,
            },
            leaf_identity: None,
            generation: None,
            state: CacheScopeState::Creating,
            pending_intent: None,
        };
        (record, root)
    }

    #[test]
    fn retire_creation_requires_an_absent_leaf_under_the_pinned_namespace() {
        let tmp = tempfile::tempdir().unwrap();
        let (record, root) = creating_scope(tmp.path());
        assert_eq!(inspect_record(&record).unwrap(), None);
        remove_record_path(&record).unwrap();

        fs::create_leaf(&root, OsStr::new("test"), record.base_identity.device).unwrap();
        assert!(
            inspect_record(&record)
                .unwrap_err()
                .contains("unproved leaf")
        );
        assert!(
            remove_record_path(&record)
                .unwrap_err()
                .contains("unproved leaf")
        );
        assert!(record.path.is_dir());

        // An absent leaf under a replacement namespace proves nothing.
        std::fs::rename(
            &record.root_path,
            record.root_path.with_extension("original"),
        )
        .unwrap();
        open_scope_parent(&record.base_path, record.kind, None).unwrap();
        assert!(!record.path.exists());
        for error in [
            inspect_record(&record).unwrap_err(),
            remove_record_path(&record).unwrap_err(),
        ] {
            assert!(
                error.contains("namespace workspace identity changed"),
                "{error}"
            );
        }
    }

    #[test]
    fn pending_delete_retry_and_retirement_require_the_same_intent() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = crate::registry::Registry::open(&tmp.path().join("registry.db")).unwrap();
        let (record, root) = creating_scope(tmp.path());
        let id = &record.scope_id;
        reg.begin_cache_scope(&record).unwrap();
        let (fd, identity) =
            fs::create_leaf(&root, OsStr::new("test"), record.base_identity.device).unwrap();
        let token = crate::util::ulid();
        witness::create(&fd, &token).unwrap();
        reg.finish_cache_scope_creation(id, identity, &token)
            .unwrap();

        let prune = CacheDeleteIntent::ExplicitPrune;
        let forget = CacheDeleteIntent::WorkspaceForget;
        let ready = reg.cache_scope(id).unwrap().unwrap();
        reg.begin_cache_scope_delete(&ready, prune).unwrap();
        // Even a previously valid Ready snapshot cannot now overwrite it.
        assert!(reg.begin_cache_scope_delete(&ready, forget).is_err());
        let pending = reg.cache_scope(id).unwrap().unwrap();
        assert_eq!(pending.state, CacheScopeState::PendingDelete);
        assert_eq!(pending.pending_intent, Some(prune));
        assert!(
            reg.begin_cache_scope_delete(&pending, forget)
                .unwrap_err()
                .contains("different pending delete intent")
        );
        assert!(reg.finish_cache_scope_delete(id, forget).is_err());
        assert!(record.path.is_dir());

        reg.begin_cache_scope_delete(&pending, prune).unwrap();
        remove_record_path(&pending).unwrap();
        reg.finish_cache_scope_delete(id, prune).unwrap();
        assert!(!record.path.exists());
        assert!(reg.cache_scope(id).unwrap().is_none());
    }
}
