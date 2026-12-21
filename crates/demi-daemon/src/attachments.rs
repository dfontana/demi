//! Owner-only import cache. Paths are derived from private namespace receipts;
//! only committed in-memory references can authorize a chat send or a
//! project's durable, one-shot opening intent.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use demi_protocol::agent::{Lifecycle, Role};
use demi_protocol::attachment::*;
use demi_protocol::conversation::Conversation;
use demi_protocol::ids::AgentId;
use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{OFlag, openat, renameat};
use nix::sys::stat::{Mode, SFlag, fstat};
use nix::unistd::{UnlinkatFlags, unlinkat};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::authority::{Action, Permit};
use crate::cache::{
    fs::{self, Identity},
    witness,
};
use crate::daemon::Daemon;
use crate::paths::Paths;
use crate::util::{Result, ctx, ulid};

mod project;
use project::ProjectLease;
pub(crate) use project::ProjectOpeningFiles;
#[cfg(test)]
mod tests;

const NAMESPACE: &str = "terminal-imports-v1";
const INDEX: &str = "index.json";
const INDEX_LIMIT: u64 = 2 * 1024 * 1024;
const WORKER_BYTES: u64 = 128 * 1024 * 1024;
const TOTAL_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PENDING: usize = 4;
const MAX_RPC_JOBS: usize = 8;
const MAX_WORKERS: usize = 256;
const WORKER_BATCHES: usize = 128;
const TOTAL_BATCHES: usize = 1024;
const DEADLINE: Duration = Duration::from_secs(60);
const FILE_FLAGS: OFlag = OFlag::O_NOFOLLOW
    .union(OFlag::O_CLOEXEC)
    .union(OFlag::O_NONBLOCK);

pub(crate) struct Hub {
    pub generation: String,
    store: Mutex<Option<Store>>,
    jobs: Arc<Semaphore>,
    pub(crate) rpc_slots: Arc<Semaphore>,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            generation: ulid(),
            store: Mutex::new(None),
            jobs: Arc::new(Semaphore::new(MAX_RPC_JOBS)),
            rpc_slots: Arc::new(Semaphore::new(MAX_RPC_JOBS)),
        }
    }
}

impl Hub {
    pub(crate) fn check_draft(&self, draft: &AttachmentDraft) -> Result<()> {
        if draft.cache_generation != self.generation || !canonical_id(&draft.draft_id) {
            return Err("Attachment draft expired or changed".into());
        }
        Ok(())
    }

