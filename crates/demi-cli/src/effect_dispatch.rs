//! Private, closed Write/Process owner orchestration. Every post-creation path joins.
use std::{future::Future, time::Duration};

use anyhow::Result;
use demi_core::{
    ApprovalDecision, EffectClass, EffectKind, InvocationState, ParkedApproval, ProviderResponse,
    Runtime, Store, ToolResult,
};
use tokio::time::{Instant, interval, sleep_until};

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Write,
    Process,
}
impl Kind {
    pub(super) fn unknown(self) -> anyhow::Error {
        anyhow::anyhow!(match self {
            Self::Write =>
                "file-edit outcome unknown; inspect persisted effect; never automatically retry",
            Self::Process =>
                "process outcome unknown; inspect persisted effect; never automatically retry",
        })
    }
    fn capacity(self) -> anyhow::Error {
        anyhow::anyhow!(match self {
            Self::Write =>
                "file-edit dispatch not admitted; no automatic replay; submit explicitly only after inspecting capacity",
            Self::Process =>
                "process dispatch not admitted; no automatic replay; submit explicitly only after inspecting capacity",
        })
    }
}

pub(super) async fn lifecycle(
    kind: Kind,
    store: &Store,
    original: &ParkedApproval,
    runtime: Runtime,
    signal: impl Future,
    deadline_duration: Duration,
) -> Result<()> {
    let request = &original.approval.request;
    tokio::pin!(signal);
    let admission = tokio::select! {
        biased;
        _ = &mut signal => Err(kind.unknown()),
        result = async {
            match kind {
                Kind::Write => runtime.dispatch_approved_write(request.clone()).await,
                Kind::Process => runtime.dispatch_approved_process(request.clone()).await,
            }
        } => result.map_err(|_| kind.unknown()),
    };
    if matches!(admission, Ok(true)) {
        let mut poll = interval(Duration::from_millis(25));
        let deadline = sleep_until(Instant::now() + deadline_duration);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                biased;
                _ = &mut signal => break,
                _ = &mut deadline => break,
                _ = poll.tick() => {
                    match store.parked_approval(&request.invocation_id).await {
                        Ok(row) if matches!(row.approval.invocation_state,
                            InvocationState::Intent | InvocationState::Started) => {},
                        _ => break,
                    }
                }
            }
        }
    }
    // No '?' before joined shutdown, including a failed admission or Store poll.
    // Join has no forced timeout: cleanup can block on uninterruptible work.
    let shutdown = runtime.shutdown().await;
    let row = store
        .parked_approval(&request.invocation_id)
        .await
        .map_err(|_| kind.unknown())?;
    shutdown.map_err(|_| kind.unknown())?;
    if paired(kind, store, original, &row).await? {
        return Ok(());
    }
    if matches!(admission, Ok(false)) && &row == original {
        return Err(kind.capacity());
    }
    Err(kind.unknown())
}

/// Read only durable historical mapping. Never reopen an obsolete executable/root.
pub(super) async fn process_response(
    store: &Store,
    row: &ParkedApproval,
) -> Result<ProviderResponse> {
    let kind = Kind::Process;
    let review =
        demi_workspace::process::inspect(&row.approval.request).map_err(|_| kind.unknown())?;
    let mut after = 0;
    let provider = loop {
        let page = store
            .invocations(&row.approval.agent_id, after, 100)
            .await
            .map_err(|_| kind.unknown())?;
        let last = page.last().map(|v| v.sequence);
        if let Some(provider) = page
            .into_iter()
            .find(|v| v.intent.id == row.provider_invocation_id)
        {
            break provider;
        }
        after = last.ok_or_else(|| kind.unknown())?;
        anyhow::ensure!(after < row.approval.sequence, kind.unknown());
    };
    anyhow::ensure!(
        provider.sequence < row.approval.sequence
            && provider.intent.agent_id == row.approval.agent_id
            && provider.intent.run_id == row.approval.run_id
            && provider.intent.class == EffectClass::ProviderBillable
            && provider.state == InvocationState::Succeeded,
        kind.unknown()
    );
    let response = provider
        .provider_turn
        .and_then(|v| v.response)
        .ok_or_else(|| kind.unknown())?;
    anyhow::ensure!(
        response.tool_calls.len() == 1
            && serde_json::to_vec(&response)
                .map_err(|_| kind.unknown())?
                .len()
                <= 4096,
        kind.unknown()
    );
    let call = &response.tool_calls[0];
    let args = demi_core::process::ProcessArguments::parse(&call.arguments_json)
        .map_err(|_| kind.unknown())?;
    anyhow::ensure!(
        call.id == row.call_id
            && call.name == demi_workspace::process::OPERATION
            && args.executable == row.approval.request.target
            && args.argv == review.parameters.argv
            && args.timeout_ms == review.parameters.timeout_ms,
        kind.unknown()
    );
    Ok(response)
}

pub(super) async fn paired(
    kind: Kind,
    store: &Store,
    original: &ParkedApproval,
    row: &ParkedApproval,
) -> Result<bool> {
    if row.approval.request != original.approval.request
        || row.provider_invocation_id != original.provider_invocation_id
        || row.call_id != original.call_id
        || row.approval.agent_id != original.approval.agent_id
        || row.approval.run_id != original.approval.run_id
        || row.approval.grant_epoch != original.approval.grant_epoch
        || row.approval.decision != Some(ApprovalDecision::Approved)
        || row.approval.invocation_state != InvocationState::Succeeded
    {
        return Ok(false);
    }
    let Some(text) = row.result.as_deref() else {
        return Ok(false);
    };
    let response = match kind {
        Kind::Write => {
            if row.approval.request.kind != EffectKind::Write || text != r#"{"ok":true}"# {
                return Ok(false);
            }
            None
        }
        Kind::Process => {
            if row.approval.request.kind != EffectKind::Process
                || !demi_core::process::valid_result(text)
            {
                return Ok(false);
            }
            Some(process_response(store, row).await?)
        }
    };
    let snapshot = store
        .snapshot(&row.approval.agent_id)
        .await
        .map_err(|_| kind.unknown())?;
    Ok(snapshot.messages.windows(2).any(|pair| {
        if pair[0].role != "assistant_calls" || pair[1].role != "tool_result" {
            return false;
        }
        let Ok(call) = serde_json::from_str::<ProviderResponse>(&pair[0].content) else {
            return false;
        };
        let Ok(result) = serde_json::from_str::<ToolResult>(&pair[1].content) else {
            return false;
        };
        call.tool_calls.len() == 1
            && call.tool_calls[0].id == row.call_id
            && call.tool_calls[0].name == row.approval.request.operation
            && response.as_ref().is_none_or(|original| original == &call)
            && result.call_id == row.call_id
            && result.text == text
    }))
}
