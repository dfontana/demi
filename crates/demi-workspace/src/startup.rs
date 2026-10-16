//! Explicit registered-workspace startup boundary, shared by product Read startup
//! and library-only Write proposal callers. Preparation is inert: no runtime,
//! recovery, scheduling, grants, target reads or dynamic policy evaluation.
use std::sync::Arc;

use anyhow::{Result, anyhow, ensure};
use demi_core::{Provider, Store};

use crate::{file_edit::model::FileWriteProposalHost, host::NativeReadHost, registration};

/// Validated selections plus the subsequently constructed provider. Both hosts
/// may be prepared for the same scope; this does not provide a combined runtime.
pub struct PreparedStartup {
    pub provider: Arc<dyn Provider>,
    pub read_host: Option<Arc<NativeReadHost>>,
    pub write_proposal_host: Option<Arc<FileWriteProposalHost>>,
}

/// Validate opaque-ID compatibility and the full saved registration before the
/// provider factory (including any model/credential access). Write-only selection
/// never installs a Read host. Factory and validation failures expose fixed text,
/// not sensitive descriptors or nested diagnostics. Store opening/migration is the
/// caller's earlier responsibility; this is point-in-time validation, not a lock.
pub async fn prepare<F>(
    store: &Store,
    read_scope: Option<&str>,
    write_scope: Option<&str>,
    make_provider: F,
) -> Result<PreparedStartup>
where
    F: FnOnce() -> Result<Arc<dyn Provider>>,
{
    if let (Some(read), Some(write)) = (read_scope, write_scope) {
        ensure!(read == write, "workspace startup scopes must match");
    }
    // Identical IDs share exactly one full reconstruction. In the Write-only
    // case keep the pinned capability alive through host/factory construction.
    let mut pinned = match read_scope.or(write_scope) {
        Some(scope) => Some(
            registration::reconstruct(store, scope)
                .await
                .map_err(|_| anyhow!("workspace startup validation failed"))?,
        ),
        None => None,
    };
    let read_host = match read_scope {
        Some(scope) => Some(Arc::new(
            NativeReadHost::new(scope, pinned.take().expect("selected scope reconstructed"))
                .map_err(|_| anyhow!("workspace startup validation failed"))?,
        )),
        None => None,
    };
    let write_proposal_host = match write_scope {
        Some(scope) => Some(Arc::new(
            FileWriteProposalHost::new(scope)
                .map_err(|_| anyhow!("workspace startup validation failed"))?
                .with_advertisement(),
        )),
        None => None,
    };
    let provider = make_provider().map_err(|_| anyhow!("provider startup failed"))?;
    drop(pinned);
    Ok(PreparedStartup {
        provider,
        read_host,
        write_proposal_host,
    })
}
