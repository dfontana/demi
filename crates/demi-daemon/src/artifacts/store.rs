//! Private artifact storage. The SQLite transaction is the publication boundary;
//! staging is only explicit input and is never read by the HTTP viewer.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use demi_protocol::artifact::{
    ArtifactPublication, ArtifactUnpublishParams, ArtifactUnpublishResult,
};
use demi_protocol::ids::AgentId;
use nix::NixPath;
use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, openat};
use nix::sys::stat::{FileStat, Mode, SFlag, fchmod, fstat, fstatat};
use nix::unistd::{UnlinkatFlags, geteuid, unlinkat};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};

use super::preview::{Prepared, review_media_mime};
use crate::cache::fs::{self as scoped_fs, Identity};
use crate::registry::Registry;

mod feedback;

pub(crate) const MAX_FILES: usize = 128;
pub(crate) const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_BUNDLE_BYTES: usize = 16 * 1024 * 1024;
const MAX_REVIEW_INDEX_BYTES: usize = 256 * 1024;
const MAX_ITEMS: i64 = 500;
const MAX_LIVE_BYTES: i64 = 512 * 1024 * 1024;
const FROZEN_REVIEW: &str = "Published review is frozen. Use Request revision in Comments or r in Artifacts for this edition, then publish once in that follow-up.";
// Single 4 KiB page database, rollback journal (not an accumulating WAL).
// Leave room for BLOB page fragmentation and metadata beyond the live quota.
const PAGE_BYTES: i64 = 4096;
const MAX_PAGES: i64 = 640 * 1024 * 1024 / PAGE_BYTES;
const DB_NAME: &str = "artifacts.sqlite";
const STAGE_WITNESS: &str = ".demi-artifact-generation";
const CLEANUP_DEPTH: usize = 32;
const CLEANUP_ENTRIES: usize = 20_000;
const DIR_FLAGS: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_DIRECTORY)
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_CLOEXEC);
const FILE_FLAGS: OFlag = OFlag::O_RDONLY
    .union(OFlag::O_NOFOLLOW)
    .union(OFlag::O_NONBLOCK)
    .union(OFlag::O_NOCTTY)
    .union(OFlag::O_CLOEXEC);

#[derive(Clone)]
pub(crate) struct Store(Arc<Inner>);

struct Inner {
    // All database operations are synchronous. Callers run them off the control
    // poll thread; no transaction or DB lock lives across network writes.
    db: Mutex<Connection>,
    stage: OwnedFd,
    stage_path: PathBuf,
    stage_ops: Mutex<()>,
    catalog_key: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub(crate) creator: AgentId,
    pub(crate) key: String,
    pub(crate) title: String,
    pub(crate) id: String,
    pub(crate) entry: String,
    pub(crate) updated_at_ms: u64,
}

pub(crate) struct ReadAsset {
    pub(crate) mime: String,
    pub(crate) bytes: Vec<u8>,
    pub(crate) len: usize,
}

pub(crate) enum FeedbackRequest {
    Submit,
    Check(String),
    Retry { receipt: String, attempt: u32 },
}

pub(crate) struct Feedback {
    pub(crate) receipt: String,
    pub(crate) status: String,
    pub(crate) attempt: u32,
    // Only a transaction that created or claimed this attempt may offer it.
    pub(crate) prompt: Option<(AgentId, String)>,
    // Explicit revision intent is carried only by the transaction that made
    // this attempt available; checks and duplicate receipts never grant it.
    pub(crate) revision: Option<ArtifactPublication>,
}

/// A missing or ended *marked* execution may still look up an exact
/// retry. It cannot turn a revoked revision into a fresh publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PublishIntent {
    New,
    Revise(ArtifactPublication),
    RetryOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishChange {
    Created,
    Revised,
    Unchanged,
}

pub(crate) struct ReviewView {
    pub(crate) item: Item,
    pub(crate) notebook: String,
    pub(crate) edition: i64,
    pub(crate) index: Option<String>,
}

