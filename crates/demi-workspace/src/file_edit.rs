//! Trusted-local file-edit preflight and library-only approved/parked writers.
//! Preflight and revalidation are inert observations, never authority to write.
//! The writers borrow or consume a single winning dispatch and recheck live approval,
//! registration, policy and exact before-state before atomic rename. It supports direct children
//! of a pinned Linux root only, existing nonempty UTF-8 single-link regular files,
//! plain mode/ownership and no extended attributes. No create/delete, nested edit,
//! patch, process execution, runtime model offer or frontend is installed.

/// Trusted-host mapping of a single untrusted provider proposal to an inert edit.
/// No model-facing definition or runtime dispatch is installed.
pub mod model;
#[cfg(target_os = "linux")]
use demi_core::EffectKind;
use demi_core::{ApprovalRequest, ApprovedDispatch, ApprovedWriteHost, ParkedDispatch, Store};
#[cfg(target_os = "linux")]
use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
use crate::{EditIdentity, registration};
#[cfg(target_os = "linux")]
use demi_core::store::WorkspaceRegistration;
#[cfg(target_os = "linux")]
use std::{io::Write, os::fd::OwnedFd};

/// Exact before/replacement byte ceiling EACH (not characters). The full serialized
/// ApprovalRequest is additionally capped at 16 KiB, including JSON byte-array and
/// diff escaping. Over-budget requests fail entirely, never truncate.
pub const MAX_EDIT_BYTES: usize = 512;
pub const MAX_APPROVAL_BYTES: usize = 16 * 1024;
pub const VERSION: &str = "demi-file-replace-v1";
const OPERATION: &str = "replace_existing_file";

/// Caller-supplied proposal. Scope is intentionally absent: it must come from a saved
/// registration and cannot be taken from an arbitrary ReadOnly capability.
pub struct FileReplacement {
    pub invocation_id: String,
    pub path: String,
    pub replacement: Vec<u8>,
}

/// Sensitive owner-only inspection. Never send before-state, replacement or diff to a
/// provider, guest, logs or public events. This is not proof of approval or authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEditReview {
    pub before: Vec<u8>,
    pub replacement: Vec<u8>,
    /// Whole-file ASCII-only JSON string literals: `\\n`, `\\r`, tabs, quotes,
    /// backslashes and all non-ASCII Unicode (including bidi controls) are escaped.
    /// No line heuristics.
    pub diff: String,
}

#[cfg(target_os = "linux")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parameters {
    registration_root: String,
    registration_descriptor: String,
    identity: EditIdentity,
    before: Vec<u8>,
    replacement: Vec<u8>,
    diff: String,
}

#[cfg(target_os = "linux")]
fn valid_text(bytes: &[u8]) -> anyhow::Result<&str> {
    anyhow::ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_EDIT_BYTES,
        "invalid edit size"
    );
    std::str::from_utf8(bytes).map_err(|_| anyhow::anyhow!("edit must be UTF-8"))
}

