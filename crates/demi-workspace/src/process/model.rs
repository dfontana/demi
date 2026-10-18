//! Genuine provider proposal mapping. IDs, scope, policy and consent are host-owned.
use super::{OPERATION, ProcessPolicyV1, ProcessReview, denied, inspect, preflight};
use anyhow::{Result, ensure};
use demi_core::process::ProcessArguments;
use demi_core::{
    ApprovalProposal, ApprovalProposalAdvertisement, ApprovalProposalHost, ApprovalRequest,
    EffectClass, EffectKind, InvocationState, ProviderResponse, Store, ToolDefinition,
};

pub struct NativeProcessProposalHost {
    scope: String,
    policy: ProcessPolicyV1,
    advertised: bool,
}
impl NativeProcessProposalHost {
    pub fn new(scope: impl Into<String>, policy: ProcessPolicyV1) -> Result<Self> {
        let scope = scope.into();
        ensure!(super::field(&scope), "native process unavailable or denied");
        policy.validate()?;
        Ok(Self {
            scope,
            policy,
            advertised: false,
        })
    }
    pub fn with_advertisement(mut self) -> Self {
        self.advertised = true;
        self
    }
}
#[async_trait::async_trait]
impl ApprovalProposalHost for NativeProcessProposalHost {
    fn kind(&self) -> EffectKind {
        EffectKind::Process
    }
    fn operation(&self) -> &str {
        OPERATION
    }
    fn advertisement(&self) -> Option<ApprovalProposalAdvertisement> {
        self.advertised.then(|| ApprovalProposalAdvertisement {
            kind: EffectKind::Process,
            scope: self.scope.clone(),
            definition: definition(),
        })
    }
    async fn preflight(&self, store: &Store, token: &ApprovalProposal) -> Result<ApprovalRequest> {
        async {
            ensure!(
                token.kind() == EffectKind::Process
                    && token.scope() == self.scope
                    && store.approval_proposal_live(token).await?,
                "process proposal fenced"
            );
            let args = parse(token.response())?;
            preflight(store, &self.scope, token.approval_id(), &args, &self.policy).await
        }
        .await
        .map_err(|_: anyhow::Error| denied())
    }
}
fn definition() -> ToolDefinition {
    ToolDefinition {
        name: OPERATION.into(),
        description: "Request separate exact owner approval for one noninteractive, UNSANDBOXED same-user process. Does not execute. Filesystem outside cwd, child processes, unrestricted network and provider-visible output require separate owner consent.".into(),
        parameters_json: serde_json::json!({
            "type":"object", "properties": {
                "executable":{"type":"string","maxLength":128},
                "argv":{"type":"array","maxItems":32,"items":{"type":"string","maxLength":512}},
                "timeout_ms":{"type":"integer","minimum":1,"maximum":300000,"description":"Recommended 120000 ms; required, no default"}
            }, "required":["executable","argv","timeout_ms"],"additionalProperties":false
        }).to_string(),
    }
}
fn parse(response: &ProviderResponse) -> Result<ProcessArguments> {
    ensure!(
        response.tool_calls.len() == 1
            && response.tool_calls[0].name == OPERATION
            && serde_json::to_vec(response).map_err(|_| denied())?.len() <= 4096,
        "native process unavailable or denied"
    );
    ProcessArguments::parse(&response.tool_calls[0].arguments_json).map_err(|_| denied())
}

/// Persisted-original mapping plus fresh policy/root/executable observation. This
/// remains observation after a fence, never approval or execution authority.
pub async fn revalidate_parked(store: &Store, approval_id: &str) -> Result<ProcessReview> {
    async {
        let parked = store.parked_approval(approval_id).await?;
        let request = &parked.approval.request;
        let review = inspect(request)?;
        let mut after = 0;
        let provider = loop {
            let page = store
                .invocations(&parked.approval.agent_id, after, 100)
                .await?;
            let last = page.last().map(|v| v.sequence);
            if let Some(provider) = page
                .into_iter()
                .find(|v| v.intent.id == parked.provider_invocation_id)
            {
                break provider;
            }
            after = last.ok_or_else(denied)?;
            ensure!(after < parked.approval.sequence, "missing process provider");
        };
        ensure!(
            provider.sequence < parked.approval.sequence
                && provider.intent.agent_id == parked.approval.agent_id
                && provider.intent.run_id == parked.approval.run_id
                && provider.intent.class == EffectClass::ProviderBillable
                && provider.state == InvocationState::Succeeded,
            "process provider mismatch"
        );
        let response = provider
            .provider_turn
            .and_then(|v| v.response)
            .ok_or_else(denied)?;
        let args = parse(&response)?;
        ensure!(
            response.tool_calls[0].id == parked.call_id
                && request.target == args.executable
                && review.parameters.argv == args.argv
                && review.parameters.timeout_ms == args.timeout_ms,
            "process mapping mismatch"
        );
        let fresh = preflight(
            store,
            &request.scope,
            &request.invocation_id,
            &args,
            &review.parameters.policy,
        )
        .await?;
        ensure!(&fresh == request, "process state changed");
        Ok(review)
    }
    .await
    .map_err(|_: anyhow::Error| denied())
}
