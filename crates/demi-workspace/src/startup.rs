//! Explicit registered-workspace startup boundary, shared by product and library
//! Read/Write-proposal callers. Preparation is inert: no runtime,
//! recovery, scheduling, grants, target reads or dynamic policy evaluation.
use std::sync::Arc;

use anyhow::{Result, anyhow, ensure};
use demi_core::{Provider, Store};

use crate::{
    file_edit::model::FileWriteProposalHost,
    host::NativeReadHost,
    process::{self, NativeProcessProposalHost, ProcessPolicyV1},
    registration,
};

/// Validated selections plus the subsequently constructed provider. Both hosts
/// may be prepared for the same scope; preparation does not start a runtime.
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
    Ok(
        prepare_internal(store, read_scope, write_scope, None, make_provider)
            .await?
            .startup,
    )
}

/// Source-compatible wrapper: the old PreparedStartup remains unchanged.
pub struct PreparedProcessStartup {
    pub startup: PreparedStartup,
    pub process_proposal_host: Option<Arc<NativeProcessProposalHost>>,
}

/// Explicit Process selection is a scope/policy pair. All selected opaque IDs
/// must match exactly before any reconstruction or provider/credential factory.
/// Policy is a previously strict-loaded owner snapshot; no config is inherited.
pub async fn prepare_with_process<F>(
    store: &Store,
    read_scope: Option<&str>,
    write_scope: Option<&str>,
    process: Option<(&str, &ProcessPolicyV1)>,
    make_provider: F,
) -> Result<PreparedProcessStartup>
where
    F: FnOnce() -> Result<Arc<dyn Provider>>,
{
    prepare_internal(store, read_scope, write_scope, process, make_provider).await
}

async fn prepare_internal<F>(
    store: &Store,
    read_scope: Option<&str>,
    write_scope: Option<&str>,
    process_selection: Option<(&str, &ProcessPolicyV1)>,
    make_provider: F,
) -> Result<PreparedProcessStartup>
where
    F: FnOnce() -> Result<Arc<dyn Provider>>,
{
    let selected = read_scope
        .or(write_scope)
        .or(process_selection.map(|(scope, _)| scope));
    ensure!(
        [
            read_scope,
            write_scope,
            process_selection.map(|(scope, _)| scope)
        ]
        .into_iter()
        .flatten()
        .all(|scope| Some(scope) == selected),
        "workspace startup scopes must match"
    );
    // Identical IDs share exactly one full reconstruction. In the Write-only
    // case keep the pinned capability alive through host/factory construction.
    let mut pinned = match selected {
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
    let process_proposal_host = match process_selection {
        Some((scope, policy)) => {
            process::validate_policy(store, scope, policy)
                .await
                .map_err(|_| anyhow!("workspace startup validation failed"))?;
            Some(Arc::new(
                NativeProcessProposalHost::new(scope, policy.clone())
                    .map_err(|_| anyhow!("workspace startup validation failed"))?
                    .with_advertisement(),
            ))
        }
        None => None,
    };
    let provider = make_provider().map_err(|_| anyhow!("provider startup failed"))?;
    drop(pinned);
    Ok(PreparedProcessStartup {
        startup: PreparedStartup {
            provider,
            read_host,
            write_proposal_host,
        },
        process_proposal_host,
    })
}