#[cfg(target_os = "linux")]
fn visible_json(text: &str) -> anyhow::Result<String> {
    // serde_json escapes C0 controls. Escape the remaining non-ASCII code points as
    // UTF-16 JSON units too, so bidi/zero-width formatting cannot spoof review text.
    let json = serde_json::to_string(text)?;
    let mut visible = String::new();
    for character in json.chars() {
        if character.is_ascii() && !character.is_control() {
            visible.push(character);
        } else {
            let mut units = [0; 2];
            for unit in character.encode_utf16(&mut units) {
                visible.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    Ok(visible)
}

#[cfg(target_os = "linux")]
fn render(path: &str, before: &str, after: &str) -> anyhow::Result<String> {
    // JSON strings represent even embedded newlines/control bytes exactly. The before
    // and after are entire contents, not a lossy/truncated line-oriented patch.
    Ok(format!(
        "--- {}\n+++ {}\n-{}\n+{}\n",
        visible_json(path)?,
        visible_json(path)?,
        visible_json(before)?,
        visible_json(after)?,
    ))
}

// Match schema-8 approval field rules in both construction and decoding. Path
// grammar alone rejects ASCII controls, but core fields reject Unicode controls too.
#[cfg(target_os = "linux")]
fn valid_field(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
}

#[cfg(target_os = "linux")]
fn valid_target(path: &str) -> bool {
    valid_field(path) && crate::validate(path).is_ok()
}

#[cfg(target_os = "linux")]
fn decode(request: &ApprovalRequest) -> anyhow::Result<Parameters> {
    anyhow::ensure!(
        request.kind == EffectKind::Write
            && request.operation == OPERATION
            && request.version == VERSION
            && valid_field(&request.scope)
            && valid_field(&request.invocation_id)
            && valid_target(&request.target)
            && request.parameters.len() <= MAX_APPROVAL_BYTES
            && serde_json::to_vec(request)?.len() <= MAX_APPROVAL_BYTES,
        "invalid file edit request"
    );
    let params: Parameters = serde_json::from_slice(&request.parameters)?;
    anyhow::ensure!(
        serde_json::to_vec(&params)? == request.parameters,
        "noncanonical file edit parameters"
    );
    let before = valid_text(&params.before)?;
    let replacement = valid_text(&params.replacement)?;
    anyhow::ensure!(before != replacement, "unchanged file edit");
    anyhow::ensure!(
        params.diff == render(&request.target, before, replacement)?,
        "file edit diff changed"
    );
    Ok(params)
}

/// Strictly decode the typed payload and verify its diff/metadata format. This does
/// NOT check the current workspace or establish consent; use `revalidate` for that.
pub fn inspect(request: &ApprovalRequest) -> anyhow::Result<FileEditReview> {
    #[cfg(target_os = "linux")]
    {
        let params = decode(request)?;
        Ok(FileEditReview {
            before: params.before,
            replacement: params.replacement,
            diff: params.diff,
        })
    }
    #[cfg(target_os = "macos")]
    {
        let _ = request;
        anyhow::bail!("file edit preflight unavailable")
    }
}

/// Reconstruct the saved registration, apply its v1/v2 policy, pin the target and
/// snapshot raw bytes and inode metadata. No ReadOnly redaction is used for before-state.
/// SQLite work remains on its worker; filesystem I/O runs on a blocking worker.
pub async fn preflight(
    store: &Store,
    scope: &str,
    edit: FileReplacement,
) -> anyhow::Result<ApprovalRequest> {
    #[cfg(target_os = "linux")]
    {
        anyhow::ensure!(
            valid_field(&edit.invocation_id) && valid_target(&edit.path),
            "invalid file edit name"
        );
        valid_text(&edit.replacement)?;
        let reg = store.registered_workspace(scope).await?;
        let scope = reg.scope.clone(); // Never derive scope from a free ReadOnly instance.
        tokio::task::spawn_blocking(move || {
            let cap = registration::checked(reg.clone())?;
            let (before, identity) = cap
                .edit_before(&edit.path, MAX_EDIT_BYTES)
                .map_err(|_| anyhow::anyhow!("file edit target or policy denied"))?;
            let before_text = valid_text(&before)?;
            let replacement_text = valid_text(&edit.replacement)?;
            anyhow::ensure!(before_text != replacement_text, "unchanged file edit");
            let diff = render(&edit.path, before_text, replacement_text)?;
            let params = Parameters {
                registration_root: reg.root,
                registration_descriptor: reg.descriptor,
                identity,
                before,
                replacement: edit.replacement,
                diff,
            };
            let request = ApprovalRequest {
                invocation_id: edit.invocation_id,
                kind: EffectKind::Write,
                operation: OPERATION.into(),
                target: edit.path,
                parameters: serde_json::to_vec(&params)?,
                version: VERSION.into(),
                scope,
            };
            anyhow::ensure!(
                request.parameters.len() <= MAX_APPROVAL_BYTES
                    && serde_json::to_vec(&request)?.len() <= MAX_APPROVAL_BYTES,
                "file edit approval exceeds bound"
            );
            Ok(request)
        })
        .await?
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (store, scope, edit);
        anyhow::bail!("file edit preflight unavailable")
    }
}

/// Validate every persisted request field against the core's immutable approval row,
/// re-open its saved registration and produce the exact same request anew from the
/// current pinned file, then compare byte-for-byte.
/// Invoke before any future execution, *in addition* to core approved dispatch checks.
/// This is still only an observation, never a safe write authorization by itself.
pub async fn revalidate(
    store: &Store,
    request: &ApprovalRequest,
) -> anyhow::Result<FileEditReview> {
    #[cfg(target_os = "linux")]
    {
        let params = decode(request)?;
        let persisted = store.approval(&request.invocation_id).await?;
        anyhow::ensure!(
            persisted.request == *request,
            "persisted file edit request changed"
        );
        let reg = store.registered_workspace(&request.scope).await?;
        anyhow::ensure!(
            reg.root == params.registration_root
                && reg.descriptor == params.registration_descriptor,
            "file edit registration changed"
        );
        let fresh = preflight(
            store,
            &request.scope,
            FileReplacement {
                invocation_id: request.invocation_id.clone(),
                path: request.target.clone(),
                replacement: params.replacement,
            },
        )
        .await?;
        anyhow::ensure!(
            fresh == *request,
            "file edit before-state or identity changed"
        );
        inspect(request)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (store, request);
        anyhow::bail!("file edit revalidation unavailable")
    }
}

/// Explicit library-only adapter for `Runtime::start_with_approved_writes`.
/// Borrows the exact receipt, joins all filesystem work/cleanup before returning,
/// and never finalizes it: only the runtime (or a direct caller) records the outcome.
/// Success means rename AND directory fsync, even if the run was fenced meanwhile.
/// No model-facing offer, proposal routing or frontend is installed. Linux only;
/// macOS fails closed. The same narrow atomic-save/no-CAS limits as `write_parked` apply.
///
/// Direct trait callers must await execution and finalize their receipt explicitly.
/// Dropping/aborting this borrowed future can detach blocking work and lose its
/// outcome observation; unlike the owned writer wrappers it is not cancellation-safe.
/// The runtime retains admitted workers through fenced shutdown and joins them.
#[derive(Default)]
pub struct ApprovedFileWriteHost {
    #[cfg(all(test, target_os = "linux"))]
    hooks: std::sync::Mutex<Option<WriteHooks>>,
}

#[async_trait::async_trait]
impl ApprovedWriteHost for ApprovedFileWriteHost {
    async fn execute(&self, store: &Store, dispatch: &ParkedDispatch) -> anyhow::Result<()> {
        #[cfg(target_os = "macos")]
        {
            let _ = (store, dispatch);
            anyhow::bail!("parked write unavailable")
        }
        #[cfg(target_os = "linux")]
        {
            #[cfg(test)]
            let hooks = self.hooks.lock().unwrap().take().unwrap_or_default();
            write_linux(
                store,
                WriteReceipt::Parked(dispatch),
                #[cfg(test)]
                hooks,
            )
            .await
            .map_err(|_| anyhow::anyhow!("parked write failed; outcome unknown"))
        }
    }
}

// Private deterministic barriers, absent from non-test builds and public APIs.
#[cfg(all(test, target_os = "linux"))]
#[derive(Default)]
struct WriteHooks {
    before_handoff: Option<Box<dyn FnOnce() -> anyhow::Result<()> + Send>>,
    before_rename: Option<Box<dyn FnOnce() -> anyhow::Result<()> + Send>>,
    after_stage: Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>>,
    on_cleanup: Option<Box<dyn FnOnce() + Send>>,
    after_effect: Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>>,
}

/// Apply a winning parked proposal after verifying its *persisted original* model
/// proposal maps to this exact receipt, and rechecking the live dispatch. Live
/// success pairs the fixed result to the original provider call; any started Linux
/// failure is unknown and requires explicit owner closure/reconciliation. No runtime
/// or model-facing write offer is installed. The filesystem limits below also apply.
pub async fn write_parked(store: &Store, dispatch: ParkedDispatch) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = (store, dispatch);
        anyhow::bail!("parked write unavailable")
    }
    #[cfg(target_os = "linux")]
    {
        write_with_barriers(
            store,
            WriteDispatch::Parked(dispatch),
            #[cfg(test)]
            WriteHooks::default(),
        )
        .await
    }
}

/// Apply one winning approved receipt. Only a direct child of the saved Linux root
/// is supported (preflight can inspect nested targets, but the writer rejects them).
/// Errors expose no target, bytes or OS diagnostics. Any started failure is unknown;
/// never retry or infer a pre-rename failure was durably not-started. A success means
/// rename and directory fsync succeeded and the core accepted fenced completion.
/// This is NOT filesystem CAS: an external edit in the final check-to-rename gap
/// remains possible under the trusted-local, non-hostile-concurrent-writer model.
pub async fn write_approved(store: &Store, dispatch: ApprovedDispatch) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = (store, dispatch);
        anyhow::bail!("approved write unavailable")
    }
    #[cfg(target_os = "linux")]
    {
        write_with_barriers(
            store,
            WriteDispatch::Approved(dispatch),
            #[cfg(test)]
            WriteHooks::default(),
        )
        .await
    }
}

