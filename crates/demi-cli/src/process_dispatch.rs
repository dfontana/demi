//! Explicit offline dispatch only: no provider, recovery, enumeration or automatic replay.
use super::effect_dispatch::{self, Kind};
use anyhow::{Result, ensure};
use demi_core::{ApprovalDecision, EffectKind, InvocationState, Runtime, RuntimeConfig, Store};
use demi_workspace::process::{self, ApprovedNativeProcessHost, model};
use std::{
    io::{self, Write},
    sync::Arc,
    time::Duration,
};

fn unavailable() -> anyhow::Error {
    anyhow::anyhow!(
        "process dispatch unavailable; inspect persisted effect before any new submission"
    )
}

pub async fn run(store: &Store, id: &str, scope: &str) -> Result<()> {
    let original = store.parked_approval(id).await.map_err(|_| unavailable())?;
    let request = &original.approval.request;
    ensure!(
        request.kind == EffectKind::Process && request.scope == scope,
        unavailable()
    );
    let review = process::inspect(request).map_err(|_| unavailable())?;
    // Historical completed evidence is checked BEFORE any fresh path observation.
    if original.approval.invocation_state == InvocationState::Succeeded
        && effect_dispatch::paired(Kind::Process, store, &original, &original).await?
    {
        return report(&original, true).await;
    }
    if matches!(
        original.approval.invocation_state,
        InvocationState::Started
            | InvocationState::Unknown
            | InvocationState::Succeeded
            | InvocationState::Failed
    ) {
        return Err(Kind::Process.unknown());
    }
    ensure!(
        original.approval.invocation_state == InvocationState::Intent
            && original.approval.decision == Some(ApprovalDecision::Approved)
            && original.result.is_none(),
        unavailable()
    );
    let fresh = model::revalidate_parked(store, id)
        .await
        .map_err(|_| unavailable())?;
    ensure!(fresh == review, unavailable());
    let signal = super::tui::shutdown_signal().map_err(|_| unavailable())?;
    let runtime = Runtime::start_process_dispatch(
        store.clone(),
        RuntimeConfig::default(),
        Arc::new(ApprovedNativeProcessHost),
    )
    .await
    .map_err(|_| unavailable())?;
    effect_dispatch::lifecycle(
        Kind::Process,
        store,
        &original,
        runtime,
        signal,
        Duration::from_millis(u64::from(review.parameters.timeout_ms) + 5_000),
    )
    .await?;
    // lifecycle already joined and proved the exact historical call/result pair.
    let row = store
        .parked_approval(id)
        .await
        .map_err(|_| Kind::Process.unknown())?;
    report(&row, false).await
}

async fn report(row: &demi_core::ParkedApproval, historical: bool) -> Result<()> {
    let text = row
        .result
        .as_deref()
        .ok_or_else(|| Kind::Process.unknown())?;
    ensure!(
        demi_core::process::valid_result(text),
        Kind::Process.unknown()
    );
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|_| Kind::Process.unknown())?;
    if value["data"]["command_succeeded"] != true {
        // A fully observed timeout/limit/signal/nonzero is PAIRED, not an unknown effect,
        // a rollback assertion or permission to retry. CLI uses a fixed nonzero status.
        anyhow::bail!(
            "process observed non-success termination; exact result paired; no automatic retry or follow-up"
        )
    }
    output(if historical {
        b"Process already completed; no effect repeated.\n"
    } else {
        b"Process exited zero; exact result paired; follow-up requires a separate provider start.\n"
    })
    .await
}
async fn output(message: &'static [u8]) -> Result<()> {
    match tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut out = io::stdout().lock();
        out.write_all(message)?;
        out.flush()
    })
    .await
    {
        Ok(Ok(())) => Ok(()),
        _ => anyhow::bail!(
            "process dispatch output unavailable; inspect persisted effect; never automatically retry"
        ),
    }
}
