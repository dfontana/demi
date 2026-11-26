//! Durable ownership and exact pending intent for Demi-managed cache scopes.

use std::path::PathBuf;

use demi_protocol::cache::CacheKind;
use rusqlite::types::Type;
use rusqlite::{OptionalExtension, Row, params};

use super::{Registry, TxError, now_epoch_ms};
use crate::cache::fs::Identity;
use crate::util::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheScopeState {
    Creating,
    Ready,
    PendingDelete,
}

impl CacheScopeState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Ready => "ready",
            Self::PendingDelete => "pending-delete",
        }
    }

    fn parse(value: &str, scope_id: &str) -> rusqlite::Result<Self> {
        match value {
            "creating" => Ok(Self::Creating),
            "ready" => Ok(Self::Ready),
            "pending-delete" => Ok(Self::PendingDelete),
            other => Err(rusqlite::Error::FromSqlConversionFailure(
                0,
                Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("cache scope {scope_id} has invalid state {other:?}"),
                )),
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheDeleteIntent {
    ExplicitPrune,
    WorkspaceForget,
}

impl CacheDeleteIntent {
    fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitPrune => "explicit-prune",
            Self::WorkspaceForget => "workspace-forget",
        }
    }

    fn parse(value: &str, scope_id: &str) -> rusqlite::Result<Self> {
        match value {
            "explicit-prune" => Ok(Self::ExplicitPrune),
            "workspace-forget" => Ok(Self::WorkspaceForget),
            other => Err(rusqlite::Error::FromSqlConversionFailure(
                0,
                Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("cache scope {scope_id} has invalid pending intent {other:?}"),
                )),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CacheScopeRecord {
    pub scope_id: String,
    pub kind: CacheKind,
    /// XDG cache root (the app's `.../demi` directory), independently pinned.
    pub base_path: PathBuf,
    pub base_identity: Identity,
    /// Private namespace root for this kind, independently pinned.
    pub root_path: PathBuf,
    pub root_identity: Identity,
    /// Full scope path. It must equal `root_path.join(leaf_name)`.
    pub path: PathBuf,
    pub leaf_name: String,
    /// Workspace path or canonical external checkout root, not ownership proof.
    pub source_root: PathBuf,
    pub source_identity: Identity,
    pub leaf_identity: Option<Identity>,
    pub generation: Option<String>,
    pub state: CacheScopeState,
    pub pending_intent: Option<CacheDeleteIntent>,
}

const CACHE_SCOPE_COLUMNS: &str = "scope_id, kind, base_path, base_dev, base_ino,
    root_path, root_dev, root_ino, path, leaf_name,
    source_root, source_dev, source_ino, leaf_dev, leaf_ino, generation, state, pending_intent";

impl Registry {
    pub(crate) fn cache_scope(&self, scope_id: &str) -> Result<Option<CacheScopeRecord>> {
        self.with(|conn| {
            conn.query_row(
                &format!("SELECT {CACHE_SCOPE_COLUMNS} FROM cache_scopes WHERE scope_id = ?1"),
                [scope_id],
                cache_scope_from_row,
            )
            .optional()
        })
    }

    pub(crate) fn cache_scopes(&self) -> Result<Vec<CacheScopeRecord>> {
        self.with(|conn| {
            let mut query = conn.prepare(&format!(
                "SELECT {CACHE_SCOPE_COLUMNS} FROM cache_scopes ORDER BY scope_id"
            ))?;
            query.query_map([], cache_scope_from_row)?.collect()
        })
    }

    /// Record an exact creation intent before making the scope directory.
    /// Existing ownership metadata is returned, never overwritten by a path
    /// derived from a new source or a colliding scope id.
    pub(crate) fn begin_cache_scope(&self, scope: &CacheScopeRecord) -> Result<()> {
        self.with_tx(|tx| {
            let found: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM cache_scopes WHERE scope_id = ?1)",
                [&scope.scope_id],
                |row| row.get(0),
            )?;
            if found {
                return Err(TxError::Refused(format!(
                    "cache scope {} already has registry ownership",
                    scope.scope_id
                )));
            }
            tx.execute(
                "INSERT INTO cache_scopes(
                    scope_id, kind, base_path, base_dev, base_ino,
                    root_path, root_dev, root_ino, path, leaf_name,
                    source_root, source_dev, source_ino, leaf_dev, leaf_ino,
                    state, pending_intent, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                           ?11, ?12, ?13, NULL, NULL, ?14, NULL, ?15)",
                params![
                    scope.scope_id,
                    kind_str(scope.kind),
                    scope.base_path.to_string_lossy(),
                    scope.base_identity.device.to_string(),
                    scope.base_identity.inode.to_string(),
                    scope.root_path.to_string_lossy(),
                    scope.root_identity.device.to_string(),
                    scope.root_identity.inode.to_string(),
                    scope.path.to_string_lossy(),
                    scope.leaf_name,
                    scope.source_root.to_string_lossy(),
                    scope.source_identity.device.to_string(),
                    scope.source_identity.inode.to_string(),
                    CacheScopeState::Creating.as_str(),
                    now_epoch_ms(),
                ],
            )?;
            Ok(())
        })
    }

    /// Finish the only current creation intent, recording the exact leaf inode.
    pub(crate) fn finish_cache_scope_creation(
        &self,
        scope_id: &str,
        leaf_identity: Identity,
        generation: &str,
    ) -> Result<()> {
        self.with_tx(|tx| {
            let changed = tx.execute(
                "UPDATE cache_scopes SET leaf_dev = ?1, leaf_ino = ?2, generation = ?3,
                     state = ?4, pending_intent = NULL
                 WHERE scope_id = ?5 AND state = ?6 AND pending_intent IS NULL",
                params![
                    leaf_identity.device.to_string(),
                    leaf_identity.inode.to_string(),
                    generation,
                    CacheScopeState::Ready.as_str(),
                    scope_id,
                    CacheScopeState::Creating.as_str(),
                ],
            )?;
            if changed != 1 {
                return Err(TxError::Refused(format!(
                    "cache scope {scope_id} lost its creation intent"
                )));
            }
            Ok(())
        })
    }

    /// A manually removed ready cache is recreated cold. This intent clears
    /// its old identity before the new leaf is created; a substituted entry
    /// is never adopted.
    pub(crate) fn begin_cache_scope_recreate(&self, scope_id: &str) -> Result<()> {
        self.with_tx(|tx| {
            let changed = tx.execute(
                "UPDATE cache_scopes SET leaf_dev = NULL, leaf_ino = NULL, generation = NULL, state = ?1
                 WHERE scope_id = ?2 AND state = ?3 AND pending_intent IS NULL",
                params![
                    CacheScopeState::Creating.as_str(),
                    scope_id,
                    CacheScopeState::Ready.as_str(),
                ],
            )?;
            if changed != 1 {
                return Err(TxError::Refused(format!(
                    "cache scope {scope_id} cannot be recreated in its current state"
                )));
            }
            Ok(())
        })
    }

    /// Drop an incomplete creation intent only after the cache layer proves
    /// the namespace identity and that its leaf path is absent.
    pub(crate) fn abandon_cache_scope_creation(&self, scope_id: &str) -> Result<()> {
        self.with_tx(|tx| {
            let changed = tx.execute(
                "DELETE FROM cache_scopes
                 WHERE scope_id = ?1 AND state = ?2
                   AND leaf_dev IS NULL AND leaf_ino IS NULL AND pending_intent IS NULL",
                params![scope_id, CacheScopeState::Creating.as_str()],
            )?;
            if changed != 1 {
                return Err(TxError::Refused(format!(
                    "cache scope {scope_id} is not an unproved, incomplete creation"
                )));
            }
            Ok(())
        })
    }

    /// Persist an exact delete intent before touching the filesystem. Retries
    /// may resume only the same operation; a pending prune cannot silently be
    /// converted into workspace destruction or vice versa.
    pub(crate) fn begin_cache_scope_delete(
        &self,
        scope_id: &str,
        intent: CacheDeleteIntent,
    ) -> Result<CacheScopeRecord> {
        self.with_tx(|tx| {
            let existing = tx
                .query_row(
                    &format!("SELECT {CACHE_SCOPE_COLUMNS} FROM cache_scopes WHERE scope_id = ?1"),
                    [scope_id],
                    cache_scope_from_row,
                )
                .optional()?
                .ok_or_else(|| TxError::Refused(format!("unknown cache scope {scope_id}")))?;
            match existing.state {
                CacheScopeState::Ready => {
                    if existing.leaf_identity.is_none() {
                        return Err(TxError::Refused(format!(
                            "cache scope {scope_id} has no recorded leaf identity"
                        )));
                    }
                    tx.execute(
                        "UPDATE cache_scopes SET state = ?1, pending_intent = ?2
                         WHERE scope_id = ?3 AND state = ?4 AND pending_intent IS NULL",
                        params![
                            CacheScopeState::PendingDelete.as_str(),
                            intent.as_str(),
                            scope_id,
                            CacheScopeState::Ready.as_str(),
                        ],
                    )?;
                }
                CacheScopeState::PendingDelete if existing.pending_intent == Some(intent) => {}
                CacheScopeState::PendingDelete => {
                    return Err(TxError::Refused(format!(
                        "cache scope {scope_id} has a different pending delete intent"
                    )));
                }
                CacheScopeState::Creating => {
                    return Err(TxError::Refused(format!(
                        "cache scope {scope_id} has an incomplete creation intent"
                    )));
                }
            }
            tx.query_row(
                &format!("SELECT {CACHE_SCOPE_COLUMNS} FROM cache_scopes WHERE scope_id = ?1"),
                [scope_id],
                cache_scope_from_row,
            )
            .map_err(TxError::from)
        })
    }

    pub(crate) fn finish_cache_scope_delete(
        &self,
        scope_id: &str,
        intent: CacheDeleteIntent,
    ) -> Result<()> {
        self.with_tx(|tx| {
            let changed = tx.execute(
                "DELETE FROM cache_scopes
                 WHERE scope_id = ?1 AND state = ?2 AND pending_intent = ?3",
                params![
                    scope_id,
                    CacheScopeState::PendingDelete.as_str(),
                    intent.as_str(),
                ],
            )?;
            if changed != 1 {
                return Err(TxError::Refused(format!(
                    "cache scope {scope_id} lost its pending delete intent"
                )));
            }
            Ok(())
        })
    }
}

