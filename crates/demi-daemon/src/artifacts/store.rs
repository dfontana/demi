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
use demi_protocol::ids::AgentId;
use nix::NixPath;
use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{AtFlags, OFlag, openat};
use nix::sys::stat::{FileStat, Mode, SFlag, fchmod, fstat, fstatat};
use nix::unistd::{UnlinkatFlags, geteuid, unlinkat};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};

use super::preview::Prepared;
use crate::cache::fs::{self as scoped_fs, Identity};

pub(crate) const MAX_FILES: usize = 128;
pub(crate) const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_BUNDLE_BYTES: usize = 16 * 1024 * 1024;
const MAX_ITEMS: i64 = 500;
const MAX_LIVE_BYTES: i64 = 512 * 1024 * 1024;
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
        let db = Connection::open_with_flags(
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
        db.execute_batch(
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
             ) WITHOUT ROWID;",
        )?;
        let key = db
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
                db.execute("INSERT INTO settings VALUES ('catalog_key', ?1)", [&key])?;
                key
            }
        };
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
    ) -> Result<(Item, bool)> {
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

        // The lead serializes the live-creator check and commit with registry removal.
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let prior = tx
            .query_row(
                "SELECT id, byte_count FROM items WHERE creator = ?1 AND key = ?2",
                params![&creator.0, key],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?;
        let (count, used): (i64, i64) = tx.query_row(
            "SELECT count(*), coalesce(sum(byte_count), 0) FROM items",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let created = prior.is_none();
        let replaced = prior.as_ref().map_or(0, |(_, bytes)| *bytes);
        ensure!(
            count + i64::from(created) <= MAX_ITEMS,
            "artifact count quota exceeded"
        );
        ensure!(
            used - replaced + byte_count as i64 <= MAX_LIVE_BYTES,
            "artifact byte quota exceeded"
        );
        let id = match prior {
            Some((id, _)) => id,
            None => random_id()?,
        };
        let updated_at_ms = crate::util::now().0;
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
        if !created {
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
            created,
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
        let query = if head {
            "SELECT mime, length(bytes), NULL FROM assets WHERE id = ?1 AND path = ?2"
        } else {
            "SELECT mime, length(bytes), bytes FROM assets WHERE id = ?1 AND path = ?2"
        };
        Ok(self
            .db()?
            .query_row(query, params![id, path], |r| {
                Ok(ReadAsset {
                    mime: r.get(0)?,
                    len: r.get::<_, u32>(1)? as usize,
                    bytes: if head { Vec::new() } else { r.get(2)? },
                })
            })
            .optional()?)
    }

    pub(crate) fn remove(&self, creator: &AgentId, key: &str) -> Result<bool> {
        ensure!(valid_key(key), "invalid artifact key");
        Ok(self.db()?.execute(
            "DELETE FROM items WHERE creator = ?1 AND key = ?2",
            params![&creator.0, key],
        )? != 0)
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

fn random_id() -> Result<String> {
    let mut bytes = [0; 24];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("generate artifact capability: {e}"))?;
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
    use crate::artifacts::preview::Asset;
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
        }
    }

    #[test]
    fn atomically_replaces_bundle_and_preserves_read_link() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let other = AgentId::from(OTHER);
        let (first, created) = store
            .publish(
                &creator,
                "report",
                "Draft",
                prepared(
                    "first.html",
                    &[("first.html", b"draft"), ("omitted.html", b"old")],
                ),
            )
            .unwrap();
        assert!(created);
        assert!(valid_id(&first.id));
        let (other_item, _) = store
            .publish(
                &other,
                "report",
                "Other",
                prepared("first.html", &[("first.html", b"other")]),
            )
            .unwrap();
        assert_ne!(first.id, other_item.id);
        let (updated, created) = store
            .publish(
                &creator,
                "report",
                "Reviewed",
                prepared("next.html", &[("next.html", b"new")]),
            )
            .unwrap();
        assert!(!created);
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
            .publish(
                &creator,
                "report",
                "Recreated",
                prepared("next.html", &[("next.html", b"new")]),
            )
            .unwrap();
        assert_ne!(recreated.id, first.id);
    }

    #[test]
    fn insertion_failure_rolls_back_metadata_and_files() {
        let (_tmp, _root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let (item, _) = store
            .publish(
                &creator,
                "report",
                "Draft",
                prepared("first.html", &[("first.html", b"old")]),
            )
            .unwrap();
        store.db().unwrap().execute_batch(
            "CREATE TEMP TRIGGER simulated_failure BEFORE INSERT ON assets
             WHEN NEW.path = 'stop.html' BEGIN SELECT RAISE(ABORT, 'simulated insert failure'); END;",
        ).unwrap();
        let result = store.publish(
            &creator,
            "report",
            "Revision",
            prepared(
                "next.html",
                &[("next.html", b"new"), ("stop.html", b"failed")],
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
            .publish(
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
            .publish(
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
            .publish(
                &dead,
                "report",
                "Orphan",
                prepared("index.html", &[("index.html", b"old")]),
            )
            .unwrap();
        let (current, _) = store
            .publish(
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
            .publish(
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
        assert!(
            store
                .publish(
                    &creator,
                    "other",
                    "Other",
                    prepared("index.html", &[("index.html", b"new")])
                )
                .is_err()
        );
        let (replacement, created) = store
            .publish(
                &creator,
                "report",
                "Replacement",
                prepared("index.html", &[("index.html", b"new")]),
            )
            .unwrap();
        assert!(!created);
        assert_eq!(replacement.id, item.id);
    }

    #[test]
    fn reuses_database_pages_under_replacement_churn() {
        let (_tmp, root, store) = fixture();
        let creator = AgentId::from(OWNER);
        let db_path = root.join("artifacts.sqlite");
        let bytes = vec![1; MAX_FILE_BYTES];
        for _ in 0..2 {
            store
                .publish(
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
                .publish(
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