#[cfg(all(test, target_os = "linux"))]
async fn write_parked_with_test_barriers(
    store: &Store,
    dispatch: ParkedDispatch,
    before_rename: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
    after_stage: impl Future<Output = ()> + Send + 'static,
    on_cleanup: impl FnOnce() + Send + 'static,
) -> anyhow::Result<()> {
    write_with_barriers(
        store,
        WriteDispatch::Parked(dispatch),
        WriteHooks {
            before_rename: Some(Box::new(before_rename)),
            after_stage: Some(Box::pin(after_stage)),
            on_cleanup: Some(Box::new(on_cleanup)),
            ..WriteHooks::default()
        },
    )
    .await
}

#[cfg(all(test, target_os = "linux"))]
async fn write_approved_with_hook(
    store: &Store,
    dispatch: ApprovedDispatch,
    before_rename: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
) -> anyhow::Result<()> {
    write_with_barriers(
        store,
        WriteDispatch::Approved(dispatch),
        WriteHooks {
            before_rename: Some(Box::new(before_rename)),
            ..WriteHooks::default()
        },
    )
    .await
}

#[cfg(all(test, target_os = "linux"))]
async fn write_approved_with_test_barriers(
    store: &Store,
    dispatch: ApprovedDispatch,
    before_rename: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
    after_stage: impl Future<Output = ()> + Send + 'static,
    on_cleanup: impl FnOnce() + Send + 'static,
) -> anyhow::Result<()> {
    write_with_barriers(
        store,
        WriteDispatch::Approved(dispatch),
        WriteHooks {
            before_rename: Some(Box::new(before_rename)),
            after_stage: Some(Box::pin(after_stage)),
            on_cleanup: Some(Box::new(on_cleanup)),
            ..WriteHooks::default()
        },
    )
    .await
}

