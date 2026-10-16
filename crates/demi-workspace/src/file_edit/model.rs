//! Inert trusted-host adapter for one provider `replace_existing_file` proposal.
//! Scope and approval ID come ONLY from the host. Do not expose owner review bytes
//! or Store owner methods to a provider, guest, or unauthenticated client.
use super::{
    FileEditReview, FileReplacement, MAX_EDIT_BYTES, OPERATION, inspect, preflight, revalidate,
};
use anyhow::{Context, Result, ensure};
use demi_core::{
    ApprovalRequest, EffectClass, InvocationState, ParkedApproval, ProposedToolCall,
    ProviderResponse, RunAuthority, Store, ToolDefinition, WriteProposal,
    WriteProposalAdvertisement, WriteProposalHost,
};
use serde::Deserialize;

const MAX_ARGUMENT_BYTES: usize = 2048; // The core's parked argument limit.

/// Explicit single-registered-scope, observation-only runtime adapter. Offers are
/// opt-in; it makes no decisions and never executes/finalizes a write. The runtime
/// retains its task until the existing preflight's blocking worker has joined.
pub struct FileWriteProposalHost {
    scope: String,
    advertised: bool,
}
impl FileWriteProposalHost {
    pub fn new(scope: impl Into<String>) -> Result<Self> {
        let scope = scope.into();
        ensure!(
            !scope.trim().is_empty() && scope.len() <= 128 && !scope.chars().any(char::is_control),
            "invalid proposal scope"
        );
        Ok(Self {
            scope,
            advertised: false,
        })
    }

    /// Opt in to one approval-request definition. The runtime filters this offer
    /// against each agent's exact current Write scope; it is not execution consent.
    pub fn with_advertisement(mut self) -> Self {
        self.advertised = true;
        self
    }
}
#[async_trait::async_trait]
impl WriteProposalHost for FileWriteProposalHost {
    fn operation(&self) -> &str {
        OPERATION
    }

    fn advertisement(&self) -> Option<WriteProposalAdvertisement> {
        self.advertised.then(|| WriteProposalAdvertisement {
            scope: self.scope.clone(),
            definition: definition(),
        })
    }

    async fn preflight(&self, store: &Store, proposal: &WriteProposal) -> Result<ApprovalRequest> {
        // Reject mismatched/foreign/fenced tokens before registration lookup or
        // filesystem observation. Neither CWD nor model JSON chooses a scope.
        ensure!(proposal.scope() == self.scope, "proposal scope mismatch");
        ensure!(
            store.write_proposal_live(proposal).await?,
            "write proposal fenced"
        );
        preflight_proposal(
            store,
            &self.scope,
            proposal.approval_id(),
            proposal.response(),
        )
        .await
        .map_err(|_| anyhow::anyhow!("file proposal preflight failed"))
    }
}

// Keep the fixed model offer beside its strict parser: no scope, IDs, before
// state, diff, or registration metadata is model-controlled or projected.
fn definition() -> ToolDefinition {
    ToolDefinition {
        name: OPERATION.into(),
        description: "Request owner approval to replace one existing nonempty UTF-8 file. This only proposes a change; it does not execute it. Replacement is limited to 512 UTF-8 bytes.".into(),
        parameters_json: serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "maxLength": 128},
                "replacement": {"type": "string", "minLength": 1, "maxLength": MAX_EDIT_BYTES}
            },
            "required": ["path", "replacement"],
            "additionalProperties": false
        }).to_string(),
    }
}

/// The complete model-controlled schema. serde rejects duplicate keys (including
/// escaped spellings), unknown keys, wrong types and trailing JSON. `parse` also
/// requires object syntax: serde struct derives otherwise accept positional arrays.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    path: String,
    replacement: String,
}

fn parse(response: &ProviderResponse) -> Result<Arguments> {
    ensure!(
        response.tool_calls.len() == 1,
        "expected one file replacement"
    );
    let ProposedToolCall {
        name,
        arguments_json,
        ..
    } = &response.tool_calls[0];
    ensure!(name == OPERATION, "unsupported file replacement operation");
    ensure!(
        arguments_json.len() <= MAX_ARGUMENT_BYTES,
        "file replacement arguments too large"
    );
    ensure!(
        arguments_json.trim_start().starts_with('{'),
        "invalid file replacement arguments"
    );
    let args: Arguments = serde_json::from_str(arguments_json)
        .map_err(|_| anyhow::anyhow!("invalid file replacement arguments"))?;
    ensure!(
        !args.replacement.is_empty() && args.replacement.len() <= MAX_EDIT_BYTES,
        "invalid replacement size"
    );
    Ok(args)
}

