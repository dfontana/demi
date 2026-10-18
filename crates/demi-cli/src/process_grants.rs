//! Independent offline Process eligibility. A grant is not approval or consent.
use anyhow::Result;
use demi_core::{EffectKind, Store};
use std::io::{self, Write};
fn unavailable() -> anyhow::Error {
    anyhow::anyhow!("process workspace grant unavailable")
}

pub async fn inspect(store: &Store, agent: &str) -> Result<()> {
    let grant = store
        .effect_grant(agent, EffectKind::Process)
        .await
        .map_err(|_| unavailable())?;
    let text = serde_json::to_string(&serde_json::json!({
        "agent_id": grant.agent_id, "kind": "process", "scope": grant.scope, "epoch": grant.epoch,
    }))
    .map_err(|_| unavailable())?;
    output(format!("{text}\n")).await
}
pub async fn grant(store: &Store, agent: &str, scope: &str) -> Result<()> {
    demi_workspace::registration::grant_process(store, agent, scope)
        .await
        .map_err(|_| unavailable())?;
    output("Process workspace grant configured; no effect approved or dispatched.\n".into()).await
}
pub async fn revoke(store: &Store, agent: &str) -> Result<()> {
    // Deliberately core-only, even with an absent root or a legacy opaque scope.
    store
        .set_effect_grant(agent, EffectKind::Process, None)
        .await
        .map_err(|_| unavailable())?;
    output("Process workspace grant revoked; no effect dispatched or undone.\n".into()).await
}
async fn output(text: String) -> Result<()> {
    match tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut out = io::stdout().lock();
        out.write_all(text.as_bytes())?;
        out.flush()
    })
    .await
    {
        Ok(Ok(())) => Ok(()),
        _ => anyhow::bail!(
            "process workspace grant output unavailable; inspect persisted grant before retrying"
        ),
    }
}