pub(crate) enum ReviewResource {
    Document {
        html: String,
        index: String,
        notebook: String,
    },
    Asset(ReadAsset),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StageCleanup {
    Complete,
    /// Items are gone but stage cleanup refused or failed; retry on startup.
    Deferred,
}

impl Store {
    /// `root` is a dedicated directory beneath Demi's trusted data parent.
    pub(crate) fn open(root: &Path) -> Result<Self> {
        let parent = root.parent().context("artifact root has no parent")?;
        let name = root.file_name().context("invalid artifact root")?;
        let parent = parent
            .canonicalize()
            .context("resolve artifact root parent")?;
        let parent_fd =
            scoped_fs::open_dir_path(&parent, false, None).map_err(anyhow::Error::msg)?;
        let device = Identity::from_stat(&fstat(&parent_fd)?).device;
        let root_fd = scoped_fs::open_private_child(&parent_fd, name, device, true)
            .map_err(anyhow::Error::msg)
            .context("open private artifact root")?;
        let stage = scoped_fs::open_private_child(&root_fd, OsStr::new("stage"), device, true)
            .map_err(anyhow::Error::msg)
            .context("open private staging root")?;
        ensure_db_file(&root_fd)?;
        let root = parent.join(name);
        let mut db = Connection::open_with_flags(
            root.join(DB_NAME),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .context("open artifact database")?;
        db.busy_timeout(Duration::from_secs(1))?;
        db.pragma_update(None, "foreign_keys", true)?;
        let mode: String =
            db.pragma_update_and_check(None, "journal_mode", "DELETE", |r| r.get(0))?;
        ensure!(
            mode.eq_ignore_ascii_case("delete"),
            "artifact database journal mode"
        );
        db.pragma_update(None, "synchronous", "FULL")?;
        db.pragma_update(None, "page_size", PAGE_BYTES)?;
        let page_bytes: i64 = db.pragma_query_value(None, "page_size", |r| r.get(0))?;
        let max_pages: i64 =
            db.pragma_update_and_check(None, "max_page_count", MAX_PAGES, |r| r.get(0))?;
        ensure!(
            page_bytes == PAGE_BYTES && max_pages == MAX_PAGES,
            "artifact database exceeds storage ceiling"
        );
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS settings (
                 name TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS staging (
                 creator TEXT PRIMARY KEY NOT NULL, device INTEGER NOT NULL,
                 inode INTEGER NOT NULL, generation TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS items (
                 id TEXT PRIMARY KEY NOT NULL, creator TEXT NOT NULL, key TEXT NOT NULL,
                 title TEXT NOT NULL, entry TEXT NOT NULL, updated_at_ms INTEGER NOT NULL,
                 byte_count INTEGER NOT NULL, UNIQUE(creator, key)
             );
             CREATE TABLE IF NOT EXISTS assets (
                 id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
                 path TEXT NOT NULL, mime TEXT NOT NULL, bytes BLOB NOT NULL,
                 PRIMARY KEY (id, path)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS review_editions (
                 id TEXT PRIMARY KEY NOT NULL REFERENCES items(id) ON DELETE CASCADE,
                 notebook TEXT NOT NULL UNIQUE,
                 edition INTEGER NOT NULL CHECK (typeof(edition) = 'integer' AND edition >= 1),
                 html TEXT, node_index TEXT,
                 CHECK ((html IS NULL) = (node_index IS NULL))
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS feedback (
                 id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
                 edition INTEGER NOT NULL, digest BLOB NOT NULL, body BLOB NOT NULL,
                 receipt TEXT NOT NULL UNIQUE,
                 status TEXT NOT NULL CHECK (status IN ('received', 'accepted', 'held')),
                 PRIMARY KEY (id, edition, digest)
             );
             CREATE TABLE IF NOT EXISTS feedback_attempts (
                 receipt TEXT PRIMARY KEY NOT NULL REFERENCES feedback(receipt) ON DELETE CASCADE,
                 attempt INTEGER NOT NULL CHECK (typeof(attempt) = 'integer' AND attempt BETWEEN 1 AND 4294967295)
             ) WITHOUT ROWID;",
        )?;
        // Keep the one edition bump for approved replacements. Current
        // publishers install their new projection in the same transaction;
        // the default-deny guard below blocks legacy upserts before this can
        // turn an unapproved replacement into a hidden edition.
        tx.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS invalidate_review_on_replace
             AFTER UPDATE OF entry ON items BEGIN
                 UPDATE review_editions
                 SET edition = edition + 1, html = NULL, node_index = NULL
                 WHERE id = NEW.id;
             END;",
        )?;
        // The prior daemon's upsert always assigns `entry`, but knows nothing
        // about explicit revision intent. Keep this guard under a distinct
        // durable trigger so an older daemon's IF NOT EXISTS setup cannot
        // remove it. `publication_write` is enabled only inside the exact
        // revision transaction below and always returns to deny before commit.
        tx.execute(
            "INSERT INTO settings (name, value) VALUES ('publication_write', 'deny')
             ON CONFLICT(name) DO UPDATE SET value = 'deny'",
            [],
        )?;
        tx.execute_batch(
            "CREATE TRIGGER IF NOT EXISTS guard_legacy_artifact_replace
             BEFORE UPDATE OF entry ON items
             WHEN coalesce((SELECT value FROM settings WHERE name = 'publication_write'), 'deny') <> 'allow'
             BEGIN
                 SELECT RAISE(ABORT, 'artifact replacement requires an explicit revision');
             END;",
        )?;
        initialize_review_editions(&tx)?;
        let key = tx
            .query_row(
                "SELECT value FROM settings WHERE name = 'catalog_key'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        let catalog_key = match key {
            Some(key) => {
                ensure!(valid_id(&key), "invalid stored artifact catalog key");
                key
            }
            None => {
                let key = random_id()?;
                tx.execute("INSERT INTO settings VALUES ('catalog_key', ?1)", [&key])?;
                key
            }
        };
        tx.commit()?;
        Ok(Self(Arc::new(Inner {
            db: Mutex::new(db),
            stage,
            stage_path: root.join("stage"),
            stage_ops: Mutex::new(()),
            catalog_key,
        })))
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>> {
        lock(&self.0.db)
    }

    pub(crate) fn catalog_key(&self) -> &str {
        &self.0.catalog_key
    }

    pub(crate) fn stage_path(&self, creator: &AgentId) -> PathBuf {
        // Internal path for the daemon's assigned AgentId, never a wire selector.
        self.0.stage_path.join(&creator.0)
    }

    pub(crate) fn ensure_stage(&self, creator: &AgentId) -> Result<PathBuf> {
        ensure!(valid_creator(creator), "invalid artifact creator ID");
        let _op = lock(&self.0.stage_ops)?;
        let parent = &self.0.stage;
        let mut db = self.db()?;
        if let Some(identity) = stage_identity(&db, creator)? {
            match owned_stage(parent, creator, &identity) {
                Ok(Some(_)) => return Ok(self.stage_path(creator)),
                Ok(None) => {} // Deliberately removed by the owner; reprovision it.
                Err(err) => return Err(err),
            }
        }
        // Do not adopt a preexisting directory just because its name matches.
        let tx = db.transaction()?;
        let generation = random_id()?;
        let (fd, id) = scoped_fs::create_leaf(
            parent,
            OsStr::new(&creator.0),
            Identity::from_stat(&fstat(parent)?).device,
        )
        .map_err(anyhow::Error::msg)
        .context("create artifact staging directory")?;
        let mut marker = File::from(openat(
            &fd,
            STAGE_WITNESS,
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::S_IRUSR | Mode::S_IWUSR,
        )?);
        marker.write_all(generation.as_bytes())?;
        marker.sync_all()?;
        File::from(fd).sync_all()?;
        tx.execute(
            "INSERT OR REPLACE INTO staging (creator, device, inode, generation) VALUES (?1, ?2, ?3, ?4)",
            params![&creator.0, id.device as i64, id.inode as i64, generation],
        )?;
        tx.commit()?;
        Ok(self.stage_path(creator))
    }

    pub(crate) fn read_stage(
        &self,
        creator: &AgentId,
        key: &str,
        entry: &str,
        files: &[String],
    ) -> Result<Vec<(String, Vec<u8>)>> {
        ensure!(valid_creator(creator), "invalid artifact creator ID");
        ensure!(valid_key(key), "invalid artifact key");
        check_manifest(entry, files.iter().map(String::as_str), files.len())?;
        let recorded =
            stage_identity(&*self.db()?, creator)?.context("artifact stage was not provisioned")?;
        let owner =
            owned_stage(&self.0.stage, creator, &recorded)?.context("artifact stage is missing")?;
        let root = open_dir(&owner, key).context("open keyed artifact stage")?;
        let anchor = fstat(&owner)?;
        check_device(&fstat(&root)?, &anchor)?;
        let mut bytes_left = MAX_BUNDLE_BYTES;
        let mut seen_files = HashSet::new();
        files
            .iter()
            .map(|path| {
                let (id, bytes) = import_file(&root, &anchor, path, bytes_left.min(MAX_FILE_BYTES))
                    .with_context(|| format!("import artifact file {path}"))?;
                ensure!(
                    seen_files.insert(id),
                    "artifact manifest aliases the same file"
                );
                bytes_left -= bytes.len();
                Ok((path.clone(), bytes))
            })
            .collect()
    }

    pub(crate) fn publish(
        &self,
        creator: &AgentId,
        key: &str,
        title: &str,
        bundle: Prepared,
        intent: PublishIntent,
    ) -> Result<(Item, PublishChange)> {
        ensure!(valid_creator(creator), "invalid artifact creator ID");
        ensure!(valid_key(key), "invalid artifact key");
        ensure!(
            title.len() <= 256 && !title.trim().is_empty() && !title.chars().any(char::is_control),
            "invalid artifact title"
        );
        check_manifest(
            &bundle.entry,
            bundle.files.iter().map(|asset| asset.path.as_str()),
            bundle.files.len(),
        )?;
        let mut byte_count = 0;
        for asset in &bundle.files {
            ensure!(
                asset.bytes.len() <= MAX_FILE_BYTES,
                "rendered artifact file exceeds size limit"
            );
            byte_count += asset.bytes.len();
            ensure!(
                byte_count <= MAX_BUNDLE_BYTES,
                "rendered artifact bundle exceeds size limit"
            );
        }

        struct Prior {
            id: String,
            title: String,
            entry: String,
            updated_at_ms: i64,
            byte_count: i64,
            notebook: Option<String>,
            edition: Option<i64>,
        }

        // The caller serializes the live-creator check and commit with registry removal.
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let prior = tx
            .query_row(
                "SELECT i.id, i.title, i.entry, i.updated_at_ms, i.byte_count,
                        r.notebook, r.edition
                 FROM items i LEFT JOIN review_editions r ON r.id = i.id
                 WHERE i.creator = ?1 AND i.key = ?2",
                params![&creator.0, key],
                |r| {
                    Ok(Prior {
                        id: r.get(0)?,
                        title: r.get(1)?,
                        entry: r.get(2)?,
                        updated_at_ms: r.get(3)?,
                        byte_count: r.get(4)?,
                        notebook: r.get(5)?,
                        edition: r.get(6)?,
                    })
                },
            )
            .optional()?;
        let (count, used): (i64, i64) = tx.query_row(
            "SELECT count(*), coalesce(sum(byte_count), 0)
                 + (SELECT coalesce(sum(length(body)), 0) FROM feedback) FROM items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let created = prior.is_none();
        let replaced = prior.as_ref().map_or(0, |old| old.byte_count);
        ensure!(
            count + i64::from(created) <= MAX_ITEMS,
            "artifact count quota exceeded"
        );
        let remaining = MAX_LIVE_BYTES - (used - replaced);
        ensure!(
            byte_count as i64 <= remaining,
            "artifact byte quota exceeded"
        );
        // Count both projections in the same quotas. If the review alone
        // would exceed a bound, keep the passive publication available.
        let projection = bundle.review.filter(|review| {
            if review.html.is_empty()
                || review.html.len() > MAX_FILE_BYTES
                || review.index.is_empty()
                || review.index.len() > MAX_REVIEW_INDEX_BYTES
            {
                return false;
            }
            let total = byte_count + review.html.len() + review.index.len();
            if total > MAX_BUNDLE_BYTES || total as i64 > remaining {
                return false;
            }
            byte_count = total;
            true
        });

        let change = if let Some(old) = prior.as_ref() {
            // Review HTML/index are derived projections and can change when
            // quota or renderer state changes. Only selected publication bytes
            // define a no-op, so retries cannot disturb a saved browser draft.
            let exact = old.title == title
                && old.entry == bundle.entry
                && same_assets(&tx, &old.id, &bundle.files)?;
            if exact {
                let item = Item {
                    creator: creator.clone(),
                    key: key.to_owned(),
                    title: old.title.clone(),
                    id: old.id.clone(),
                    entry: old.entry.clone(),
                    updated_at_ms: u64::try_from(old.updated_at_ms)?,
                };
                tx.commit()?;
                return Ok((item, PublishChange::Unchanged));
            }
            let (Some(instance), Some(edition)) = (old.notebook.as_deref(), old.edition) else {
                anyhow::bail!("{FROZEN_REVIEW}");
            };
            ensure!(
                valid_notebook(instance)
                    && edition > 0
                    && matches!(&intent, PublishIntent::Revise(target)
                        if target.instance == instance && target.edition == edition),
                "{FROZEN_REVIEW}"
            );
            ensure!(edition != i64::MAX, "artifact edition exhausted");
            PublishChange::Revised
        } else {
            ensure!(intent == PublishIntent::New, "{FROZEN_REVIEW}");
            PublishChange::Created
        };

        let (id, notebook) = match prior.as_ref() {
            Some(old) => (
                old.id.clone(),
                old.notebook
                    .clone()
                    .context("artifact revision notebook disappeared")?,
            ),
            None => (random_id()?, random_notebook()?),
        };
        let updated_at_ms = crate::util::now().0;
        if change == PublishChange::Revised {
            ensure!(
                tx.execute(
                    "UPDATE settings SET value = 'allow' WHERE name = 'publication_write'",
                    []
                )? == 1,
                "artifact publication write marker missing"
            );
        }
        tx.execute(
            "INSERT INTO items (id, creator, key, title, entry, updated_at_ms, byte_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(creator, key) DO UPDATE SET title = excluded.title, entry = excluded.entry,
                 updated_at_ms = excluded.updated_at_ms, byte_count = excluded.byte_count",
            params![
                &id,
                &creator.0,
                key,
                title,
                &bundle.entry,
                i64::try_from(updated_at_ms)?,
                byte_count as i64
            ],
        )?;
        if change == PublishChange::Revised {
            ensure!(
                tx.execute(
                    "UPDATE settings SET value = 'deny' WHERE name = 'publication_write'",
                    []
                )? == 1,
                "artifact publication write marker missing"
            );
        }
        tx.execute(
            "INSERT INTO review_editions (id, notebook, edition, html, node_index)
             VALUES (?1, ?2, 1, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET html = excluded.html, node_index = excluded.node_index",
            params![
                &id,
                &notebook,
                projection.as_ref().map(|r| r.html.as_str()),
                projection.as_ref().map(|r| r.index.as_str())
            ],
        )?;
        if change == PublishChange::Revised {
            tx.execute("DELETE FROM assets WHERE id = ?1", [&id])?;
        }
        {
            let mut insert =
                tx.prepare("INSERT INTO assets (id, path, mime, bytes) VALUES (?1, ?2, ?3, ?4)")?;
            for asset in bundle.files {
                insert.execute(params![&id, asset.path, asset.mime, asset.bytes])?;
            }
        }
        tx.commit()?;
        Ok((
            Item {
                creator: creator.clone(),
                key: key.to_owned(),
                title: title.to_owned(),
                id,
                entry: bundle.entry,
                updated_at_ms,
            },
            change,
        ))
    }

    pub(crate) fn list(&self, creator: Option<&AgentId>) -> Result<Vec<Item>> {
        let db = self.db()?;
        let mut stmt = db.prepare(
            "SELECT creator, key, title, id, entry, updated_at_ms FROM items
             WHERE ?1 IS NULL OR creator = ?1
             ORDER BY updated_at_ms DESC, id LIMIT ?2",
        )?;
        Ok(stmt
            .query_map(params![creator.map(|a| &a.0), MAX_ITEMS], item_from_row)?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn list_publications(
        &self,
        creator: Option<&AgentId>,
    ) -> Result<Vec<(Item, Option<ArtifactPublication>)>> {
        let db = self.db()?;
        let mut stmt = db.prepare(
            "SELECT i.creator, i.key, i.title, i.id, i.entry, i.updated_at_ms, r.notebook, r.edition
             FROM items i LEFT JOIN review_editions r ON r.id = i.id
             WHERE ?1 IS NULL OR i.creator = ?1
             ORDER BY i.updated_at_ms DESC, i.id LIMIT ?2",
        )?;
        Ok(stmt
            .query_map(params![creator.map(|a| &a.0), MAX_ITEMS], |row| {
                let publication = row
                    .get::<_, Option<String>>(6)?
                    .zip(row.get::<_, Option<i64>>(7)?)
                    .filter(|(instance, edition)| valid_notebook(instance) && *edition > 0)
                    .map(|(instance, edition)| ArtifactPublication { instance, edition });
                Ok((item_from_row(row)?, publication))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn item(&self, id: &str) -> Result<Option<Item>> {
        if !valid_id(id) {
            return Ok(None);
        }
        Ok(self
            .db()?
            .query_row(
                "SELECT creator, key, title, id, entry, updated_at_ms FROM items WHERE id = ?1",
                [id],
                item_from_row,
            )
            .optional()?)
    }

    pub(crate) fn asset(&self, id: &str, path: &str, head: bool) -> Result<Option<ReadAsset>> {
        if !valid_id(id) || !valid_path(path) {
            return Ok(None);
        }
        Ok(query_asset(&*self.db()?, id, path, head, None)?)
    }

    pub(crate) fn review(
        &self,
        id: &str,
        creator_exists: impl FnOnce(&AgentId) -> bool,
    ) -> Result<Option<ReviewView>> {
        if !valid_id(id) {
            return Ok(None);
        }
        let review = self
            .db()?
            .query_row(
                "SELECT i.creator, i.key, i.title, i.id, i.entry, i.updated_at_ms,
                        r.notebook, r.edition, r.node_index
                 FROM items i JOIN review_editions r ON r.id = i.id WHERE i.id = ?1",
                [id],
                |row| {
                    Ok(ReviewView {
                        item: item_from_row(row)?,
                        notebook: row.get(6)?,
                        edition: row.get(7)?,
                        index: row.get(8)?,
                    })
                },
            )
            .optional()?;
        Ok(review.filter(|r| {
            valid_notebook(&r.notebook)
                && r.edition > 0
                && valid_path(&r.item.entry)
                && valid_creator(&r.item.creator)
                && creator_exists(&r.item.creator)
        }))
    }

    pub(crate) fn review_resource(
        &self,
        id: &str,
        edition: i64,
        path: &str,
        head: bool,
        creator_exists: impl FnOnce(&AgentId) -> bool,
    ) -> Result<Option<ReviewResource>> {
        if !valid_id(id) || edition <= 0 || !valid_path(path) {
            return Ok(None);
        }
        // Pin the current publication for both membership and bytes. The
        // registry liveness callback runs in the snapshot; it must not call
        // back into Store. The transaction ends before any HTTP writes.
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let current = tx
            .query_row(
                "SELECT i.creator, i.entry, r.notebook
                 FROM items i JOIN review_editions r ON r.id = i.id
                 WHERE i.id = ?1 AND r.edition = ?2 AND r.html IS NOT NULL",
                params![id, edition],
                |row| {
                    Ok((
                        AgentId(row.get(0)?),
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((creator, entry, notebook)) = current else {
            return Ok(None);
        };
        if !valid_path(&entry)
            || !valid_notebook(&notebook)
            || !valid_creator(&creator)
            || !creator_exists(&creator)
        {
            return Ok(None);
        }
        if path == entry {
            // Even HEAD needs the full generated document + manifest to
            // calculate the length after appending review frame scaffolding.
            return Ok(Some(tx.query_row(
                "SELECT html, node_index FROM review_editions WHERE id = ?1",
                [id],
                |row| {
                    Ok(ReviewResource::Document {
                        html: row.get(0)?,
                        index: row.get(1)?,
                        notebook,
                    })
                },
            )?));
        }
        let Some(expected_mime) = review_media_mime(path) else {
            return Ok(None);
        };
        Ok(query_asset(&tx, id, path, head, Some(expected_mime))?.map(ReviewResource::Asset))
    }

    pub(crate) fn remove(&self, creator: &AgentId, key: &str) -> Result<bool> {
        ensure!(valid_key(key), "invalid artifact key");
        Ok(self.db()?.execute(
            "DELETE FROM items WHERE creator = ?1 AND key = ?2",
            params![&creator.0, key],
        )? != 0)
    }

    pub(super) fn unpublish(
        &self,
        registry: &Registry,
        p: &ArtifactUnpublishParams,
    ) -> Result<ArtifactUnpublishResult> {
        use ArtifactUnpublishResult::{Removed, ScopeChanged, Stale};

        if !valid_key(&p.key)
            || !valid_notebook(&p.publication.instance)
            || p.publication.edition <= 0
        {
            return Ok(Stale);
        }
        // Review reads also acquire the store lock before consulting the registry.
        let db = self.db()?;
        let deleted = registry
            .with_artifact_lineage(p, || {
                db.execute(
                    "DELETE FROM items WHERE creator = ?1 AND key = ?2 AND EXISTS (
                        SELECT 1 FROM review_editions r WHERE r.id = items.id
                          AND r.notebook = ?3 AND r.edition = ?4
                     )",
                    params![
                        &p.creator.0,
                        &p.key,
                        &p.publication.instance,
                        p.publication.edition
                    ],
                )
            })
            .map_err(anyhow::Error::msg)?;
        Ok(match deleted {
            None => ScopeChanged,
            Some(0) => Stale,
            Some(_) => Removed,
        })
    }

    pub(crate) fn current_target(
        &self,
        registry: &Registry,
        p: &ArtifactUnpublishParams,
    ) -> Result<bool> {
        if !valid_key(&p.key)
            || !valid_notebook(&p.publication.instance)
            || p.publication.edition <= 0
        {
            return Ok(false);
        }
        // Match unpublish's store-before-registry lock order, and retain the
        // validated owner scope through the exact publication lookup.
        let db = self.db()?;
        let current = registry
            .with_artifact_lineage(p, || {
                let found = db
                    .query_row(
                        "SELECT 1 FROM items i JOIN review_editions r ON r.id = i.id
                         WHERE i.creator = ?1 AND i.key = ?2
                           AND r.notebook = ?3 AND r.edition = ?4",
                        params![
                            &p.creator.0,
                            &p.key,
                            &p.publication.instance,
                            p.publication.edition
                        ],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?;
                Ok(found.is_some())
            })
            .map_err(anyhow::Error::msg)?;
        Ok(current.unwrap_or(false))
    }

    pub(crate) fn reap(&self, creator: &AgentId) -> Result<StageCleanup> {
        let _op = lock(&self.0.stage_ops)?;
        let recorded = {
            let db = self.db()?;
            db.execute("DELETE FROM items WHERE creator = ?1", [&creator.0])?;
            stage_identity(&db, creator)?
        };
        if let Some(id) = recorded {
            ensure!(
                valid_creator(creator) && valid_id(&id.generation),
                "invalid recorded artifact stage identity"
            );
            if cleanup_stage(&self.0.stage, creator, &id).is_err() {
                // Retain the record for retry; don't confuse a filesystem refusal
                // with a failure to make the artifact rows ineligible for reads.
                return Ok(StageCleanup::Deferred);
            }
            self.db()?
                .execute("DELETE FROM staging WHERE creator = ?1", [&creator.0])?;
        }
        Ok(StageCleanup::Complete)
    }

    /// Returns the number of orphan stage cleanups deferred, not a DB error.
    pub(crate) fn reconcile(&self, live: &HashSet<AgentId>) -> Result<usize> {
        // Only the registry provides authoritative liveness. Never scan the
        // stage namespace for names that merely look like Demi-owned dirs.
        let creators = {
            let db = self.db()?;
            let mut stmt =
                db.prepare("SELECT creator FROM items UNION SELECT creator FROM staging")?;
            stmt.query_map([], |r| Ok(AgentId(r.get(0)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut deferred = 0;
        for creator in creators
            .into_iter()
            .filter(|creator| !live.contains(creator))
        {
            deferred += usize::from(self.reap(&creator)? == StageCleanup::Deferred);
        }
        Ok(deferred)
    }
}

fn ensure_db_file(parent: &impl AsFd) -> Result<()> {
    let mode = Mode::S_IRUSR | Mode::S_IWUSR;
    match fstatat(parent, DB_NAME, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(stat) => ensure!(
            kind(&stat) == SFlag::S_IFREG
                && stat.st_nlink == 1
                && stat.st_uid == geteuid().as_raw()
                && stat.st_mode & 0o7777 == 0o600,
            "artifact database must be a private, owned, singly linked regular file"
        ),
        Err(Errno::ENOENT) => {
            let fd = openat(
                parent,
                DB_NAME,
                OFlag::O_WRONLY
                    | OFlag::O_CREAT
                    | OFlag::O_EXCL
                    | OFlag::O_NOFOLLOW
                    | OFlag::O_CLOEXEC,
                mode,
            )
            .context("create artifact database file")?;
            fchmod(&fd, mode).context("set private mode on new artifact database")?;
        }
        Err(error) => return Err(error).context("check artifact database file"),
    }
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    mutex
        .lock()
        .map_err(|_| anyhow!("artifact store lock poisoned"))
}

fn item_from_row(row: &Row<'_>) -> rusqlite::Result<Item> {
    let updated_at_ms = row.get::<_, i64>(5)?;
    Ok(Item {
        creator: AgentId(row.get(0)?),
        key: row.get(1)?,
        title: row.get(2)?,
        id: row.get(3)?,
        entry: row.get(4)?,
        updated_at_ms: u64::try_from(updated_at_ms)
            .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(5, updated_at_ms))?,
    })
}

fn same_assets(db: &Connection, id: &str, expected: &[super::preview::Asset]) -> Result<bool> {
    let count: i64 = db.query_row("SELECT count(*) FROM assets WHERE id = ?1", [id], |row| {
        row.get(0)
    })?;
    if count != i64::try_from(expected.len())? {
        return Ok(false);
    }
    for asset in expected {
        let present = db
            .query_row(
                "SELECT 1 FROM assets WHERE id = ?1 AND path = ?2 AND mime = ?3 AND bytes = ?4",
                params![id, &asset.path, asset.mime, &asset.bytes],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !present {
            return Ok(false);
        }
    }
    Ok(true)
}

fn query_asset(
    db: &Connection,
    id: &str,
    path: &str,
    head: bool,
    mime: Option<&str>,
) -> rusqlite::Result<Option<ReadAsset>> {
    // HEAD selects the BLOB length without reading its contents, and the
    // review rendition can require an exact MIME before loading any bytes.
    db.query_row(
        "SELECT mime, length(bytes), CASE WHEN NOT ?3 THEN bytes END
         FROM assets WHERE id = ?1 AND path = ?2 AND (?4 IS NULL OR mime = ?4)",
        params![id, path, head, mime],
        |row| {
            Ok(ReadAsset {
                mime: row.get(0)?,
                len: row.get::<_, u32>(1)? as usize,
                bytes: if head { Vec::new() } else { row.get(2)? },
            })
        },
    )
    .optional()
}

fn initialize_review_editions(db: &Connection) -> Result<()> {
    // Pre-review stores start at edition 1 without guessing at old prepared
    // content. Preserve capabilities and current Read bundles unchanged.
    let mut missing = db.prepare(
        "SELECT i.id FROM items i LEFT JOIN review_editions r ON r.id = i.id WHERE r.id IS NULL",
    )?;
    let ids = missing
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut insert =
        db.prepare("INSERT INTO review_editions (id, notebook, edition) VALUES (?1, ?2, 1)")?;
    for id in ids {
        insert.execute((id, random_notebook()?))?;
    }
    Ok(())
}

fn random_notebook() -> Result<String> {
    Ok(format!("N_{}", random_id()?))
}

fn valid_notebook(notebook: &str) -> bool {
    notebook.strip_prefix("N_").is_some_and(valid_id)
}

fn random_id() -> Result<String> {
    let mut bytes = [0; 24];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("generate artifact ID: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn valid_creator(creator: &AgentId) -> bool {
    let id = creator.0.as_bytes();
    id.len() == 26
        && matches!(id[0], b'0'..=b'7')
        && id
            .iter()
            .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(b))
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key.as_bytes()[0].is_ascii_alphanumeric()
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

pub(crate) fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 240
        && path.split('/').count() <= 8
        && path.split('/').all(|component| {
            !component.is_empty()
                && component.len() <= 64
                && !component.starts_with('.')
                && component
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        })
}

fn check_manifest<'a>(
    entry: &str,
    paths: impl Iterator<Item = &'a str>,
    count: usize,
) -> Result<()> {
    ensure!(
        (1..=MAX_FILES).contains(&count),
        "invalid artifact file count"
    );
    let mut seen = HashSet::new();
    let mut has_entry = false;
    for path in paths {
        ensure!(valid_path(path), "invalid artifact file path");
        ensure!(
            seen.insert(path.to_ascii_lowercase()),
            "duplicate artifact file path"
        );
        has_entry |= path == entry;
    }
    ensure!(has_entry, "artifact entry must be in its file list");
    Ok(())
}

struct StageIdentity {
    directory: Identity,
    generation: String,
}

fn stage_identity(db: &Connection, creator: &AgentId) -> Result<Option<StageIdentity>> {
    Ok(db
        .query_row(
            "SELECT device, inode, generation FROM staging WHERE creator = ?1",
            [&creator.0],
            |r| {
                Ok(StageIdentity {
                    directory: Identity {
                        device: r.get::<_, i64>(0)? as u64,
                        inode: r.get::<_, i64>(1)? as u64,
                    },
                    generation: r.get(2)?,
                })
            },
        )
        .optional()?)
}

fn open_dir<P: NixPath + ?Sized>(parent: &impl AsFd, name: &P) -> nix::Result<OwnedFd> {
    openat(parent, name, DIR_FLAGS, Mode::empty())
}

fn check_device(stat: &FileStat, anchor: &FileStat) -> Result<()> {
    ensure!(
        stat.st_dev == anchor.st_dev,
        "artifact stage crosses a filesystem boundary"
    );
    Ok(())
}

fn owned_stage(
    parent: &impl AsFd,
    creator: &AgentId,
    recorded: &StageIdentity,
) -> Result<Option<OwnedFd>> {
    let name = OsStr::new(&creator.0);
    if scoped_fs::entry_identity(parent, name)
        .map_err(anyhow::Error::msg)?
        .is_none()
    {
        return Ok(None);
    }
    let fd = scoped_fs::open_leaf(
        parent,
        name,
        Identity::from_stat(&fstat(parent)?).device,
        recorded.directory,
        "recorded artifact stage",
    )
    .map_err(anyhow::Error::msg)?;
    verify_witness(&fd, &fstat(&fd)?, &recorded.generation)?;
    Ok(Some(fd))
}

fn cleanup_stage(parent: &OwnedFd, creator: &AgentId, id: &StageIdentity) -> Result<()> {
    if let Some(owner) = owned_stage(parent, creator, id)? {
        let stat = fstat(&owner)?;
        let mut remaining = CLEANUP_ENTRIES;
        clear_dir(&owner, &stat, 0, &mut remaining)?;
        verify_witness(&owner, &stat, &id.generation)?;
        unlinkat(&owner, STAGE_WITNESS, UnlinkatFlags::NoRemoveDir)?;
        unlink_checked(parent, creator.0.as_str(), &stat)?;
    }
    Ok(())
}

fn verify_witness(dir: &OwnedFd, anchor: &FileStat, generation: &str) -> Result<()> {
    // Device and inode alone are insufficient once a directory has been
    // removed: an unmanaged replacement can get the same inode number.
    ensure!(valid_id(generation), "invalid artifact stage generation");
    let (_, stored) = import_file(dir, anchor, STAGE_WITNESS, generation.len())
        .context("read artifact stage ownership marker")?;
    ensure!(
        stored == generation.as_bytes(),
        "artifact stage ownership marker changed"
    );
    Ok(())
}

fn import_file(
    root: &impl AsFd,
    anchor: &FileStat,
    path: &str,
    limit: usize,
) -> Result<(Identity, Vec<u8>)> {
    let mut parts = path.split('/').peekable();
    let mut current = None;
    let (parent, name) = loop {
        let part = parts.next().context("missing artifact path component")?;
        let parent = current.as_ref().map_or_else(|| root.as_fd(), AsFd::as_fd);
        if parts.peek().is_none() {
            break (parent, part);
        }
        let next = open_dir(&parent, part).context("open artifact input directory")?;
        check_device(&fstat(&next)?, anchor)?;
        current = Some(next);
    };
    let before = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    check_input(&before, anchor, limit)?;
    let mut file = File::from(openat(parent, name, FILE_FLAGS, Mode::empty())?);
    let opened = fstat(&file)?;
    check_input(&opened, anchor, limit)?;
    ensure!(
        Identity::from_stat(&before) == Identity::from_stat(&opened),
        "artifact input changed while opening"
    );
    let modified = file.metadata()?.modified()?;
    let mut bytes = Vec::with_capacity(opened.st_size as usize);
    (&mut file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
    let after = fstat(&file)?;
    check_input(&after, anchor, limit)?;
    ensure!(bytes.len() <= limit, "artifact input exceeds size limit");
    ensure!(
        bytes.len() == opened.st_size as usize
            && after.st_size == opened.st_size
            && file.metadata()?.modified()? == modified,
        "artifact input changed while reading"
    );
    Ok((Identity::from_stat(&opened), bytes))
}

fn kind(stat: &FileStat) -> SFlag {
    SFlag::from_bits_truncate(stat.st_mode)
}

fn check_input(stat: &FileStat, anchor: &FileStat, limit: usize) -> Result<()> {
    check_device(stat, anchor)?;
    ensure!(
        kind(stat) == SFlag::S_IFREG && stat.st_nlink == 1,
        "artifact input must be a regular, singly linked file"
    );
    ensure!(
        stat.st_size >= 0 && stat.st_size as u64 <= limit as u64,
        "artifact input exceeds size limit"
    );
    Ok(())
}

fn clear_dir(fd: &OwnedFd, anchor: &FileStat, depth: usize, remaining: &mut usize) -> Result<()> {
    ensure!(
        depth <= CLEANUP_DEPTH,
        "artifact stage cleanup depth limit exceeded"
    );
    // Use a separate open directory description so iteration and operations
    // on entries are anchored to the same directory without borrowing it mutably.
    let mut listing = Dir::from_fd(open_dir(fd, ".")?)?;
    let mut names = Vec::new();
    for entry in listing.iter() {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..")
            || (depth == 0 && name.to_bytes() == STAGE_WITNESS.as_bytes())
        {
            continue;
        }
        *remaining = remaining
            .checked_sub(1)
            .context("artifact stage cleanup entry limit exceeded")?;
        names.push(name.to_owned());
    }
    for name in names {
        let name = name.as_c_str();
        let stat = fstatat(fd, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
        check_device(&stat, anchor)?;
        if kind(&stat) == SFlag::S_IFDIR {
            let child = open_dir(fd, name)?;
            let opened = fstat(&child)?;
            ensure!(
                Identity::from_stat(&opened) == Identity::from_stat(&stat),
                "artifact stage changed during cleanup"
            );
            ensure!(
                opened.st_uid == geteuid().as_raw(),
                "artifact stage child directory is not owned by daemon user"
            );
            clear_dir(&child, anchor, depth + 1, remaining)?;
        }
        unlink_checked(fd, name, &stat)?;
    }
    Ok(())
}

fn unlink_checked<P: NixPath + ?Sized>(
    parent: &impl AsFd,
    name: &P,
    expected: &FileStat,
) -> Result<()> {
    let stat = fstatat(parent, name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    ensure!(
        Identity::from_stat(&stat) == Identity::from_stat(expected)
            && kind(&stat) == kind(expected),
        "artifact stage changed before unlink"
    );
    let flags = if kind(&stat) == SFlag::S_IFDIR {
        UnlinkatFlags::RemoveDir
    } else {
        UnlinkatFlags::NoRemoveDir
    };
    unlinkat(parent, name, flags)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artifacts::preview::{Asset, ReviewProjection};
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    const OWNER: &str = "00000000000000000000000001";
    const OTHER: &str = "00000000000000000000000002";

    fn fixture() -> (tempfile::TempDir, PathBuf, Store) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("v1");
        let store = Store::open(&root).unwrap();
        (tmp, root, store)
    }

    trait PublishCurrent {
        fn publish_current(
            &self,
            creator: &AgentId,
            key: &str,
            title: &str,
            bundle: Prepared,
        ) -> Result<(Item, PublishChange)>;
    }

    impl PublishCurrent for Store {
        fn publish_current(
            &self,
            creator: &AgentId,
            key: &str,
            title: &str,
            bundle: Prepared,
        ) -> Result<(Item, PublishChange)> {
            let revision = self
                .list_publications(Some(creator))?
                .into_iter()
                .find(|(item, _)| item.key == key)
                .and_then(|(_, publication)| publication);
            self.publish(
                creator,
                key,
                title,
                bundle,
                revision.map_or(PublishIntent::New, PublishIntent::Revise),
            )
        }
    }

    fn prepared(entry: &str, files: &[(&str, &[u8])]) -> Prepared {
        Prepared {
            entry: entry.into(),
            files: files
                .iter()
                .map(|(path, bytes)| Asset {
                    path: (*path).into(),
                    mime: "text/html; charset=utf-8",
                    bytes: bytes.to_vec(),
                })
                .collect(),
            warnings: Vec::new(),
            review: None,
        }
    }

    fn with_review(mut bundle: Prepared, html: &str) -> Prepared {
        bundle.review = Some(ReviewProjection {
            html: html.into(),
            index: "[]".into(),
        });
        bundle
    }

    fn review_bundle(css: &[u8]) -> Prepared {
        let mut bundle = with_review(
            prepared(
                "pages/entry.html",
                &[
                    ("pages/entry.html", b"passive entry"),
                    ("pages/next.html", b"passive non-entry"),
                    ("pages/fake.css", b"mismatched MIME"),
                ],
            ),
            "<p>review entry</p>",
        );
        bundle.files.extend([
            Asset {
                path: "pages/theme.CSS".into(),
                mime: "text/css; charset=utf-8",
                bytes: css.to_vec(),
            },
            Asset {
                path: "pages/image.jpeg".into(),
                mime: "image/jpeg",
                bytes: b"fixture raster".to_vec(),
            },
            Asset {
                path: "pages/no-extension".into(),
                mime: "image/jpeg",
                bytes: b"fixture raster".to_vec(),
            },
        ]);
        bundle
    }

    fn feedback_fixture(
        store: &Store,
        creator: &AgentId,
        edition: i64,
    ) -> (Item, serde_json::Value) {
        let mut bundle = review_bundle(if edition == 1 { b"" } else { b"revision" });
        bundle.review.as_mut().unwrap().index =
            r#"[{"id":1,"kind":"paragraph","text":"Example"}]"#.into();
        let (item, _) = store
            .publish_current(creator, "report", "Draft", bundle)
            .unwrap();
        let payload = serde_json::json!({"notes": [{
            "number": 1,
            "anchor": {"page": item.entry, "edition": edition.to_string(), "node": 1,
                       "kind": "paragraph", "label": "Paragraph 1", "source": "outline",
                       "quote": "Example"},
            "request": "Clarify this."
        }]});
        (item, payload)
    }

    #[test]
    fn ordinary_feedback_inserts_once_and_can_read_a_stale_receipt() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let (item, payload) = feedback_fixture(&store, &creator, 1);
        let id = &item.id;
        let canonical = payload.to_string();
        let body = canonical.as_bytes();
        let submit = |store: &Store, edition, bytes: &[u8]| {
            store
                .submit_feedback(id, edition, bytes, FeedbackRequest::Submit)
                .unwrap()
        };
        assert!(submit(&store, 2, body).is_none());
        let mut wrong = payload.clone();
        wrong["notes"][0]["anchor"]["quote"] = "Different".into();
        assert!(submit(&store, 1, wrong.to_string().as_bytes()).is_none());
        let first = submit(&store, 1, body).unwrap();
        let (target, prompt) = first.prompt.unwrap();
        assert_eq!(target, creator);
        assert_eq!(
            prompt,
            format!("Review comments for report, edition 1.\n{canonical}")
        );
        assert!(!prompt.contains(id));
        assert_eq!((first.status.as_str(), first.attempt), ("received", 0));
        assert!(valid_id(&first.receipt));
        drop(store);
        let store = Store::open(&root).unwrap();
        let duplicate = submit(&store, 1, body).unwrap();
        assert_eq!(duplicate.receipt, first.receipt);
        assert!(duplicate.prompt.is_none());
        assert!(
            store
                .finish_feedback(&duplicate.receipt, 0, "accepted")
                .unwrap()
        );
        feedback_fixture(&store, &creator, 2);
        let duplicate = submit(&store, 1, body).unwrap();
        assert_eq!(duplicate.status, "accepted");
        assert!(duplicate.prompt.is_none());
        assert!(store.remove(&creator, "report").unwrap());
        assert!(submit(&store, 1, body).is_none());
    }

    #[test]
    fn moved_selection_still_requires_the_exact_new_edition_node_and_browser_range() {
        let (_tmp, _root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let publish = |body: &str| {
            let bundle = crate::artifacts::preview::prepare(
                "review.md",
                vec![("review.md".into(), body.as_bytes().to_vec())],
            )
            .unwrap();
            store
                .publish_current(&creator, "report", "Review", bundle)
                .unwrap()
                .0
                .id
        };
        let id = publish("🌱 abc abc");
        let first = store.review(&id, |_| true).unwrap().unwrap();
        assert_eq!(id, publish("🌱 abc xyz\n\n🌱 abc abc"));
        let second = store.review(&id, |_| true).unwrap().unwrap();
        assert_eq!(first.notebook, second.notebook);
        assert_eq!((first.edition, second.edition), (1, 2));

        let submit = |edition, anchor: &serde_json::Value| {
            let body = serde_json::json!({"notes": [{
                "number": 4, "anchor": anchor, "request": "Clarify the second abc."
            }]});
            store
                .submit_feedback(
                    &id,
                    edition,
                    body.to_string().as_bytes(),
                    FeedbackRequest::Submit,
                )
                .unwrap()
        };
        let current = serde_json::json!({
            "page":"review.md", "edition":"2", "node":2, "kind":"selection",
            "label":"Selection in Paragraph 2", "source":"rendered",
            "context":"🌱 abc abc", "quote":"abc", "start":7, "end":10
        });
        assert!(submit(1, &current).is_none());
        for (key, value) in [
            ("edition", "1".into()),
            ("node", 1.into()),
            ("start", 6.into()),
            ("page", "other.md".into()),
            ("context", "🌱 abc xyz".into()),
            ("proof", "local only".into()),
        ] {
            let mut wrong = current.clone();
            wrong[key] = value;
            assert!(submit(2, &wrong).is_none(), "{key}");
        }
        let accepted = submit(2, &current).unwrap();
        assert_eq!(accepted.prompt.unwrap().0, creator);
        let duplicate = submit(2, &current).unwrap();
        assert_eq!(duplicate.receipt, accepted.receipt);
        assert!(duplicate.prompt.is_none());
    }

    #[test]
    fn legacy_held_feedback_can_only_be_claimed_for_current_edition() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let (item, stale) = feedback_fixture(&store, &creator, 1);
        let id = &item.id;
        let stale = stale.to_string();
        let first = store
            .submit_feedback(id, 1, stale.as_bytes(), FeedbackRequest::Submit)
            .unwrap()
            .unwrap();
        assert!(store.finish_feedback(&first.receipt, 0, "held").unwrap());
        let (_, current) = feedback_fixture(&store, &creator, 2);
        let canonical = current.to_string();
        let second = store
            .submit_feedback(id, 2, canonical.as_bytes(), FeedbackRequest::Submit)
            .unwrap()
            .unwrap();
        assert!(store.finish_feedback(&second.receipt, 0, "held").unwrap());
        // Simulate a DB from before the additive retry state existed.
        store
            .db()
            .unwrap()
            .execute_batch("DROP TABLE feedback_attempts")
            .unwrap();
        drop(store);
        let store = Store::open(&root).unwrap();
        let check = |edition, bytes: &[u8], receipt: &str| {
            store
                .submit_feedback(id, edition, bytes, FeedbackRequest::Check(receipt.into()))
                .unwrap()
        };
        let retry = |edition, bytes: &[u8], receipt: &str| {
            store
                .submit_feedback(
                    id,
                    edition,
                    bytes,
                    FeedbackRequest::Retry {
                        receipt: receipt.into(),
                        attempt: 0,
                    },
                )
                .unwrap()
        };
        let prior = check(1, stale.as_bytes(), &first.receipt).unwrap();
        assert_eq!((prior.status.as_str(), prior.attempt), ("held", 0));
        assert!(prior.prompt.is_none());
        assert!(retry(1, stale.as_bytes(), &first.receipt).is_none());
        assert!(check(2, canonical.as_bytes(), &first.receipt).is_none());
        assert!(retry(2, canonical.as_bytes(), &first.receipt).is_none());
        let mut changed = current.clone();
        changed["notes"][0]["request"] = "A different valid request".into();
        let changed = changed.to_string();
        assert!(check(2, changed.as_bytes(), &second.receipt).is_none());
        assert!(retry(2, changed.as_bytes(), &second.receipt).is_none());
        assert_eq!(
            store
                .db()
                .unwrap()
                .query_row("SELECT count(*) FROM feedback", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        // The same batch need not use the same JSON whitespace on the wire.
        let pretty = serde_json::to_string_pretty(&current).unwrap();
        let claim = retry(2, pretty.as_bytes(), &second.receipt).unwrap();
        assert_eq!(claim.receipt, second.receipt);
        assert_eq!((claim.status.as_str(), claim.attempt), ("received", 1));
        assert_eq!(claim.prompt.unwrap(), (creator, second.prompt.unwrap().1));
    }

    #[test]
    fn feedback_claims_are_durable_and_do_not_reoffer_same_or_unconfirmed_attempts() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let (item, payload) = feedback_fixture(&store, &creator, 1);
        let canonical = payload.to_string();
        let submit = |store: &Store, request| {
            store
                .submit_feedback(&item.id, 1, canonical.as_bytes(), request)
                .unwrap()
        };
        let first = submit(&store, FeedbackRequest::Submit).unwrap();
        let retry = |store: &Store, attempt| {
            submit(
                store,
                FeedbackRequest::Retry {
                    receipt: first.receipt.clone(),
                    attempt,
                },
            )
        };
        let check =
            |store: &Store| submit(store, FeedbackRequest::Check(first.receipt.clone())).unwrap();
        assert!(retry(&store, 0).is_none()); // Received is not proof of no effect.
        assert!(store.finish_feedback(&first.receipt, 0, "held").unwrap());
        let claim = retry(&store, 0).unwrap();
        assert!(claim.prompt.is_some());
        assert_eq!((claim.status.as_str(), claim.attempt), ("received", 1));
        drop(store);
        let store = Store::open(&root).unwrap();
        let saved = check(&store);
        assert_eq!((saved.status.as_str(), saved.attempt), ("received", 1));
        assert!(saved.prompt.is_none());
        assert!(retry(&store, 0).is_none());
        assert!(retry(&store, 1).is_none());
        assert!(!store.finish_feedback(&first.receipt, 0, "held").unwrap());
        assert!(store.finish_feedback(&first.receipt, 1, "held").unwrap());
        assert!(retry(&store, 0).is_none()); // Now held, but not attempt zero.
        let duplicate = submit(&store, FeedbackRequest::Submit).unwrap();
        assert_eq!((duplicate.status.as_str(), duplicate.attempt), ("held", 1));
        assert!(duplicate.prompt.is_none());
        assert_eq!(check(&store).attempt, 1);
        let next = retry(&store, 1).unwrap();
        assert!(next.prompt.is_some());
        assert_eq!((next.status.as_str(), next.attempt), ("received", 2));
        assert!(
            store
                .finish_feedback(&first.receipt, 2, "accepted")
                .unwrap()
        );
        assert!(retry(&store, 1).is_none());
        assert!(retry(&store, 2).is_none());
        let accepted = check(&store);
        assert_eq!(
            (accepted.status.as_str(), accepted.attempt),
            ("accepted", 2)
        );
        assert!(accepted.prompt.is_none());
        assert!(store.remove(&creator, "report").unwrap());
        assert!(submit(&store, FeedbackRequest::Check(first.receipt)).is_none());
        assert_eq!(
            store
                .db()
                .unwrap()
                .query_row("SELECT count(*) FROM feedback_attempts", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn atomically_replaces_bundle_and_preserves_read_link() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let other = AgentId::from(OTHER);
        let (first, change) = store
            .publish_current(
                &creator,
                "report",
                "Draft",
                prepared(
                    "first.html",
                    &[("first.html", b"draft"), ("omitted.html", b"old")],
                ),
            )
            .unwrap();
        assert_eq!(change, PublishChange::Created);
        assert!(valid_id(&first.id));
        let (other_item, _) = store
            .publish_current(
                &other,
                "report",
                "Other",
                prepared("first.html", &[("first.html", b"other")]),
            )
            .unwrap();
        assert_ne!(first.id, other_item.id);
        let (updated, change) = store
            .publish_current(
                &creator,
                "report",
                "Reviewed",
                prepared("next.html", &[("next.html", b"new")]),
            )
            .unwrap();
        assert_eq!(change, PublishChange::Revised);
        assert_eq!(first.id, updated.id);
        assert_eq!(updated.creator, creator);
        assert_eq!(updated.key, "report");
        assert!(updated.updated_at_ms >= first.updated_at_ms);
        assert_eq!(store.list(Some(&creator)).unwrap().len(), 1);
        assert_eq!(store.list(None).unwrap().len(), 2);
        assert!(
            store
                .asset(&first.id, "omitted.html", false)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .asset(&first.id, "next.html", false)
                .unwrap()
                .unwrap()
                .bytes,
            b"new"
        );
        let head = store.asset(&first.id, "next.html", true).unwrap().unwrap();
        assert_eq!(head.mime, "text/html; charset=utf-8");
        assert_eq!(head.len, 3);
        assert!(head.bytes.is_empty());

        let catalog_key = store.catalog_key().to_owned();
        drop(store);
        let store = Store::open(&root).unwrap();
        assert_eq!(store.catalog_key(), catalog_key);
        let row = store.item(&first.id).unwrap().unwrap();
        assert_eq!(row.entry, "next.html");
        assert_eq!(row.title, "Reviewed");
        assert!(store.remove(&creator, "report").unwrap());
        assert!(!store.remove(&creator, "report").unwrap());
        assert!(store.item(&first.id).unwrap().is_none());
        assert!(
            store
                .asset(&first.id, "next.html", false)
                .unwrap()
                .is_none()
        );
        assert!(store.item(&other_item.id).unwrap().is_some());
        let (recreated, _) = store
            .publish_current(
                &creator,
                "report",
                "Recreated",
                prepared("next.html", &[("next.html", b"new")]),
            )
            .unwrap();
        assert_ne!(recreated.id, first.id);
    }

    #[test]
    fn changed_publication_requires_exact_current_revision_and_noop_is_inert() {
        let (_tmp, _root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let (item, created) = store
            .publish(
                &creator,
                "report",
                "Report",
                review_bundle(b"old styles"),
                PublishIntent::New,
            )
            .unwrap();
        assert_eq!(created, PublishChange::Created);
        let first = store.review(&item.id, |_| true).unwrap().unwrap();
        let target = ArtifactPublication {
            instance: first.notebook.clone(),
            edition: first.edition,
        };
        store
            .db()
            .unwrap()
            .execute(
                "UPDATE items SET updated_at_ms = 1 WHERE id = ?1",
                [&item.id],
            )
            .unwrap();
        let (same, change) = store
            .publish(
                &creator,
                "report",
                "Report",
                review_bundle(b"old styles"),
                PublishIntent::RetryOnly,
            )
            .unwrap();
        assert_eq!(change, PublishChange::Unchanged);
        assert_eq!(same.updated_at_ms, 1);

        let frozen = store
            .publish(
                &creator,
                "report",
                "Report",
                review_bundle(b"new styles"),
                PublishIntent::New,
            )
            .unwrap_err();
        assert!(frozen.to_string().contains(FROZEN_REVIEW));
        let mut stale = target.clone();
        stale.edition += 1;
        let refused = store
            .publish(
                &creator,
                "report",
                "Report",
                review_bundle(b"new styles"),
                PublishIntent::Revise(stale),
            )
            .unwrap_err();
        assert!(refused.to_string().contains(FROZEN_REVIEW));
        assert_eq!(store.item(&item.id).unwrap().unwrap().updated_at_ms, 1);
        assert_eq!(
            store.review(&item.id, |_| true).unwrap().unwrap().edition,
            1
        );
        assert_eq!(
            store
                .asset(&item.id, "pages/theme.CSS", false)
                .unwrap()
                .unwrap()
                .bytes,
            b"old styles"
        );

        let (updated, change) = store
            .publish(
                &creator,
                "report",
                "Report",
                review_bundle(b"new styles"),
                PublishIntent::Revise(target.clone()),
            )
            .unwrap();
        assert_eq!(change, PublishChange::Revised);
        assert_eq!(updated.id, item.id);
        assert_eq!(
            store.review(&item.id, |_| true).unwrap().unwrap().edition,
            2
        );
        assert_eq!(
            store
                .asset(&item.id, "pages/theme.CSS", false)
                .unwrap()
                .unwrap()
                .bytes,
            b"new styles"
        );
        assert!(
            store
                .publish(
                    &creator,
                    "report",
                    "Report",
                    review_bundle(b"third styles"),
                    PublishIntent::Revise(target),
                )
                .is_err()
        );
    }

    #[test]
    fn a_revoked_import_cannot_recreate_an_unpublished_review() {
        let (_tmp, _root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let publish = |intent| {
            store.publish(
                &creator,
                "report",
                "Report",
                review_bundle(b"entry"),
                intent,
            )
        };
        let (old, _) = publish(PublishIntent::New).unwrap();
        let prior = store.review(&old.id, |_| true).unwrap().unwrap();
        store.remove(&creator, "report").unwrap();
        assert!(
            publish(PublishIntent::Revise(ArtifactPublication {
                instance: prior.notebook,
                edition: prior.edition
            }))
            .is_err()
        );
        assert!(publish(PublishIntent::RetryOnly).is_err());
        let (new, change) = publish(PublishIntent::New).unwrap();
        assert_eq!(change, PublishChange::Created);
        assert_ne!(new.id, old.id);
    }

    #[test]
    fn review_reads_pin_entry_and_media_to_the_current_edition() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let alive = |id: &AgentId| id == &creator;
        let (item, _) = store
            .publish_current(&creator, "report", "Report", review_bundle(b"old styles"))
            .unwrap();
        let first = store.review(&item.id, alive).unwrap().unwrap();
        assert_eq!(first.edition, 1);
        assert!(valid_notebook(&first.notebook));
        assert!(!valid_id(&first.notebook));
        assert_eq!(first.index.as_deref(), Some("[]"));
        assert!(store.review(&first.notebook, alive).unwrap().is_none());
        assert!(store.review(&item.id, |_| false).unwrap().is_none());
        for head in [false, true] {
            assert!(matches!(
                store.review_resource(&item.id, 1, &item.entry, head, alive).unwrap(),
                Some(ReviewResource::Document {html, index, notebook})
                    if html == "<p>review entry</p>" && index == "[]" && notebook == first.notebook
            ));
            assert!(matches!(
                store.review_resource(&item.id, 1, "pages/theme.CSS", head, alive).unwrap(),
                Some(ReviewResource::Asset(asset))
                    if asset.mime == "text/css; charset=utf-8" && asset.len == 10
                        && asset.bytes == if head { b"".as_slice() } else { b"old styles".as_slice() }
            ));
            assert!(matches!(
                store.review_resource(&item.id, 1, "pages/image.jpeg", head, alive).unwrap(),
                Some(ReviewResource::Asset(asset)) if asset.mime == "image/jpeg"
            ));
            for path in [
                "pages/next.html",
                "pages/fake.css",
                "pages/no-extension",
                "pages/missing.png",
                "pages/../pages/image.jpeg",
            ] {
                assert!(
                    store
                        .review_resource(&item.id, 1, path, head, alive)
                        .unwrap()
                        .is_none()
                );
            }
            for path in [item.entry.as_str(), "pages/theme.CSS"] {
                assert!(
                    store
                        .review_resource(&item.id, 1, path, head, |_| false)
                        .unwrap()
                        .is_none()
                );
                assert!(
                    store
                        .review_resource(&first.notebook, 1, path, head, alive)
                        .unwrap()
                        .is_none()
                );
            }
        }
        let (same, change) = store
            .publish_current(&creator, "report", "Report", review_bundle(b"old styles"))
            .unwrap();
        assert_eq!(change, PublishChange::Unchanged);
        assert_eq!(same.id, item.id);
        assert_eq!(store.review(&item.id, alive).unwrap().unwrap().edition, 1);
        store
            .publish_current(&creator, "report", "Updated", review_bundle(b"new styles"))
            .unwrap();
        drop(store);
        let store = Store::open(&root).unwrap();
        let latest = store.review(&item.id, alive).unwrap().unwrap();
        assert_eq!(latest.item.title, "Updated");
        assert_eq!(latest.edition, 2);
        assert_eq!(latest.notebook, first.notebook);
        for stale in [-1, 0, 1, 3, 4] {
            for path in [item.entry.as_str(), "pages/theme.CSS", "pages/image.jpeg"] {
                assert!(
                    store
                        .review_resource(&item.id, stale, path, false, alive)
                        .unwrap()
                        .is_none()
                );
            }
        }
        assert!(matches!(
            store.review_resource(&item.id, 2, "pages/theme.CSS", false, alive).unwrap(),
            Some(ReviewResource::Asset(asset)) if asset.bytes == b"new styles"
        ));
        assert!(store.remove(&creator, "report").unwrap());
        assert!(store.review(&item.id, alive).unwrap().is_none());
        assert!(
            store
                .review_resource(&item.id, 2, &item.entry, false, alive)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .db()
                .unwrap()
                .query_row("SELECT count(*) FROM review_editions", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let (recreated, _) = store
            .publish_current(
                &creator,
                "report",
                "Recreated",
                review_bundle(b"new styles"),
            )
            .unwrap();
        let current = store.review(&recreated.id, alive).unwrap().unwrap();
        assert_ne!(recreated.id, item.id);
        assert_ne!(current.notebook, first.notebook);
        assert_eq!(current.edition, 1);
    }

    #[test]
    fn migration_keeps_legacy_read_links_and_initializes_a_stable_notebook() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let (legacy, _) = store
            .publish_current(&creator, "report", "Legacy", review_bundle(b"old styles"))
            .unwrap();
        let catalog_key = store.catalog_key().to_owned();
        // The baseline schema has these same items/assets/settings tables,
        // but no edition table or review bytes accounted in item.byte_count.
        store.db().unwrap().execute_batch(
            "DROP TRIGGER invalidate_review_on_replace;
             DROP TABLE review_editions;
             UPDATE items SET byte_count = (SELECT sum(length(bytes)) FROM assets WHERE id = items.id);",
        ).unwrap();
        drop(store);
        let store = Store::open(&root).unwrap();
        assert_eq!(store.catalog_key(), catalog_key);
        let first = store.review(&legacy.id, |_| true).unwrap().unwrap();
        assert_eq!(first.item.id, legacy.id);
        assert_eq!(first.edition, 1);
        assert!(first.index.is_none());
        assert_eq!(
            store
                .asset(&legacy.id, &legacy.entry, false)
                .unwrap()
                .unwrap()
                .bytes,
            b"passive entry"
        );
        for path in [legacy.entry.as_str(), "pages/theme.CSS"] {
            assert!(
                store
                    .review_resource(&legacy.id, 1, path, false, |_| true)
                    .unwrap()
                    .is_none()
            );
        }
        drop(store);
        let store = Store::open(&root).unwrap();
        let again = store.review(&legacy.id, |_| true).unwrap().unwrap();
        assert_eq!(again.notebook, first.notebook);
        store
            .publish_current(
                &creator,
                "report",
                "Republished",
                review_bundle(b"new styles"),
            )
            .unwrap();
        let latest = store.review(&legacy.id, |_| true).unwrap().unwrap();
        assert_eq!(latest.edition, 2);
        assert_eq!(latest.notebook, first.notebook);
        assert!(latest.index.is_some());
    }

    #[test]
    fn legacy_replacement_is_blocked_without_bumping_the_current_edition() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let (first, _) = store
            .publish_current(&creator, "report", "Report", review_bundle(b"old styles"))
            .unwrap();
        let previous = store.review(&first.id, |_| true).unwrap().unwrap();
        assert_eq!(previous.edition, 1);
        drop(store);

        // A pre-0.1.9 daemon's startup DDL uses IF NOT EXISTS with the same
        // AFTER-trigger name. It must not replace the guard added by Store.
        let legacy = Connection::open(root.join(DB_NAME)).unwrap();
        legacy
            .execute_batch(
                "CREATE TRIGGER IF NOT EXISTS invalidate_review_on_replace
                 AFTER UPDATE OF entry ON items BEGIN
                     UPDATE review_editions SET edition = edition + 1, html = NULL, node_index = NULL
                     WHERE id = NEW.id;
                 END;",
            )
            .unwrap();
        let blocked = legacy.execute(
            "INSERT INTO items (id, creator, key, title, entry, updated_at_ms, byte_count)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(creator, key) DO UPDATE SET title = excluded.title, entry = excluded.entry,
                 updated_at_ms = excluded.updated_at_ms, byte_count = excluded.byte_count",
            params![
                first.id,
                creator.0,
                first.key,
                first.title,
                first.entry,
                first.updated_at_ms as i64,
                18
            ],
        );
        assert!(
            blocked
                .unwrap_err()
                .to_string()
                .contains("explicit revision")
        );
        drop(legacy);

        let store = Store::open(&root).unwrap();
        let still_current = store.review(&first.id, |_| true).unwrap().unwrap();
        assert_eq!(still_current.notebook, previous.notebook);
        assert_eq!(still_current.edition, previous.edition);
        assert_eq!(still_current.index, previous.index);
        assert_eq!(
            store
                .asset(&first.id, "pages/theme.CSS", false)
                .unwrap()
                .unwrap()
                .bytes,
            b"old styles"
        );

        let (_, change) = store
            .publish_current(&creator, "report", "Restored", review_bundle(b"final CSS"))
            .unwrap();
        assert_eq!(change, PublishChange::Revised);
        let revised = store.review(&first.id, |_| true).unwrap().unwrap();
        assert_eq!(revised.notebook, previous.notebook);
        assert_eq!(revised.edition, 2);
        assert!(revised.index.is_some());
        assert_eq!(
            store
                .db()
                .unwrap()
                .query_row(
                    "SELECT value FROM settings WHERE name = 'publication_write'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
            "deny"
        );
    }

    #[test]
    fn adopts_a_publication_inserted_by_a_legacy_writer_after_open() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let id = random_id().unwrap();
        let mut legacy = Connection::open(root.join(DB_NAME)).unwrap();
        let tx = legacy.transaction().unwrap();
        tx.execute(
            "INSERT INTO items (id, creator, key, title, entry, updated_at_ms, byte_count)
             VALUES (?1, ?2, 'report', 'Old', 'legacy.html', 1, 3)",
            params![id, creator.0],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO assets (id, path, mime, bytes)
             VALUES (?1, 'legacy.html', 'text/html; charset=utf-8', ?2)",
            params![id, b"old"],
        )
        .unwrap();
        tx.commit().unwrap();

        // The passive link already works, without guessing a review rendition.
        assert!(store.review(&id, |_| true).unwrap().is_none());
        assert_eq!(
            store
                .asset(&id, "legacy.html", false)
                .unwrap()
                .unwrap()
                .bytes,
            b"old"
        );
        let refused = store
            .publish_current(&creator, "report", "Updated", review_bundle(b"new styles"))
            .unwrap_err();
        assert!(refused.to_string().contains("Published review is frozen"));
        assert_eq!(store.item(&id).unwrap().unwrap().title, "Old");
        assert_eq!(
            store
                .asset(&id, "legacy.html", false)
                .unwrap()
                .unwrap()
                .bytes,
            b"old"
        );
        assert!(store.review(&id, |_| true).unwrap().is_none());
        assert!(store.remove(&creator, "report").unwrap());
        let (replacement, change) = store
            .publish_current(&creator, "report", "Updated", review_bundle(b"new styles"))
            .unwrap();
        assert_eq!(change, PublishChange::Created);
        assert_ne!(replacement.id, id);
        let view = store.review(&replacement.id, |_| true).unwrap().unwrap();
        assert_eq!(view.edition, 1);
        assert!(valid_notebook(&view.notebook));
    }

    #[test]
    fn insertion_failure_rolls_back_metadata_and_files() {
        let (_tmp, _root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let (item, _) = store
            .publish_current(
                &creator,
                "report",
                "Draft",
                with_review(
                    prepared("first.html", &[("first.html", b"old")]),
                    "old review",
                ),
            )
            .unwrap();
        let first = store.review(&item.id, |_| true).unwrap().unwrap();
        store.db().unwrap().execute_batch(
            "CREATE TEMP TRIGGER simulated_failure BEFORE INSERT ON assets
             WHEN NEW.path = 'stop.html' BEGIN SELECT RAISE(ABORT, 'simulated insert failure'); END;",
        ).unwrap();
        let result = store.publish_current(
            &creator,
            "report",
            "Revision",
            with_review(
                prepared(
                    "next.html",
                    &[("next.html", b"new"), ("stop.html", b"failed")],
                ),
                "new review",
            ),
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("simulated insert failure")
        );
        assert_eq!(store.item(&item.id).unwrap().unwrap().title, "Draft");
        assert_eq!(
            store
                .asset(&item.id, "first.html", false)
                .unwrap()
                .unwrap()
                .bytes,
            b"old"
        );
        assert!(store.asset(&item.id, "next.html", false).unwrap().is_none());
        let after = store.review(&item.id, |_| true).unwrap().unwrap();
        assert_eq!(after.notebook, first.notebook);
        assert_eq!(after.edition, first.edition);
        assert!(matches!(
            store.review_resource(&item.id, 1, "first.html", false, |_| true).unwrap(),
            Some(ReviewResource::Document { html, .. }) if html == "old review"
        ));
        assert!(
            store
                .review_resource(&item.id, 2, "next.html", false, |_| true)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn reads_only_explicit_bounded_regular_files() {
        let (_tmp, _root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let stage = store.ensure_stage(&creator).unwrap();
        assert_eq!(store.ensure_stage(&creator).unwrap(), stage);
        let key = stage.join("report");
        fs::create_dir_all(key.join("images")).unwrap();
        fs::write(key.join("index.html"), b"page").unwrap();
        fs::write(key.join("images/image.png"), b"image").unwrap();
        fs::write(key.join("not-listed.html"), b"not imported").unwrap();
        let manifest = vec!["index.html".into(), "images/image.png".into()];
        assert_eq!(
            store
                .read_stage(&creator, "report", "index.html", &manifest)
                .unwrap(),
            vec![
                ("index.html".into(), b"page".to_vec()),
                ("images/image.png".into(), b"image".to_vec())
            ]
        );
        assert!(
            store
                .read_stage(&creator, "report", "not-listed.html", &manifest)
                .is_err()
        );
        symlink("index.html", key.join("alias.html")).unwrap();
        fs::hard_link(key.join("index.html"), key.join("duplicate.html")).unwrap();
        for path in ["alias.html", "duplicate.html", "images"] {
            assert!(
                store
                    .read_stage(&creator, "report", path, &[path.into()])
                    .is_err()
            );
        }
        File::create(key.join("large.html"))
            .unwrap()
            .set_len(MAX_FILE_BYTES as u64 + 1)
            .unwrap();
        assert!(
            store
                .read_stage(&creator, "report", "large.html", &["large.html".into()])
                .is_err()
        );
    }

    #[test]
    fn reconciles_recorded_stages_and_never_adopts_unmanaged_directories() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let other = AgentId::from(OTHER);
        let live_stage = store.ensure_stage(&creator).unwrap();
        let dead_stage = store.ensure_stage(&other).unwrap();
        fs::create_dir(dead_stage.join("report")).unwrap();
        fs::write(dead_stage.join("report/doc.html"), b"staged").unwrap();
        symlink(&live_stage, dead_stage.join("link")).unwrap();
        fs::write(live_stage.join("keep"), b"keep").unwrap();
        let (orphan, _) = store
            .publish_current(
                &other,
                "report",
                "Other",
                prepared("doc.html", &[("doc.html", b"published")]),
            )
            .unwrap();
        let unmanaged = AgentId::from("00000000000000000000000003");
        let unmanaged_path = store.stage_path(&unmanaged);
        fs::create_dir(&unmanaged_path).unwrap();
        assert!(store.ensure_stage(&unmanaged).is_err());
        drop(store);
        let store = Store::open(&root).unwrap();
        store.reconcile(&HashSet::from([creator.clone()])).unwrap();
        assert!(store.item(&orphan.id).unwrap().is_none());
        assert!(!dead_stage.exists());
        assert!(unmanaged_path.exists());
        assert_eq!(fs::read(live_stage.join("keep")).unwrap(), b"keep");
        store.reap(&creator).unwrap();
        assert!(!live_stage.exists());
    }

    #[test]
    fn reap_refuses_an_unwitnessed_stage_even_with_the_recorded_inode() {
        let (_tmp, _root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let stage = store.ensure_stage(&creator).unwrap();
        let marker = stage.join(STAGE_WITNESS);
        let generation = fs::read(&marker).unwrap();
        let (item, _) = store
            .publish_current(
                &creator,
                "report",
                "Draft",
                prepared("index.html", &[("index.html", b"old")]),
            )
            .unwrap();
        fs::remove_file(&marker).unwrap();
        fs::write(stage.join("keep"), b"keep").unwrap();
        assert_eq!(store.reap(&creator).unwrap(), StageCleanup::Deferred);
        assert_eq!(fs::read(stage.join("keep")).unwrap(), b"keep");
        assert!(store.item(&item.id).unwrap().is_none());
        fs::write(&marker, generation).unwrap();
        store.reap(&creator).unwrap();
        assert!(!stage.exists());
    }

    #[test]
    fn reconcile_defers_replaced_stage_without_hiding_live_items() {
        let (_tmp, root, store) = fixture();
        let live = AgentId::from(OWNER);
        let dead = AgentId::from(OTHER);
        let stage = store.ensure_stage(&dead).unwrap();
        let moved = root.join("moved-stage");
        fs::rename(&stage, &moved).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
        let (orphan, _) = store
            .publish_current(
                &dead,
                "report",
                "Orphan",
                prepared("index.html", &[("index.html", b"old")]),
            )
            .unwrap();
        let (current, _) = store
            .publish_current(
                &live,
                "report",
                "Current",
                prepared("index.html", &[("index.html", b"good")]),
            )
            .unwrap();
        let live_agents = HashSet::from([live]);
        drop(store);
        let store = Store::open(&root).unwrap();
        assert_eq!(store.reconcile(&live_agents).unwrap(), 1);
        assert!(store.item(&orphan.id).unwrap().is_none());
        assert_eq!(
            store
                .list(None)
                .unwrap()
                .into_iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            [current.id]
        );
        assert!(stage.is_dir());
        fs::remove_dir(&stage).unwrap();
        fs::rename(&moved, &stage).unwrap();
        assert_eq!(store.reconcile(&live_agents).unwrap(), 0);
        assert!(!stage.exists());
    }

    #[test]
    fn database_is_private_and_reopen_refuses_nonprivate_or_aliased_leaf() {
        let (_tmp, root, store) = fixture();
        drop(store);
        let db = root.join(DB_NAME);
        let alias = root.join("alias");
        let permissions = fs::metadata(&db).unwrap().permissions();
        assert_eq!(permissions.mode() & 0o7777, 0o600);
        fs::set_permissions(&db, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(Store::open(&root).is_err());
        assert_eq!(
            fs::metadata(&db).unwrap().permissions().mode() & 0o7777,
            0o640
        );
        fs::set_permissions(&db, permissions).unwrap();
        fs::hard_link(&db, &alias).unwrap();
        assert!(Store::open(&root).is_err());
        fs::remove_file(&db).unwrap();
        symlink(&alias, &db).unwrap();
        assert!(Store::open(&root).is_err());
    }

    #[test]
    fn quota_counts_replacement_not_prior_plus_current() {
        let (_tmp, _root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let (item, _) = store
            .publish_current(
                &creator,
                "report",
                "Draft",
                prepared("index.html", &[("index.html", b"old")]),
            )
            .unwrap();
        store
            .db()
            .unwrap()
            .execute(
                "UPDATE items SET byte_count = ?1 WHERE id = ?2",
                params![MAX_LIVE_BYTES, &item.id],
            )
            .unwrap();
        assert_eq!(
            store
                .publish_current(
                    &creator,
                    "other",
                    "Other",
                    prepared("index.html", &[("index.html", b"new")])
                )
                .unwrap_err()
                .to_string(),
            "artifact byte quota exceeded"
        );
        let (replacement, change) = store
            .publish_current(
                &creator,
                "report",
                "Replacement",
                prepared("index.html", &[("index.html", b"new")]),
            )
            .unwrap();
        assert_eq!(change, PublishChange::Revised);
        assert_eq!(replacement.id, item.id);
    }

    #[test]
    fn replacement_at_count_quota_keeps_diagnostic_precedence() {
        let (_tmp, _, store) = fixture();
        let creator = AgentId::from(OWNER);
        let bundle = || prepared("index.html", &[("index.html", b"new")]);
        let (item, _) = store
            .publish_current(&creator, "report", "Report", bundle())
            .unwrap();
        store.db().unwrap().execute(
            "WITH RECURSIVE slots(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM slots WHERE n < ?1)
             INSERT INTO items (id, creator, key, title, entry, updated_at_ms, byte_count)
             SELECT printf('%032d', n), ?2, printf('stub-%d', n), 'Stub', 'index.html', 1, 0 FROM slots",
            params![MAX_ITEMS - 1, &creator.0],
        ).unwrap();
        store
            .db()
            .unwrap()
            .execute(
                "UPDATE items SET byte_count = ?1 WHERE id = ?2",
                params![MAX_LIVE_BYTES, item.id],
            )
            .unwrap();
        assert_eq!(
            store
                .publish_current(&creator, "other", "Other", bundle())
                .unwrap_err()
                .to_string(),
            "artifact count quota exceeded"
        );
        let (replacement, change) = store
            .publish_current(&creator, "report", "Updated", bundle())
            .unwrap();
        assert_eq!(change, PublishChange::Revised);
        assert_eq!(replacement.id, item.id);
    }

    #[test]
    fn exhausted_edition_keeps_the_live_publication_and_diagnostic() {
        let (_tmp, _, store) = fixture();
        let creator = AgentId::from(OWNER);
        let (item, _) = store
            .publish_current(&creator, "report", "Before", review_bundle(b"before"))
            .unwrap();
        store
            .db()
            .unwrap()
            .execute(
                "UPDATE review_editions SET edition = ?1 WHERE id = ?2",
                params![i64::MAX - 1, item.id],
            )
            .unwrap();
        store
            .publish_current(&creator, "report", "Last", review_bundle(b"last"))
            .unwrap();
        assert_eq!(
            store
                .publish_current(&creator, "report", "Exhausted", review_bundle(b"exhausted"))
                .unwrap_err()
                .to_string(),
            "artifact edition exhausted"
        );
        let view = store.review(&item.id, |_| true).unwrap().unwrap();
        assert_eq!(view.item.title, "Last");
        assert_eq!(view.edition, i64::MAX);
        assert!(matches!(
            store.review_resource(&item.id, i64::MAX, "pages/theme.CSS", false, |_| true).unwrap(),
            Some(ReviewResource::Asset(asset)) if asset.bytes == b"last"
        ));
    }

    #[test]
    fn replacement_rejects_unreadable_prior_rows() {
        let creator = AgentId::from(OWNER);
        for (corrupt, column) in [
            ("UPDATE items SET byte_count = x'00'", "byte_count"),
            ("UPDATE review_editions SET notebook = x'00'", "notebook"),
        ] {
            let (_tmp, _, store) = fixture();
            let publish =
                || store.publish_current(&creator, "report", "Report", review_bundle(b"styles"));
            publish().unwrap();
            store.db().unwrap().execute_batch(corrupt).unwrap();
            assert!(matches!(
                publish().unwrap_err().downcast::<rusqlite::Error>().unwrap(),
                rusqlite::Error::InvalidColumnType(_, name, rusqlite::types::Type::Blob)
                    if name == column
            ));
        }
    }

    #[test]
    fn derived_projection_differences_do_not_change_an_exact_publication() {
        let (_tmp, _, store) = fixture();
        let creator = AgentId::from(OWNER);
        let make_bundle =
            || with_review(prepared("index.html", &[("index.html", b"old")]), "review");
        let (item, change) = store
            .publish_current(&creator, "report", "Report", make_bundle())
            .unwrap();
        assert_eq!(change, PublishChange::Created);
        let view = store.review(&item.id, |_| true).unwrap().unwrap();
        let read_count = || {
            store
                .db()
                .unwrap()
                .query_row(
                    "SELECT byte_count FROM items WHERE id = ?1",
                    [&item.id],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap()
        };
        assert_eq!(read_count(), 11); // Three passive bytes, six review bytes, two index bytes.
        let (other, _) = store
            .publish_current(&creator, "other", "Other", make_bundle())
            .unwrap();
        store
            .db()
            .unwrap()
            .execute(
                "UPDATE items SET byte_count = ?1 WHERE id = ?2",
                params![MAX_LIVE_BYTES - 3, &other.id],
            )
            .unwrap();
        let (_, change) = store
            .publish_current(&creator, "report", "Report", make_bundle())
            .unwrap();
        assert_eq!(change, PublishChange::Unchanged);
        let second = store.review(&item.id, |_| true).unwrap().unwrap();
        assert_eq!(second.edition, 1);
        assert_eq!(second.notebook, view.notebook);
        assert_eq!(second.index, view.index);
        assert_eq!(read_count(), 11);
        assert!(
            store
                .review_resource(&item.id, 1, &item.entry, false, |_| true)
                .unwrap()
                .is_some()
        );
        store.remove(&creator, "other").unwrap();

        let mut over_index = make_bundle();
        over_index.review.as_mut().unwrap().index = "x".repeat(MAX_REVIEW_INDEX_BYTES + 1);
        let (_, change) = store
            .publish_current(&creator, "report", "Report", over_index)
            .unwrap();
        assert_eq!(change, PublishChange::Unchanged);
        let mut over_doc = make_bundle();
        over_doc.review.as_mut().unwrap().html = "x".repeat(MAX_FILE_BYTES + 1);
        let (_, change) = store
            .publish_current(&creator, "report", "Report", over_doc)
            .unwrap();
        assert_eq!(change, PublishChange::Unchanged);
        let (_, change) = store
            .publish_current(&creator, "report", "Report", make_bundle())
            .unwrap();
        assert_eq!(change, PublishChange::Unchanged);
        let restored = store.review(&item.id, |_| true).unwrap().unwrap();
        assert_eq!(restored.edition, 1);
        assert_eq!(restored.notebook, view.notebook);
        assert_eq!(restored.index, view.index);
        assert_eq!(read_count(), 11);
    }

    #[test]
    fn reuses_database_pages_under_replacement_churn() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let db_path = root.join("artifacts.sqlite");
        let bytes = vec![1; MAX_FILE_BYTES];
        for _ in 0..2 {
            store
                .publish_current(
                    &creator,
                    "report",
                    "Report",
                    prepared("index.html", &[("index.html", &bytes)]),
                )
                .unwrap();
        }
        let settled = fs::metadata(&db_path).unwrap().len();
        for _ in 0..8 {
            store
                .publish_current(
                    &creator,
                    "report",
                    "Report",
                    prepared("index.html", &[("index.html", &bytes)]),
                )
                .unwrap();
        }
        assert_eq!(fs::metadata(db_path).unwrap().len(), settled);
        assert!(!root.join("artifacts.sqlite-journal").exists());
    }
}