// Keep the two core receipts distinct: only the parked path must prove that
// the original provider proposal semantically matches the exact owner request.
// Neither receipt is cloned or converted into another type.
#[cfg(target_os = "linux")]
enum WriteDispatch {
    Approved(ApprovedDispatch),
    Parked(ParkedDispatch),
}

#[cfg(target_os = "linux")]
impl WriteDispatch {
    fn receipt(&self) -> WriteReceipt<'_> {
        match self {
            Self::Approved(d) => WriteReceipt::Approved(d),
            Self::Parked(d) => WriteReceipt::Parked(d),
        }
    }

    async fn complete(&self, store: &Store) -> anyhow::Result<bool> {
        match self {
            Self::Approved(d) => store.complete_approved_effect(d).await,
            Self::Parked(d) => store.complete_parked_effect(d).await,
        }
    }

    async fn fail(&self, store: &Store) -> anyhow::Result<bool> {
        match self {
            Self::Approved(d) => store.fail_approved_effect(d).await,
            Self::Parked(d) => store.fail_parked_effect(d).await,
        }
    }

    fn error(&self) -> &'static str {
        match self {
            Self::Approved(_) => "approved write failed; outcome unknown",
            Self::Parked(_) => "parked write failed; outcome unknown",
        }
    }
}