    pub(crate) async fn job<T: Send + 'static>(
        d: Arc<Daemon>,
        f: impl FnOnce(&Daemon) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let slot = d
            .attachments
            .jobs
            .clone()
            .try_acquire_owned()
            .map_err(|_| "Attachment cache is busy; try again")?;
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            f(&d)
        })
        .await
        .map_err(ctx("Attachment cache job ended"))?
    }

    fn with_store<T>(
        &self,
        paths: &Paths,
        create: bool,
        f: impl FnOnce(&mut Store) -> Result<T>,
    ) -> Result<Option<T>> {
        let mut guard = self.store.lock().unwrap();
        if guard.is_none() {
            *guard = Store::open(paths, create)?;
        }
        guard.as_mut().map(f).transpose()
    }

    pub(crate) fn start_expiry(d: Arc<Daemon>) {
        let mut shutdown = d.shutdown_signal();
        tokio::spawn(async move {
            // Reclaim reservations left by the previous daemon. Never create
            // an import namespace just by starting Demi.
            let _ = Self::job(d.clone(), |d| {
                d.attachments.with_store(&d.cfg.paths, false, |s| {
                    s.reap_projects(d);
                    Ok(())
                })
            })
            .await;
            while !*shutdown.borrow() {
                tokio::select! {
                    _ = shutdown.changed() => break,
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {
                        // A failed cleanup remains charged. Do not delay
                        // queue or notification policy on filesystem work.
                        let _ = Self::job(d.clone(), |d| { d.attachments.sweep(d); Ok(()) }).await;
                    }
                }
            }
        });
    }

    fn sweep(&self, d: &Daemon) {
        if let Some(store) = self.store.lock().unwrap().as_mut() {
            store.expire(&d.cfg.paths);
            store.reap_projects(d);
        }
    }

    pub(crate) fn begin(d: &Daemon, p: AttachmentBeginParams) -> Result<AttachmentBatch> {
        let (_permit, role) = admit(d, &p.draft, p.writer_launch, p.conversation_generation)?;
        d.attachments
            .with_store(&d.cfg.paths, true, |s| {
                let target = Target::Chat {
                    role,
                    launch: p.writer_launch,
                    generation: p.conversation_generation,
                };
                s.begin(&d.cfg.paths, p.draft, p.files, target)
            })?
            .ok_or_else(|| "Attachment cache unavailable".into())
    }

    pub(crate) fn write(d: &Daemon, p: AttachmentWriteParams) -> Result<()> {
        Self::stage(d, &p.import_id, |s| s.write(&d.cfg.paths, &p))
    }

    pub(crate) fn commit(d: &Daemon, batch: AttachmentBatch) -> Result<Vec<AttachmentRef>> {
        Self::stage(d, &batch.import_id, |s| {
            s.commit(&d.cfg.paths, &batch.import_id)
        })
    }

    // Unlike Begin and Send, these disk jobs run outside the actor mailbox.
    // A writer can retire or rotate while bytes or the index are syncing.
    // Keep the project permit through the operation and recheck the attempt
    // under the cache lock before any new references can escape.
    fn stage<T>(
        d: &Daemon,
        import_id: &str,
        apply: impl FnOnce(&mut Store) -> Result<T>,
    ) -> Result<T> {
        let paths = &d.cfg.paths;
        d.attachments
            .with_store(paths, false, |s| {
                s.expire(paths);
                let pending = s.pending_import(import_id)?;
                let draft = pending.draft.clone();
                let target = pending.target.clone();
                let result = (|| match target {
                    Target::Chat {
                        role,
                        launch,
                        generation,
                    } => {
                        let (_permit, current) = admit(d, &draft, launch, generation)?;
                        if role != current {
                            return Err("Attachment recipient changed".into());
                        }
                        let value = apply(s)?;
                        if check_writer(d, &draft.id, launch, generation)? != role {
                            return Err("Attachment recipient changed".into());
                        }
                        Ok(value)
                    }
                    Target::Project(id) => {
                        s.check_project(d, &draft, &id)?;
                        let value = apply(s)?;
                        s.check_project(d, &draft, &id)?;
                        Ok(value)
                    }
                })();
                if result.is_err() {
                    // This can include a just-committed but still unclaimed batch.
                    s.cancel(paths, import_id)?;
                }
                result
            })?
            .ok_or_else(|| "Attachment import expired or canceled".into())
    }

    pub(crate) fn cancel(d: &Daemon, batch: AttachmentBatch) -> Result<()> {
        let paths = &d.cfg.paths;
        d.attachments
            .with_store(paths, false, |s| s.cancel(paths, &batch.import_id))?;
        Ok(())
    }

    pub(crate) fn remove(d: &Daemon, id: &AgentId) -> Result<()> {
        let paths = &d.cfg.paths;
        d.attachments.with_store(paths, false, |s| {
            s.remove_project_drafts(d, id)?;
            s.remove(paths, id)
        })?;
        Ok(())
    }

    pub(crate) fn prompt(d: &Daemon, p: &AttachmentSendParams) -> Result<String> {
        d.attachments.check_draft(&p.draft)?;
        d.attachments
            .with_store(&d.cfg.paths, false, |s| {
                let role =
                    check_writer(d, &p.draft.id, p.writer_launch, p.conversation_generation)?;
                s.prompt(&d.cfg.paths, p, role)
            })?
            .ok_or_else(|| "Attachments expired; import the files again".into())
    }

    /// Final send admission after preparing and checking the prompt, before
    /// journaling or exposing any path to Pi. Competes atomically with Cancel.
    pub(crate) fn claim(d: &Daemon, p: &AttachmentSendParams) -> Result<Claim> {
        d.attachments
            .with_store(&d.cfg.paths, false, |s| {
                // Disk work can wait behind another import. A question or
                // writer transition may have arrived since socket admission.
                let (_permit, role) =
                    admit(d, &p.draft, p.writer_launch, p.conversation_generation)?;
                s.claim(p, role)
            })?
            .ok_or_else(|| "Attachments expired; import the files again".into())
    }
}

/// Only a confirmed, correlated start consumes the submitted references.
/// The actor never waits for the disk cache to record this; references
/// themselves never survive a daemon restart.
#[derive(Default)]
pub(crate) struct Claim(Vec<Arc<AtomicBool>>);

impl Claim {
    pub(crate) fn sent(self) {
        for sent in self.0 {
            sent.store(true, Ordering::Release);
        }
    }
}

/// Pin the exact project epoch through the effect. The current writer and
/// conversation address this attempt, not the stable unsent draft.
pub(crate) fn admit(
    d: &Daemon,
    draft: &AttachmentDraft,
    expected_launch: u32,
    expected_generation: u32,
) -> Result<(Permit, Role)> {
    d.require_open()?;
    d.attachments.check_draft(draft)?;
    let permit = d.reg.coordination.admit(
        &d.reg,
        None,
        &draft.id,
        Action::Send {
            fence: draft.authority.as_ref(),
            legacy_cli: false,
        },
    )?;
    let role = check_writer(d, &draft.id, expected_launch, expected_generation)?;
    Ok((permit, role))
}

fn check_writer(
    d: &Daemon,
    id: &AgentId,
    expected_launch: u32,
    expected_generation: u32,
) -> Result<Role> {
    let rec = d.reg.require_agent(id)?;
    let conversation = d.reg.conversation(id)?;
    if conversation.generation != expected_generation {
        return Err("Attachment conversation changed".into());
    }
    if writer(d, &rec, conversation)? != Some(expected_launch) {
        return Err("Attachment writer changed or unavailable".into());
    }
    Ok(rec.role)
}