fn kind_str(kind: CacheKind) -> &'static str {
    match kind {
        CacheKind::Workspace => "workspace",
        CacheKind::Checkout => "checkout",
    }
}

fn parse_kind(value: &str, scope_id: &str) -> rusqlite::Result<CacheKind> {
    match value {
        "workspace" => Ok(CacheKind::Workspace),
        "checkout" => Ok(CacheKind::Checkout),
        other => Err(rusqlite::Error::FromSqlConversionFailure(
            0,
            Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("cache scope {scope_id} has invalid kind {other:?}"),
            )),
        )),
    }
}

fn parse_identity(device: String, inode: String, scope_id: &str) -> rusqlite::Result<Identity> {
    let parse = |value: String, part: &str| {
        value.parse::<u64>().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                Type::Text,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("cache scope {scope_id} has invalid {part} identity: {e}"),
                )),
            )
        })
    };
    Ok(Identity {
        device: parse(device, "device")?,
        inode: parse(inode, "inode")?,
    })
}

fn cache_scope_from_row(row: &Row<'_>) -> rusqlite::Result<CacheScopeRecord> {
    let scope_id: String = row.get("scope_id")?;
    let kind = parse_kind(&row.get::<_, String>("kind")?, &scope_id)?;
    let base_identity = parse_identity(row.get("base_dev")?, row.get("base_ino")?, &scope_id)?;
    let root_identity = parse_identity(row.get("root_dev")?, row.get("root_ino")?, &scope_id)?;
    let source_identity =
        parse_identity(row.get("source_dev")?, row.get("source_ino")?, &scope_id)?;
    let leaf_dev: Option<String> = row.get("leaf_dev")?;
    let leaf_ino: Option<String> = row.get("leaf_ino")?;
    let leaf_identity = match (leaf_dev, leaf_ino) {
        (Some(device), Some(inode)) => Some(parse_identity(device, inode, &scope_id)?),
        (None, None) => None,
        _ => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                0,
                Type::Null,
                Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("cache scope {scope_id} has an incomplete leaf identity"),
                )),
            ));
        }
    };
    let state = CacheScopeState::parse(&row.get::<_, String>("state")?, &scope_id)?;
    let pending_intent = row
        .get::<_, Option<String>>("pending_intent")?
        .map(|value| CacheDeleteIntent::parse(&value, &scope_id))
        .transpose()?;
    if (state == CacheScopeState::PendingDelete) != pending_intent.is_some() {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            0,
            Type::Null,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("cache scope {scope_id} has inconsistent pending state"),
            )),
        ));
    }
    Ok(CacheScopeRecord {
        scope_id,
        kind,
        base_path: PathBuf::from(row.get::<_, String>("base_path")?),
        base_identity,
        root_path: PathBuf::from(row.get::<_, String>("root_path")?),
        root_identity,
        path: PathBuf::from(row.get::<_, String>("path")?),
        leaf_name: row.get("leaf_name")?,
        source_root: PathBuf::from(row.get::<_, String>("source_root")?),
        source_identity,
        leaf_identity,
        generation: row.get("generation")?,
        state,
        pending_intent,
    })
}