// Borrow the receipt itself, never clone or convert it. Filesystem execution has
// no finalization methods; the owned wrappers and runtime retain that responsibility.
#[cfg(target_os = "linux")]
enum WriteReceipt<'a> {
    Approved(&'a ApprovedDispatch),
    Parked(&'a ParkedDispatch),
}

#[cfg(target_os = "linux")]
impl WriteReceipt<'_> {
    fn request(&self) -> &ApprovalRequest {
        match self {
            Self::Approved(d) => d.request(),
            Self::Parked(d) => d.request(),
        }
    }

    async fn check_before_stage(&self, store: &Store) -> anyhow::Result<()> {
        match self {
            Self::Approved(d) => {
                anyhow::ensure!(store.approved_dispatch_live(d).await?, "stale dispatch");
                revalidate(store, d.request()).await?;
            }
            Self::Parked(d) => {
                // Store identity is checked by core before any filesystem observation.
                anyhow::ensure!(store.parked_dispatch_live(d).await?, "stale dispatch");
                let parked = store.parked_approval(&d.request().invocation_id).await?;
                anyhow::ensure!(parked.approval.request == *d.request(), "request changed");
                model::revalidate_parked(store, &d.request().invocation_id).await?;
            }
        }
        Ok(())
    }

    async fn live(&self, store: &Store) -> anyhow::Result<bool> {
        match self {
            Self::Approved(d) => store.approved_dispatch_live(d).await,
            Self::Parked(d) => store.parked_dispatch_live(d).await,
        }
    }
}

#[cfg(target_os = "linux")]
async fn write_with_barriers(
    store: &Store,
    dispatch: WriteDispatch,
    #[cfg(test)] hooks: WriteHooks,
) -> anyhow::Result<()> {
    // Once polled, the task owns the receipt and Store through filesystem commit
    // AND ledger finalization. Dropping the caller cannot strand a late rename
    // without its success observation. A runtime/process shutdown remains unknown.
    let store = store.clone();
    let error = dispatch.error();
    let task = tokio::spawn(async move {
        let result: anyhow::Result<()> = async {
            write_linux(
                &store,
                dispatch.receipt(),
                #[cfg(test)]
                hooks,
            )
            .await?;
            anyhow::ensure!(dispatch.complete(&store).await?, "completion fenced");
            Ok(())
        }
        .await;
        if result.is_err() {
            // A failed directory fsync, late fence or blocking worker failure may
            // follow a successful rename. Do not roll back an uncertain effect.
            let _ = dispatch.fail(&store).await;
        }
        result.map_err(|_| anyhow::anyhow!(dispatch.error()))
    });
    task.await.map_err(|_| anyhow::anyhow!(error))?
}

#[cfg(target_os = "linux")]
fn writer_request(request: &ApprovalRequest) -> anyhow::Result<Parameters> {
    let params = decode(request)?;
    anyhow::ensure!(!request.target.contains('/'), "nested write unsupported");
    Ok(params)
}

#[cfg(target_os = "linux")]
fn current_file(
    reg: WorkspaceRegistration,
    request: &ApprovalRequest,
    params: &Parameters,
) -> anyhow::Result<(OwnedFd, u32, u32)> {
    anyhow::ensure!(
        reg.scope == request.scope
            && reg.root == params.registration_root
            && reg.descriptor == params.registration_descriptor,
        "registration changed"
    );
    let cap = registration::checked(reg)?;
    let (before, identity) = cap
        .edit_before(&request.target, MAX_EDIT_BYTES)
        .map_err(|_| anyhow::anyhow!("target or policy changed"))?;
    anyhow::ensure!(
        before == params.before && identity == params.identity,
        "target changed"
    );
    let (mode, uid, gid) = cap
        .edit_supported_mode(&request.target)
        .map_err(|_| anyhow::anyhow!("unsupported target metadata"))?;
    anyhow::ensure!(mode == params.identity.permissions(), "target mode changed");
    Ok((cap.edit_writer_root()?, uid, gid))
}

#[cfg(target_os = "linux")]
struct Staged {
    directory: OwnedFd,
    name: String,
    file: OwnedFd,
    cleanup: bool,
    #[cfg(test)]
    cleanup_hook: Option<Box<dyn FnOnce() + Send>>,
}

