//! Owner-only registration workflow; never used by the default CLI/TUI runtime.
//! New registrations use policy v2: explicit ignored prefixes, protected built-ins, and
//! confined per-operation `.gitignore` rules. V1 retains its original explicit-only semantics.
//! Neither version persists secret redaction tokens or repository policy-file contents.
use std::path::Path;

use demi_core::{EffectKind, Store, store::WorkspaceRegistration};
use serde::{Deserialize, Serialize};

use crate::{Workspace, host::NativeReadHost, readonly::ReadOnly};

#[cfg(target_os = "linux")]
pub(crate) fn supported_identity(
    mask: u32,
    required: u32,
    inode: u64,
    mount: u64,
    birth_seconds: i64,
    birth_nanos: u32,
) -> bool {
    mask & required == required
        && inode != 0
        && mount != 0
        && birth_seconds > 0
        && birth_nanos < 1_000_000_000
}

#[cfg(all(test, target_os = "linux"))]
mod identity_tests {
    use super::supported_identity;

    #[test]
    fn unsupported_or_missing_identity_fails_closed() {
        assert!(supported_identity(0b111, 0b111, 42, 13, 1_700_000_000, 2));
        assert!(!supported_identity(0b011, 0b111, 42, 13, 1_700_000_000, 2));
        assert!(!supported_identity(0b111, 0b111, 42, 0, 1_700_000_000, 2));
        assert!(!supported_identity(0b111, 0b111, 0, 13, 1_700_000_000, 2));
        assert!(!supported_identity(0b111, 0b111, 42, 13, 0, 2));
        assert!(!supported_identity(
            0b111,
            0b111,
            42,
            13,
            1_700_000_000,
            1_000_000_000
        ));
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootIdentity {
    pub boot: String,
    pub mount: u64,
    pub dev_major: u32,
    pub dev_minor: u32,
    pub inode: u64,
    pub birth_seconds: i64,
    pub birth_nanos: u32,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    version: u32,
    identity: RootIdentity,
    ignored: Vec<String>,
}

/// Open and pin the explicitly supplied absolute root *before* persisting its identity.
/// A fresh scope is generated inside Store; no grants transfer from older registrations.
pub async fn register(
    store: &Store,
    root: &Path,
    ignored: Vec<String>,
) -> anyhow::Result<WorkspaceRegistration> {
    anyhow::ensure!(root.is_absolute(), "workspace root must be absolute");
    // SQLite remains on its own worker. Filesystem syscalls do not block the async executor.
    let path = root.to_owned();
    let (root, descriptor) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let root = path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("workspace root must be UTF-8"))?
            .to_owned();
        let workspace = Workspace::open(&path)?;
        let identity = workspace.root_identity()?;
        ReadOnly::with_gitignore(workspace, ignored.clone(), Vec::new())
            .map_err(|_| anyhow::anyhow!("invalid ignored prefixes"))?;
        let descriptor = serde_json::to_string(&Descriptor {
            version: 2,
            identity,
            ignored,
        })?;
        Ok((root, descriptor))
    })
    .await??;
    store.register_workspace(&root, &descriptor).await
}

/// Reopen the saved explicit path, obtain identity from that same pinned handle,
/// validate the *entire* saved policy, and return only the checked capability.
/// An old scope never rebinds to a replacement directory, symlink, or new policy.
pub async fn reconstruct(store: &Store, scope: &str) -> anyhow::Result<ReadOnly> {
    let registration = store.registered_workspace(scope).await?;
    tokio::task::spawn_blocking(move || checked(registration)).await?
}

/// Build a single-scope host only from a saved, revalidated registration.
/// Embedders must still deliberately opt in with `Runtime::start_with_tools`;
/// neither the CLI nor TUI calls this helper.
pub async fn read_host(store: &Store, scope: &str) -> anyhow::Result<NativeReadHost> {
    let read_only = reconstruct(store, scope).await?;
    NativeReadHost::new(scope, read_only).map_err(|_| anyhow::anyhow!("invalid workspace scope"))
}

/// Validate/reconstruct before atomically matching the saved descriptor at grant time.
/// Trusted local-owner API, not an authenticated boundary against arbitrary Rust callers.
pub async fn grant(store: &Store, agent: &str, scope: &str) -> anyhow::Result<()> {
    let registration = store.registered_workspace(scope).await?;
    let descriptor = registration.descriptor.clone();
    let _pinned = tokio::task::spawn_blocking(move || checked(registration)).await??;
    store
        .grant_registered_workspace(agent, scope, &descriptor)
        .await
}

/// Configure a separate per-agent Write scope after checking the saved registration.
/// This point-in-time validation is not a filesystem lock, per-request approval, or
/// process/network permission. It neither reads target files nor evaluates .gitignore.
/// Every grant, including the same scope, advances the core's Write epoch and fences
/// affected approvals. Registration/read grants alone never imply Write consent.
/// Trusted local-owner API, not an authenticated boundary against arbitrary Rust callers.
pub async fn grant_write(store: &Store, agent: &str, scope: &str) -> anyhow::Result<()> {
    let pinned = reconstruct(store, scope).await?;
    let result = store
        .set_effect_grant(agent, EffectKind::Write, Some(scope))
        .await;
    drop(pinned);
    result
}

/// Configure independent Process eligibility only after fresh saved-root validation.
/// This grants no ambient/network/output consent, approves nothing, and enables no
/// runtime. Every mutation advances only the Process epoch, including same-scope grants.
/// macOS reconstruction remains fail-closed.
pub async fn grant_process(store: &Store, agent: &str, scope: &str) -> anyhow::Result<()> {
    let pinned = reconstruct(store, scope)
        .await
        .map_err(|_| anyhow::anyhow!("process workspace validation failed"))?;
    let result = store
        .set_effect_grant(agent, EffectKind::Process, Some(scope))
        .await
        .map_err(|_| anyhow::anyhow!("process workspace grant failed"));
    drop(pinned);
    result
}

pub(crate) fn checked(registration: WorkspaceRegistration) -> anyhow::Result<ReadOnly> {
    let descriptor: Descriptor = serde_json::from_str(&registration.descriptor)
        .map_err(|_| anyhow::anyhow!("invalid workspace descriptor"))?;
    anyhow::ensure!(
        matches!(descriptor.version, 1 | 2),
        "unsupported workspace policy"
    );
    let root = Path::new(&registration.root);
    anyhow::ensure!(root.is_absolute(), "workspace root must be absolute");
    let workspace = Workspace::open(root)?;
    let identity = workspace.root_identity()?;
    anyhow::ensure!(
        identity == descriptor.identity,
        "workspace root identity changed"
    );
    // Never silently upgrade old scopes. V2 binds dynamic, confined .gitignore
    // interpretation, not a snapshot of mutable repository rules.
    let read_only = if descriptor.version == 1 {
        ReadOnly::new(workspace, descriptor.ignored, Vec::new())
    } else {
        ReadOnly::with_gitignore(workspace, descriptor.ignored, Vec::new())
    }
    .map_err(|_| anyhow::anyhow!("invalid workspace policy"))?;
    Ok(read_only)
}