/// Observe one provider proposal under a host-selected registered scope. The
/// model controls ONLY the two JSON strings `path` and `replacement`; it cannot
/// supply the independent approval ID, scope, before bytes, diff or file identity.
/// This does not inspect the current Write grant or authorize/persist anything.
pub async fn preflight_proposal(
    store: &Store,
    scope: &str,
    approval_id: &str,
    response: &ProviderResponse,
) -> Result<ApprovalRequest> {
    let args = parse(response)?;
    preflight(
        store,
        scope,
        FileReplacement {
            invocation_id: approval_id.into(),
            path: args.path,
            replacement: args.replacement.into_bytes(),
        },
    )
    .await
}

/// Persist the exact typed preflight alongside the original provider response
/// through the core's run/grant/call-correlation gate. The caller must already
/// have a started billable provider invocation for this same RunAuthority. On
/// failure the core parks nothing; no approval decision, dispatch, filesystem
/// mutation or result occurs (preflight does read the target).
/// This library method is not connected to Runtime or any model-facing tool offer.
pub async fn park_proposal(
    store: &Store,
    authority: &RunAuthority,
    provider_invocation_id: &str,
    response: ProviderResponse,
    scope: &str,
    approval_id: &str,
) -> Result<ParkedApproval> {
    let request = preflight_proposal(store, scope, approval_id, &response).await?;
    store
        .park_approval_proposal(authority, provider_invocation_id, response, request)
        .await
}

/// Read back the *persisted* original provider response and owner request, check
/// their immutable semantic mapping, then freshly re-open the registered root,
/// active path policy and exact before-state through `file_edit::revalidate`.
/// Takes only an approval ID: callers cannot silently pair an unrelated response
/// with an unrelated owner request. This is owner-only observation, NOT approval,
/// a live grant/run check, dispatch authority, or protection from later file edits.
/// Before executing any effect the host must separately use core authorization
/// and commit-time writer checks. Revalidation remains usable for owner inspection
/// after cancellation or grant revocation; it does not rehabilitate either fence.
pub async fn revalidate_parked(store: &Store, approval_id: &str) -> Result<FileEditReview> {
    let parked = store.parked_approval(approval_id).await?;
    let request = &parked.approval.request;
    let mut after = 0;
    // The public Store API exposes bounded invocation pages, not a single-ID
    // provider lookup. The provider invocation precedes this approval's sequence.
    let provider = loop {
        let page = store
            .invocations(&parked.approval.agent_id, after, 100)
            .await?;
        let last = page.last().map(|entry| entry.sequence);
        if let Some(entry) = page
            .into_iter()
            .find(|entry| entry.intent.id == parked.provider_invocation_id)
        {
            break entry;
        }
        after = last.context("original provider invocation missing")?;
        ensure!(
            after < parked.approval.sequence,
            "original provider invocation missing"
        );
    };
    ensure!(
        provider.sequence < parked.approval.sequence
            && provider.intent.agent_id == parked.approval.agent_id
            && provider.intent.run_id == parked.approval.run_id
            && provider.intent.class == EffectClass::ProviderBillable
            && provider.state == InvocationState::Succeeded,
        "parked provider invocation changed"
    );
    let response = provider
        .provider_turn
        .and_then(|turn| turn.response)
        .context("original provider response missing")?;
    let args = parse(&response)?;
    ensure!(
        response.tool_calls[0].id == parked.call_id
            && request.operation == OPERATION
            && request.target == args.path,
        "parked proposal correlation changed"
    );
    let review = inspect(request)?;
    ensure!(
        review.replacement == args.replacement.as_bytes(),
        "parked proposal parameters changed"
    );
    // This also compares the persisted approval row, descriptor, full typed
    // metadata, diff and fresh pinned snapshot; not just the model's two strings.
    revalidate(store, request).await
}