#[cfg(target_os = "linux")]
impl Staged {
    // Inspect the name without opening it for I/O: an unrelated FIFO/device must
    // neither block validation nor have open-time effects. All I/O uses our fd.
    fn checked_metadata(&self) -> anyhow::Result<rustix::fs::Stat> {
        let named = rustix::fs::statat(
            &self.directory,
            self.name.as_str(),
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
        )?;
        let owned = rustix::fs::fstat(&self.file)?;
        anyhow::ensure!(
            (named.st_dev, named.st_ino) == (owned.st_dev, owned.st_ino),
            "staged file replaced"
        );
        Ok(owned)
    }
}

#[cfg(target_os = "linux")]
impl Drop for Staged {
    fn drop(&mut self) {
        if !self.cleanup {
            return;
        }
        #[cfg(test)]
        if let Some(hook) = self.cleanup_hook.take() {
            hook();
        }
        // Never unlink another file (or a symlink) moved into our staging name.
        // Best effort only: a hostile concurrent rename between stat and unlink
        // is outside the trusted-local directory model, not a filesystem CAS.
        if self.checked_metadata().is_ok() {
            let _ = rustix::fs::unlinkat(
                &self.directory,
                self.name.as_str(),
                rustix::fs::AtFlags::empty(),
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn stage(
    reg: WorkspaceRegistration,
    request: &ApprovalRequest,
    params: &Parameters,
) -> anyhow::Result<Staged> {
    use rustix::fs::{Mode, OFlags, fchmod, fsync, openat};
    let (directory, uid, gid) = current_file(reg, request, params)?;
    // Per-process monotonic suffix plus O_EXCL prevents accidental reuse; this
    // is not a hostile same-UID directory isolation mechanism. Bound collisions.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..8 {
        let name = format!(
            ".demi-write-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let Ok(file) = openat(
            &directory,
            name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        ) else {
            continue;
        };
        let staged = Staged {
            directory,
            name,
            file,
            cleanup: true,
            #[cfg(test)]
            cleanup_hook: None,
        };
        let mode = Mode::from_bits(params.identity.permissions())
            .ok_or_else(|| anyhow::anyhow!("unsupported mode"))?;
        let mut output = std::fs::File::from(staged.file.try_clone()?);
        output.write_all(&params.replacement)?;
        fchmod(&output, mode)?;
        // On ACL-inheriting filesystems a new file may acquire xattrs. Deny
        // unsupported metadata rather than silently install altered security state.
        let metadata = staged.checked_metadata()?;
        anyhow::ensure!(
            (metadata.st_uid, metadata.st_gid) == (uid, gid)
                && metadata.st_mode as u32 & 0o777 == params.identity.permissions(),
            "unsupported ownership or mode"
        );
        let extended = rustix::fs::statx(
            &staged.file,
            "",
            rustix::fs::AtFlags::EMPTY_PATH | rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
            rustix::fs::StatxFlags::BASIC_STATS,
        )?;
        anyhow::ensure!(
            extended.stx_attributes.is_empty(),
            "unsupported staged metadata"
        );
        let mut attrs = [0u8; 1];
        anyhow::ensure!(
            rustix::fs::flistxattr(&staged.file, &mut attrs[..])? == 0,
            "unsupported staged metadata"
        );
        fsync(&staged.file)?;
        return Ok(staged);
    }
    anyhow::bail!("unable to stage write")
}

#[cfg(target_os = "linux")]
fn commit_stage(
    mut staged: Staged,
    reg: WorkspaceRegistration,
    request: &ApprovalRequest,
    params: &Parameters,
    before_rename: impl FnOnce() -> anyhow::Result<()>,
    after_rename: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    use rustix::fs::{fsync, renameat};
    let (directory, uid, gid) = current_file(reg, request, params)?;
    let metadata = staged.checked_metadata()?;
    anyhow::ensure!(
        (metadata.st_uid, metadata.st_gid) == (uid, gid),
        "ownership changed"
    );
    let a = rustix::fs::fstat(&directory)?;
    let b = rustix::fs::fstat(&staged.directory)?;
    anyhow::ensure!((a.st_dev, a.st_ino) == (b.st_dev, b.st_ino), "root changed");
    before_rename()?;
    // No portable compare-and-swap of the checked destination. Other processes
    // changing it right here are explicitly outside this writer's guarantee.
    renameat(
        &staged.directory,
        staged.name.as_str(),
        &directory,
        request.target.as_str(),
    )?;
    // The staging name is no longer ours after rename; never unlink a new
    // file another caller subsequently creates at that name.
    staged.cleanup = false;
    after_rename()?;
    fsync(&directory)?;
    Ok(())
}

#[cfg(target_os = "linux")]
async fn write_linux(
    store: &Store,
    dispatch: WriteReceipt<'_>,
    #[cfg(test)] hooks: WriteHooks,
) -> anyhow::Result<()> {
    let request = dispatch.request();
    let params = writer_request(request)?;
    dispatch.check_before_stage(store).await?;
    let reg = store.registered_workspace(&request.scope).await?;
    let request_for_stage = request.clone();
    let stage_params = decode(request)?;
    let (staged_tx, staged_rx) = tokio::sync::oneshot::channel();
    let (commit_tx, commit_rx) = std::sync::mpsc::channel();
    let request_for_commit = request.clone();
    // The blocking worker owns Staged from creation through commit or cleanup.
    // In particular, failed DB checks, cancelled tasks and dropped handoff senders
    // cannot run the inode check/unlink from an async destructor. A lost receiver
    // merely closes the channel, so the worker drops the staged file on its thread.
    let worker = tokio::task::spawn_blocking(move || {
        let staged = stage(reg, &request_for_stage, &stage_params)?;
        #[cfg(test)]
        let mut staged = staged;
        #[cfg(test)]
        {
            staged.cleanup_hook = hooks.on_cleanup;
            if let Some(hook) = hooks.before_handoff
                && let Err(error) = hook()
            {
                // Simulate a failed stage-ready handoff while cleanup still runs.
                drop(staged_tx);
                return Err(error);
            }
        }
        staged_tx
            .send(())
            .map_err(|_| anyhow::anyhow!("staging handoff lost"))?;
        let reg = commit_rx
            .recv()
            .map_err(|_| anyhow::anyhow!("commit authorization lost"))?;
        commit_stage(
            staged,
            reg,
            &request_for_commit,
            &params,
            || {
                #[cfg(test)]
                if let Some(hook) = hooks.before_rename {
                    return hook();
                }
                Ok(())
            },
            || Ok(()),
        )
    });
    // Even a stage failure/panic or lost notification must join the worker: it
    // may still be unwinding and cleaning up. Never `?` out of this handoff.
    let decision = match staged_rx.await {
        Ok(()) => {
            async {
                #[cfg(test)]
                if let Some(hook) = hooks.after_stage {
                    hook.await;
                }
                // No SQLite transaction spans disk I/O. Recheck the run/grant after
                // staging before authorizing the blocking worker's final checks.
                anyhow::ensure!(dispatch.live(store).await?, "stale dispatch");
                store.registered_workspace(&request.scope).await
            }
            .await
        }
        Err(error) => Err(error.into()),
    };
    match decision {
        Ok(reg) => {
            if commit_tx.send(reg).is_err() {
                let _ = worker.await;
                anyhow::bail!("commit worker lost");
            }
            worker.await??;
        }
        Err(error) => {
            drop(commit_tx); // wake the worker; it owns inode-aware cleanup
            let _ = worker.await; // do not report failure before cleanup has finished
            return Err(error);
        }
    }
    #[cfg(test)]
    if let Some(hook) = hooks.after_effect {
        hook.await;
    }
    // A fence during an already authorized rename cannot erase observed success.
    // The runtime/owned wrapper, not filesystem execution, finalizes the receipt.
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
#[path = "file_edit_writer_tests.rs"]
mod writer_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "file_edit_runtime_tests.rs"]
mod runtime_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "file_edit_subprocess_tests.rs"]
mod subprocess_tests;