/// A hint for the owner before requesting bytes, not an admission grant.
/// Never expose a releasing lease or still-private work as a shared target.
pub(crate) fn writer(
    d: &Daemon,
    rec: &crate::registry::AgentRecord,
    conversation: Conversation,
) -> Result<Option<u32>> {
    let id = &rec.id;
    if !(rec.role == Role::Worker || rec.is_root_director() && rec.depth == 0)
        || !canonical_id(&id.0)
        || rec.lifecycle != Lifecycle::Running
        || rec.stop_intent.is_some()
        || !d.rpc_live(id)?
        || d.reg.lease(id)?.is_some_and(|lease| lease.active())
        || d.reg.target_decision_pending(id)?
        || d.reg.protected_work(id)?
            && d.reg
                .authority(id)?
                .is_none_or(|a| a.handler != demi_protocol::authority::ProjectHandler::Owner)
    {
        return Ok(None);
    }
    Ok(d.reg
        .latest_launch(id)?
        .filter(|l| {
            l.exit.is_none() && l.n == conversation.launch && l.n >= conversation.first_launch
        })
        .map(|l| l.n))
}

fn canonical_id(s: &str) -> bool {
    s.len() == 26
        && s.as_bytes()[0] <= b'7'
        && s.bytes()
            .all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b))
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Index {
    path: PathBuf,
    root: OwnedDirectory,
    // The v1 index keeps its original field name. Its quota and lifetime are
    // per exact agent, including directors, never per launch or conversation.
    workers: BTreeMap<AgentId, Worker>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Worker {
    leaf: OwnedDirectory,
    // An unregistered future lead, never the creating director. Only this
    // marker allows abandoned-draft cleanup to consider a committed slot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    project_reservation: bool,
    committed: BTreeMap<String, DiskBatch>,
    pending: Option<(String, DiskBatch)>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct DiskBatch {
    leaf: OwnedDirectory,
    files: Vec<String>,
    // Pending: reserved bytes. Committed: bytes actually written.
    bytes: u64,
}

#[derive(Clone, PartialEq)]
enum Target {
    Chat {
        role: Role,
        launch: u32,
        generation: u32,
    },
    Project(AgentId),
}

impl Target {
    fn slot<'a>(&'a self, draft: &'a AttachmentDraft) -> &'a AgentId {
        match self {
            Self::Chat { .. } => &draft.id,
            Self::Project(id) => id,
        }
    }
}

struct Pending {
    draft: AttachmentDraft,
    target: Target,
    started: Instant,
    files: Vec<Item>,
    bytes: u64,
}

struct Item {
    reference: AttachmentRef,
    disk: String,
    identity: Identity,
    stamp: Option<(i64, i64)>,
}

struct Committed {
    draft: AttachmentDraft,
    target: Target,
    sent: Arc<AtomicBool>,
    batch: String,
    item: Item,
}

// Only the generated names and the seal travel with an admitted opening.
// A desktop filename is display metadata, never a durable path or command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SelectedFile {
    reference: String,
    batch: String,
    disk: String,
    identity: Identity,
    bytes: u64,
    stamp: (i64, i64),
}

impl Committed {
    fn selected(&self) -> Result<SelectedFile> {
        Ok(SelectedFile {
            reference: self.item.reference.id.clone(),
            batch: self.batch.clone(),
            disk: self.item.disk.clone(),
            identity: self.item.identity,
            bytes: self.item.reference.bytes,
            stamp: self.item.stamp.ok_or("Unsealed attachment")?,
        })
    }
}

struct Store {
    state: Identity,
    index: Index,
    pending: HashMap<String, Pending>,
    refs: HashMap<String, Committed>,
    projects: HashMap<AgentId, ProjectLease>,
    /// Only batches committed in this daemon generation and not yet claimed
    /// by an actor can be rolled back by their original import token.
    unclaimed: HashMap<String, AgentId>,
}

fn io_error(label: &'static str) -> impl FnOnce(Errno) -> String {
    move |error| format!("{label}: {error}")
}

fn abs(path: &Path) -> Result<PathBuf> {
    let path = fs::canonical_with_missing(path)?;
    if path
        .to_str()
        .is_none_or(|s| s.chars().any(char::is_control))
    {
        return Err("Attachment cache has an unusable path".into());
    }
    Ok(path)
}

fn file_at(parent: &impl AsFd, name: &str, flags: OFlag) -> std::result::Result<File, Errno> {
    openat(
        parent,
        name,
        FILE_FLAGS | flags,
        Mode::S_IRUSR | Mode::S_IWUSR,
    )
    .map(File::from)
}

fn inspect(file: &File, label: &'static str) -> Result<(Identity, u64)> {
    let st = fstat(file).map_err(io_error(label))?;
    if SFlag::from_bits_truncate(st.st_mode) != SFlag::S_IFREG
        || st.st_nlink != 1
        || st.st_uid != nix::unistd::getuid().as_raw()
        || st.st_mode & 0o077 != 0
    {
        return Err(format!("{label}: not a private regular file"));
    }
    let len = u64::try_from(st.st_size).map_err(ctx(label))?;
    Ok((Identity::from_stat(&st), len))
}

fn clean_label(name: &str) -> String {
    let clean: String = name
        .chars()
        .take(128)
        .map(|c| {
            if c.is_control()
                || matches!(c, '/' | '\\' | '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    if clean.trim().is_empty() {
        "File".into()
    } else {
        clean
    }
}

fn item_name(i: usize, label: &str) -> String {
    let ext = label
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .filter(|s| !s.is_empty() && s.len() <= 8 && s.bytes().all(|b| b.is_ascii_alphanumeric()));
    match ext {
        Some(ext) => format!("file-{i}.{ext}"),
        None => format!("file-{i}"),
    }
}

fn directory(parent: &impl AsFd, name: &str, identity: Identity) -> Result<OwnedFd> {
    fs::open_leaf(
        parent,
        OsStr::new(name),
        fs::identity(parent)?.device,
        identity,
        "attachment directory",
    )
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct OwnedDirectory {
    identity: Identity,
    witness: String,
}

impl OwnedDirectory {
    fn create(parent: &impl AsFd, name: &str) -> Result<(OwnedFd, Self)> {
        let (fd, identity) =
            fs::create_leaf(parent, OsStr::new(name), fs::identity(parent)?.device)?;
        let witness = ulid();
        witness::create(&fd, &witness)?;
        Ok((fd, Self { identity, witness }))
    }

    fn open(&self, parent: &impl AsFd, name: &str) -> Result<OwnedFd> {
        let fd = directory(parent, name, self.identity)?;
        witness::verify(&fd, &self.witness)?;
        Ok(fd)
    }

    fn remove_empty(&self, parent: &impl AsFd, name: &str) -> Result<()> {
        let dir = self.open(parent, name)?;
        let entries = Dir::from_fd(self.open(parent, name)?)
            .map_err(io_error("Read attachment directory"))?;
        for entry in entries {
            let entry = entry.map_err(io_error("Read attachment directory entry"))?;
            if !matches!(entry.file_name().to_bytes(), b"." | b"..")
                && entry.file_name().to_bytes() != witness::NAME.as_bytes()
            {
                return Err(
                    "Attachment directory has unrecognized contents; refusing removal".into(),
                );
            }
        }
        witness::remove(&dir, &self.witness)?;
        unlinkat(parent, name, UnlinkatFlags::RemoveDir)
            .map_err(io_error("Remove attachment directory"))
    }
}

impl Store {
    fn open(paths: &Paths, create: bool) -> Result<Option<Self>> {
        let state_path = abs(&paths.state)?.join(NAMESPACE);
        if !create
            && !state_path
                .try_exists()
                .map_err(ctx("Attachment receipt lookup"))?
        {
            return Ok(None);
        }
        let state_parent = fs::open_dir_path(state_path.parent().unwrap(), create, None)?;
        fs::verify_cache_base(&state_parent, "Demi state root")?;
        let state = fs::open_private_child(
            &state_parent,
            OsStr::new(NAMESPACE),
            fs::identity(&state_parent)?.device,
            create,
        )?;
        let root_path = abs(&paths.cache)?.join(NAMESPACE);
        let old = read_index(&state)?;
        if !create && old.is_none() {
            return Ok(None);
        }
        let index = if let Some(index) = old {
            if index.path != root_path {
                return Err("Attachment cache root changed".into());
            }
            index.check()?;
            index
        } else {
            let base = fs::open_dir_path(root_path.parent().unwrap(), true, None)?;
            fs::verify_cache_base(&base, "Demi cache root")?;
            let (_, root) = OwnedDirectory::create(&base, NAMESPACE)?;
            let index = Index {
                path: root_path,
                root,
                workers: BTreeMap::new(),
            };
            persist(&state, &index)?;
            index
        };
        let mut store = Self {
            state: fs::identity(&state)?,
            index,
            pending: HashMap::new(),
            refs: HashMap::new(),
            projects: HashMap::new(),
            unclaimed: HashMap::new(),
        };
        // A restarted daemon never exposes pending batches or old references.
        // Clear only exact recorded staging directories and their names.
        store.expire(paths);
        Ok(Some(store))
    }

    fn cache_base(&self, paths: &Paths, create: bool) -> Result<OwnedFd> {
        if abs(&paths.cache)?.join(NAMESPACE) != self.index.path {
            return Err("Attachment cache root changed".into());
        }
        let base = fs::open_dir_path(self.index.path.parent().unwrap(), create, None)?;
        fs::verify_cache_base(&base, "Demi cache root")?;
        Ok(base)
    }

    fn root(&self, paths: &Paths) -> Result<OwnedFd> {
        self.index
            .root
            .open(&self.cache_base(paths, false)?, NAMESPACE)
    }

    // Only Begin and Remove may reconcile a wholly evicted namespace. A
    // surviving entry (including a broken link) must pass its original
    // identity and witness checks; never adopt it as a new root.
    fn recover_eviction(&mut self, paths: &Paths, begin: bool) -> Result<()> {
        let base = self.cache_base(paths, true)?;
        if fs::entry_identity(&base, OsStr::new(NAMESPACE))?.is_some() {
            return Ok(());
        }
        let parent = fs::open_dir_path(&abs(&paths.state)?, false, None)?;
        let state = directory(&parent, NAMESPACE, self.state)?;
        if read_index(&state)?.as_ref() != Some(&self.index) {
            return Err("Attachment index changed during cache eviction".into());
        }
        // Removal has nothing to delete. Only an explicit new import creates
        // a fresh private namespace, with a new exclusive witness.
        let mut index = self.index.clone();
        index.workers.clear();
        if begin {
            index.root = OwnedDirectory::create(&base, NAMESPACE)?.1;
        }
        if let Err(error) = persist(&state, &index) {
            if begin {
                let _ = index.root.remove_empty(&base, NAMESPACE);
            }
            return Err(error);
        }
        self.index = index;
        self.pending.clear();
        self.refs.clear();
        self.projects.clear();
        self.unclaimed.clear();
        Ok(())
    }

    fn update(&mut self, paths: &Paths, edit: impl FnOnce(&mut Index)) -> Result<()> {
        let parent = fs::open_dir_path(&abs(&paths.state)?, false, None)?;
        let state = directory(&parent, NAMESPACE, self.state)?;
        let mut index = self.index.clone();
        edit(&mut index);
        persist(&state, &index)?;
        self.index = index;
        Ok(())
    }

    fn pending_import(&self, import_id: &str) -> Result<&Pending> {
        self.pending
            .get(import_id)
            .ok_or_else(|| "Attachment import expired or canceled".into())
    }

    fn begin(
        &mut self,
        paths: &Paths,
        draft: AttachmentDraft,
        files: Vec<AttachmentFile>,
        target: Target,
    ) -> Result<AttachmentBatch> {
        self.expire(paths);
        if files.is_empty() || files.len() > MAX_FILES || files.iter().any(|f| f.name.len() > 1024)
        {
            return Err("Attachment import requires 1–8 files with bounded names".into());
        }
        self.recover_eviction(paths, true)?;
        let id = target.slot(&draft);
        // A fresh writer can never finish its predecessor's pending copy.
        // Don't make its first import wait for a disconnected client's timeout.
        if matches!(target, Target::Chat { .. })
            && let Some((key, _)) = self.index.workers.get(id).and_then(|w| w.pending.as_ref())
            && self
                .pending
                .get(key)
                .is_some_and(|old| old.target != target)
        {
            let stale = key.clone();
            self.cancel(paths, &stale)?;
        }
        let worker = self.index.workers.get(id);
        // A failed cleanup retains its durable charge even after the
        // in-memory writer has gone. Match the restart validator's bound.
        let reserved = self
            .index
            .workers
            .values()
            .filter(|w| w.pending.is_some())
            .count();
        if reserved >= MAX_PENDING || worker.is_some_and(|w| w.pending.is_some()) {
            return Err("An attachment copy is already in progress, or the daemon is busy".into());
        }
        let (total, batches) = self
            .index
            .workers
            .values()
            .map(Worker::usage)
            .fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        let (worker_bytes, worker_batches) = worker.map_or((0, 0), Worker::usage);
        let reserve = MAX_BATCH_BYTES
            .min(WORKER_BYTES.saturating_sub(worker_bytes))
            .min(TOTAL_BYTES.saturating_sub(total));
        if reserve == 0
            || worker_batches >= WORKER_BATCHES
            || batches >= TOTAL_BATCHES
            || worker.is_none() && self.index.workers.len() >= MAX_WORKERS
        {
            return Err("Attachment cache quota reached".into());
        }
        let root = self.root(paths)?;
        let dir = match worker {
            Some(w) => w.leaf.open(&root, &id.0)?,
            None => {
                let (dir, leaf) = OwnedDirectory::create(&root, &id.0)?;
                self.update(paths, |index| {
                    index.workers.insert(
                        id.clone(),
                        Worker {
                            leaf,
                            project_reservation: matches!(target, Target::Project(_)),
                            committed: BTreeMap::new(),
                            pending: None,
                        },
                    );
                })?;
                dir
            }
        };
        if let Target::Project(slot) = &target {
            self.projects
                .insert(slot.clone(), ProjectLease::new(&draft));
        }
        let import_id = ulid();
        let (batch, leaf) = OwnedDirectory::create(&dir, &import_id)?;
        let labels: Vec<_> = files.iter().map(|f| clean_label(&f.name)).collect();
        let disk = DiskBatch {
            leaf,
            files: labels
                .iter()
                .enumerate()
                .map(|(i, label)| item_name(i, label))
                .collect(),
            bytes: reserve,
        };
        // Persist the byte reservation before accepting a single data byte.
        if let Err(error) = self.update(paths, |index| {
            index.workers.get_mut(id).unwrap().pending = Some((import_id.clone(), disk.clone()))
        }) {
            clear_batch(&dir, &import_id, &disk)?;
            return Err(error);
        }
        let items: Result<Vec<_>> = labels
            .into_iter()
            .zip(&disk.files)
            .map(|(name, disk)| {
                let file = file_at(
                    &batch,
                    disk,
                    OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_WRONLY,
                )
                .map_err(io_error("Stage attachment file"))?;
                Ok(Item {
                    reference: AttachmentRef {
                        id: ulid(),
                        name,
                        bytes: 0,
                    },
                    disk: disk.clone(),
                    identity: inspect(&file, "Attachment staging file")?.0,
                    stamp: None,
                })
            })
            .collect();
        match items {
            Ok(files) => {
                self.pending.insert(
                    import_id.clone(),
                    Pending {
                        draft,
                        target,
                        started: Instant::now(),
                        files,
                        bytes: 0,
                    },
                );
                Ok(AttachmentBatch { import_id })
            }
            Err(error) => {
                self.cancel(paths, &import_id)?;
                Err(error)
            }
        }
    }

    fn write(&mut self, paths: &Paths, p: &AttachmentWriteParams) -> Result<()> {
        if p.data.is_empty() || p.data.len() > MAX_CHUNK_BYTES.div_ceil(3) * 4 {
            return Err("Attachment chunk exceeds the transfer limit".into());
        }
        let data = STANDARD
            .decode(&p.data)
            .map_err(|_| "Invalid attachment bytes")?;
        let n = data.len() as u64;
        if data.len() > MAX_CHUNK_BYTES {
            return Err("Attachment chunk exceeds the transfer limit".into());
        }
        let root = self.root(paths)?;
        let pending = self
            .pending
            .get_mut(&p.import_id)
            .ok_or("Attachment import expired or canceled")?;
        let item = pending
            .files
            .get_mut(usize::from(p.file))
            .ok_or("Unknown attachment file index")?;
        let id = pending.target.slot(&pending.draft);
        let worker = &self.index.workers[id];
        let (_, disk) = worker
            .pending
            .as_ref()
            .ok_or("Attachment staging changed")?;
        if item.reference.bytes + n > MAX_FILE_BYTES || pending.bytes + n > disk.bytes {
            return Err("Attachment import exceeds the byte limit".into());
        }
        let dir = worker.leaf.open(&root, &id.0)?;
        let batch = disk.leaf.open(&dir, &p.import_id)?;
        let mut file = checked_file(&batch, item, OFlag::O_WRONLY | OFlag::O_APPEND)?;
        file.write_all(&data)
            .map_err(ctx("Write attachment bytes"))?;
        item.reference.bytes += n;
        pending.bytes += n;
        Ok(())
    }

    fn commit(&mut self, paths: &Paths, import_id: &str) -> Result<Vec<AttachmentRef>> {
        let root = self.root(paths)?;
        let pending = self
            .pending
            .get_mut(import_id)
            .ok_or("Attachment import expired or canceled")?;
        let id = pending.target.slot(&pending.draft).clone();
        let worker = &self.index.workers[&id];
        let (_, mut disk) = worker.pending.clone().ok_or("Attachment staging changed")?;
        let dir = worker.leaf.open(&root, &id.0)?;
        let batch = disk.leaf.open(&dir, import_id)?;
        for item in &mut pending.files {
            let file = checked_file(&batch, item, OFlag::O_RDWR)?;
            file.set_permissions(std::fs::Permissions::from_mode(0o400))
                .map_err(ctx("Seal attachment file"))?;
            file.sync_all().map_err(ctx("Sync attachment file"))?;
            item.stamp = Some(file_stamp(&file)?);
        }
        if pending.started.elapsed() >= DEADLINE {
            return Err("Attachment import timed out".into());
        }
        // Publish with one index replacement. The private, uniquely created
        // batch stays put; no potentially clobbering destination rename.
        disk.bytes = pending.bytes;
        disk.leaf
            .open(&worker.leaf.open(&self.root(paths)?, &id.0)?, import_id)?;
        self.update(paths, |index| {
            let w = index.workers.get_mut(&id).unwrap();
            w.pending = None;
            w.committed.insert(import_id.into(), disk);
        })?;
        let p = self.pending.remove(import_id).unwrap();
        self.unclaimed.insert(import_id.into(), id);
        let refs = p.files.iter().map(|i| i.reference.clone()).collect();
        for item in p.files {
            self.refs.insert(
                item.reference.id.clone(),
                Committed {
                    draft: p.draft.clone(),
                    target: p.target.clone(),
                    sent: Arc::default(),
                    batch: import_id.into(),
                    item,
                },
            );
        }
        Ok(refs)
    }

    fn cancel(&mut self, paths: &Paths, import_id: &str) -> Result<()> {
        let Some((id, worker, batch)) = self.index.workers.iter().find_map(|(id, w)| {
            w.pending
                .as_ref()
                .filter(|(key, _)| key == import_id)
                .map(|(_, b)| (id.clone(), w, b))
        }) else {
            return self.cancel_unclaimed(paths, import_id);
        };
        self.pending.remove(import_id);
        let root = self.root(paths)?;
        let dir = worker.leaf.open(&root, &id.0)?;
        clear_batch(&dir, import_id, batch)?;
        self.update(paths, |index| {
            index.workers.get_mut(&id).unwrap().pending = None
        })
    }

    fn cancel_unclaimed(&mut self, paths: &Paths, import_id: &str) -> Result<()> {
        let Some(id) = self.unclaimed.get(import_id).cloned() else {
            // Claimed, stale-generation, or already canceled. Never infer
            // authority to remove a batch from its name in the disk index.
            return Ok(());
        };
        let worker = &self.index.workers[&id];
        let batch = &worker.committed[import_id];
        // Revoke the references before trying the deletion. On I/O failure,
        // keep the exact token and reservation so cancellation can be retried.
        self.refs.retain(|_, c| c.batch != import_id);
        let root = self.root(paths)?;
        let dir = worker.leaf.open(&root, &id.0)?;
        clear_batch(&dir, import_id, batch)?;
        self.update(paths, |index| {
            index
                .workers
                .get_mut(&id)
                .unwrap()
                .committed
                .remove(import_id);
        })?;
        self.unclaimed.remove(import_id);
        Ok(())
    }

    fn expire(&mut self, paths: &Paths) {
        let old: Vec<_> = self
            .index
            .workers
            .values()
            .filter_map(|w| Some(&w.pending.as_ref()?.0))
            .filter(|id| {
                self.pending
                    .get(*id)
                    .is_none_or(|p| p.started.elapsed() >= DEADLINE)
            })
            .cloned()
            .collect();
        for id in old {
            // Failed cleanup retains its reservation. Do not let one unsafe
            // leaf redirect or prevent unrelated work within remaining quota.
            let _ = self.cancel(paths, &id);
        }
    }

    fn remove(&mut self, paths: &Paths, id: &AgentId) -> Result<()> {
        if self.index.workers.contains_key(id) {
            self.recover_eviction(paths, false)?;
        }
        let Some(worker) = self.index.workers.get(id) else {
            return Ok(());
        };
        self.refs.retain(|_, v| v.target.slot(&v.draft) != id);
        self.projects.remove(id);
        if let Some((key, _)) = &worker.pending {
            self.pending.remove(key);
        }
        let root = self.root(paths)?;
        if fs::entry_identity(&root, OsStr::new(&id.0))?.is_some() {
            let dir = worker.leaf.open(&root, &id.0)?;
            for (key, batch) in worker.batches() {
                clear_batch(&dir, key, batch)?;
            }
            worker.leaf.remove_empty(&root, &id.0)?;
        }
        self.update(paths, |index| {
            index.workers.remove(id);
        })?;
        self.unclaimed.retain(|_, owner| owner != id);
        Ok(())
    }

    fn reference(
        &self,
        draft: &AttachmentDraft,
        role: Role,
        reference: &str,
    ) -> Result<&Committed> {
        let c = self
            .refs
            .get(reference)
            // A new launch may send a completed draft, but a recreated
            // director demoted to a worker cannot use its old references.
            .filter(|c| {
                c.draft == *draft && matches!(c.target, Target::Chat { role: r, .. } if r == role)
            })
            .ok_or("Attachment does not belong to this draft")?;
        if c.sent.load(Ordering::Acquire) {
            return Err("Attachment already sent; remove it from the draft".into());
        }
        Ok(c)
    }

    fn claim(&mut self, p: &AttachmentSendParams, role: Role) -> Result<Claim> {
        // Resolve all refs first; if even one was canceled, claim none. A
        // prompt can reference part of a batch, but claiming pins the entire
        // batch: cancellation is atomic, not a partial delete.
        let refs = p
            .attachments
            .iter()
            .map(|reference| {
                let c = self.reference(&p.draft, role, reference)?;
                Ok((c.batch.clone(), c.sent.clone()))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut claim = Claim::default();
        for (batch, sent) in refs {
            self.unclaimed.remove(&batch);
            claim.0.push(sent);
        }
        Ok(claim)
    }

    fn prompt(&self, paths: &Paths, p: &AttachmentSendParams, role: Role) -> Result<String> {
        check_references(&p.attachments)?;
        let files = p
            .attachments
            .iter()
            .map(|id| self.reference(&p.draft, role, id)?.selected())
            .collect::<Result<Vec<_>>>()?;
        self.render(paths, &p.draft.id, &p.text, &files)
    }

    fn render(
        &self,
        paths: &Paths,
        id: &AgentId,
        caption: &str,
        files: &[SelectedFile],
    ) -> Result<String> {
        let root = self.root(paths)?;
        let worker = self
            .index
            .workers
            .get(id)
            .ok_or("Attachments expired; import the files again")?;
        let dir = worker.leaf.open(&root, &id.0)?;
        let mut text = caption.to_owned();
        if !text.trim().is_empty() {
            text.push_str("\n\n");
        } else {
            text.clear();
        }
        text.push_str("Attached files (local paths):");
        for file in files {
            // Never use names from an intent until they match the validated
            // index for this exact agent and batch.
            let disk = worker
                .committed
                .get(&file.batch)
                .filter(|disk| disk.files.contains(&file.disk))
                .ok_or("Attachment batch expired")?;
            let batch = disk.leaf.open(&dir, &file.batch)?;
            let opened = file_at(&batch, &file.disk, OFlag::O_RDONLY)
                .map_err(io_error("Open attachment file"))?;
            verify_file(&opened, file.identity, file.bytes)?;
            if file.stamp != file_stamp(&opened)? {
                return Err("Attachment file changed after import".into());
            }
            let path = self
                .index
                .path
                .join(&id.0)
                .join(&file.batch)
                .join(&file.disk);
            text.push_str("\n- ");
            text.push_str(
                &serde_json::to_string(path.to_str().ok_or("Attachment path is not UTF-8")?)
                    .map_err(ctx("Attachment path"))?,
            );
        }
        Ok(text)
    }
}

fn check_references(refs: &[String]) -> Result<()> {
    if refs.is_empty() || refs.len() > MAX_FILES {
        return Err("Send requires 1–8 attachments".into());
    }
    let mut seen = HashSet::new();
    for reference in refs {
        if !canonical_id(reference) {
            return Err("Invalid attachment reference".into());
        }
        if !seen.insert(reference) {
            return Err("Duplicate attachment reference".into());
        }
    }
    Ok(())
}

fn file_stamp(file: &File) -> Result<(i64, i64)> {
    let stat = file.metadata().map_err(ctx("Attachment metadata"))?;
    Ok((stat.ctime(), stat.ctime_nsec()))
}

fn checked_file(batch: &impl AsFd, item: &Item, flags: OFlag) -> Result<File> {
    let file = file_at(batch, &item.disk, flags).map_err(io_error("Open attachment file"))?;
    verify_file(&file, item.identity, item.reference.bytes)?;
    Ok(file)
}

fn verify_file(file: &File, identity: Identity, bytes: u64) -> Result<()> {
    if inspect(file, "Verify attachment file")? != (identity, bytes) {
        return Err("Attachment file identity or length changed".into());
    }
    Ok(())
}

fn clear_batch(parent: &impl AsFd, name: &str, batch: &DiskBatch) -> Result<()> {
    if fs::entry_identity(parent, OsStr::new(name))?.is_none() {
        return Ok(());
    }
    let dir = batch.leaf.open(parent, name)?;
    // No recursive walk or unlink of a name not generated for this batch.
    for file in &batch.files {
        match unlinkat(&dir, file.as_str(), UnlinkatFlags::NoRemoveDir) {
            Ok(()) | Err(Errno::ENOENT) => (),
            Err(e) => return Err(io_error("Remove attachment file")(e)),
        }
    }
    batch.leaf.remove_empty(parent, name)
}

impl Worker {
    fn batches(&self) -> impl Iterator<Item = (&String, &DiskBatch)> {
        self.committed
            .iter()
            .chain(self.pending.as_ref().map(|(key, batch)| (key, batch)))
    }

    fn usage(&self) -> (u64, usize) {
        (
            self.committed.values().map(|b| b.bytes).sum::<u64>()
                + self.pending.as_ref().map_or(0, |(_, b)| b.bytes),
            self.committed.len() + usize::from(self.pending.is_some()),
        )
    }
}

impl Index {
    fn check(&self) -> Result<()> {
        if !canonical_id(&self.root.witness) {
            return Err("Invalid attachment namespace receipt".into());
        }
        let mut total = 0;
        let mut count = 0;
        let mut pending = 0;
        for (id, worker) in &self.workers {
            if !canonical_id(&id.0) {
                return Err("Invalid agent attachment receipt".into());
            }
            for (key, batch) in worker.batches() {
                if !canonical_id(key)
                    || batch.bytes > MAX_BATCH_BYTES
                    || batch.leaf.identity.device != self.root.identity.device
                    || !canonical_id(&batch.leaf.witness)
                    || batch.files.is_empty()
                    || batch.files.len() > MAX_FILES
                    || batch.files.iter().enumerate().any(|(i, name)| {
                        let prefix = format!("file-{i}");
                        !name.strip_prefix(&prefix).is_some_and(|s| {
                            s.is_empty()
                                || s.strip_prefix('.').is_some_and(|e| {
                                    !e.is_empty()
                                        && e.len() <= 8
                                        && e.bytes().all(|b| b.is_ascii_alphanumeric())
                                })
                        })
                    })
                {
                    return Err("Invalid attachment batch receipt".into());
                }
            }
            let (bytes, batches) = worker.usage();
            if bytes > WORKER_BYTES
                || batches > WORKER_BATCHES
                || worker.leaf.identity.device != self.root.identity.device
                || !canonical_id(&worker.leaf.witness)
            {
                return Err("Invalid agent attachment accounting".into());
            }
            total += bytes;
            count += batches;
            pending += usize::from(worker.pending.is_some());
        }
        if total > TOTAL_BYTES
            || count > TOTAL_BATCHES
            || pending > MAX_PENDING
            || self.workers.len() > MAX_WORKERS
        {
            return Err("Invalid attachment cache accounting".into());
        }
        Ok(())
    }
}

fn read_index(state: &impl AsFd) -> Result<Option<Index>> {
    let old = match file_at(state, INDEX, OFlag::O_RDONLY) {
        Ok(file) => {
            if inspect(&file, "Attachment index")?.1 > INDEX_LIMIT {
                return Err("Attachment index exceeds size limit".into());
            }
            let mut bytes = Vec::new();
            file.take(INDEX_LIMIT + 1)
                .read_to_end(&mut bytes)
                .map_err(ctx("Read attachment index"))?;
            if bytes.len() as u64 > INDEX_LIMIT {
                return Err("Attachment index exceeds size limit".into());
            }
            Some(serde_json::from_slice::<Index>(&bytes).map_err(ctx("Read attachment index"))?)
        }
        Err(Errno::ENOENT) => None,
        Err(error) => return Err(io_error("Open attachment index")(error)),
    };
    Ok(old)
}

fn persist(state: &impl AsFd, index: &Index) -> Result<()> {
    let data = serde_json::to_vec(index).map_err(ctx("Encode attachment index"))?;
    if data.len() as u64 > INDEX_LIMIT {
        return Err("Attachment index exceeds size limit".into());
    }
    // One fixed, exclusive temporary entry bounds stale state on crashes.
    // Never remove or adopt an unproved temp file.
    const TEMP: &str = "index.next";
    let mut file = file_at(
        state,
        TEMP,
        OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_WRONLY,
    )
    .map_err(io_error("Create attachment index receipt"))?;
    let result = (|| {
        file.write_all(&data)
            .map_err(ctx("Write attachment index"))?;
        file.sync_all().map_err(ctx("Sync attachment index"))?;
        renameat(state, TEMP, state, INDEX).map_err(io_error("Install attachment index"))
    })();
    if result.is_err() {
        let _ = unlinkat(state, TEMP, UnlinkatFlags::NoRemoveDir);
    }
    result
}
