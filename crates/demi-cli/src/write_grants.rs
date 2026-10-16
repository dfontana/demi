//! Offline owner configuration only: no runtime, recovery, approval, or dispatch.
use std::io::{self, Write};

use anyhow::Result;
use demi_core::{EffectKind, Store};

fn unavailable() -> anyhow::Error {
    anyhow::anyhow!("write workspace grant unavailable")
}

pub async fn inspect(store: &Store, agent: &str) -> Result<()> {
    // Core-only inspection deliberately permits missing/replaced roots and opaque legacy scopes.
    let grant = store
        .effect_grant(agent, EffectKind::Write)
        .await
        .map_err(|_| unavailable())?;
    let mut text = serde_json::to_string(&serde_json::json!({
        "agent_id": grant.agent_id,
        "kind": "write",
        "scope": grant.scope,
        "epoch": grant.epoch,
    }))
    .map_err(|_| unavailable())?;
    text.push('\n');
    output(text).await
}

/// Inspect proposed configuration only, not startup readiness or durable authorization.
/// The optional Read scope is an ID comparison, not a query or change to the Read grant.
/// Reconstruction pins/checks the full registration without reading targets or .gitignore.
/// No second reconstruction is needed for an identical proposed Read scope.
pub async fn check(
    store: &Store,
    agent: &str,
    scope: &str,
    read_scope: Option<&str>,
) -> Result<()> {
    let unavailable = || anyhow::anyhow!("write workspace check unavailable");
    if read_scope.is_some_and(|read| read != scope) {
        return Err(unavailable());
    }
    let grant = store
        .effect_grant(agent, EffectKind::Write)
        .await
        .map_err(|_| unavailable())?;
    let pinned = demi_workspace::registration::reconstruct(store, scope)
        .await
        .map_err(|_| unavailable())?;
    let mut text = serde_json::to_string(&serde_json::json!({
        "agent_id": grant.agent_id,
        "write_scope": scope,
        "read_scope": read_scope,
        "write_grant_matches": grant.scope.as_deref() == Some(scope),
        "write_epoch": grant.epoch,
        "product_write_enabled": false,
    }))
    .map_err(|_| unavailable())?;
    drop(pinned);
    text.push('\n');
    output(text)
        .await
        .map_err(|_| anyhow::anyhow!("write workspace check output unavailable"))
}

pub async fn grant(store: &Store, agent: &str, scope: &str) -> Result<()> {
    demi_workspace::registration::grant_write(store, agent, scope)
        .await
        .map_err(|_| unavailable())?;
    output("Write workspace grant configured; no effect approved or dispatched.\n".into()).await
}

pub async fn revoke(store: &Store, agent: &str) -> Result<()> {
    // Revocation must not depend on registration or filesystem availability.
    store
        .set_effect_grant(agent, EffectKind::Write, None)
        .await
        .map_err(|_| unavailable())?;
    output("Write workspace grant revoked; no effect dispatched or undone.\n".into()).await
}

async fn output(text: String) -> Result<()> {
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        stdout.write_all(text.as_bytes())?;
        stdout.flush()
    })
    .await
    .map_err(|_| output_unavailable())?
    .map_err(|_| output_unavailable())
}

fn output_unavailable() -> anyhow::Error {
    // A nonzero exit after the Store operation does not prove that it was not committed.
    anyhow::anyhow!(
        "write workspace grant output unavailable; inspect persisted grant before retrying"
    )
}
