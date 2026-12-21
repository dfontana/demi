//! Versioned coordination of a verified lead branch, independent of navigation and the writer lease.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::{AgentId, RequestId};

pub const AUTHORITY_CAPABILITY: &str = "project.authority.v1";
pub const QUIET_TAKE_CAPABILITY: &str = "project.takeQuiet.v1";
pub const QUIET_HANDBACK_CAPABILITY: &str = "project.handbackQuiet.v1";
pub const LIVE_HANDOFF_CAPABILITY: &str = "project.liveHandoff.v1";
pub const MAX_RETURN_NOTE_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectHandler {
    Director,
    Owner,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectAuthority {
    pub lead_id: AgentId,
    pub director_id: AgentId,
    pub revision: u64,
    pub handler: ProjectHandler,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthorityFence {
    pub lead_id: AgentId,
    pub revision: u64,
}

/// Existing Send and Respond wire params with an optional owner review fence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuthorityParams<T> {
    #[serde(flatten)]
    pub target: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<AuthorityFence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectAuthorityParams {
    pub lead_id: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAuthorityResult {
    /// Current registered authority, independent of the historical receipt.
    pub authority: Option<ProjectAuthority>,
    /// The exact requested receipt, or the latest applied receipt when no
    /// operation ID was supplied. Absence is not proof of no effect.
    pub receipt: Option<TransferReceipt>,
    pub pending_requests: Vec<RequestId>,
    pub confirmed_outcome: Option<ConfirmedOutcome>,
    /// Exactly the unattempted notices for which the owner may review archive-and-take.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_notice_ids: Vec<String>,
    /// Members still finishing earlier private work under a delegated handler.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected_members: Vec<AgentId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TakeParams {
    pub lead_id: AgentId,
    pub director_id: AgentId,
    pub expected_revision: u64,
    /// Fresh client-generated ULID; never reuse for a different intent.
    pub operation_id: String,
    /// A reviewed takeover must still refer to this exact open question.
    /// For quiet Take, absence requires no open or answering request in the branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_open_request_id: Option<RequestId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TakeArchiveParams {
    pub take: TakeParams,
    /// Sorted operation IDs from the same authority read; never a wildcard.
    pub expected_notice_ids: Vec<String>,
    /// The complete painted pending set, sorted by exact request ID.
    pub expected_request_ids: Vec<RequestId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HandbackParams {
    pub lead_id: AgentId,
    pub director_id: AgentId,
    pub expected_revision: u64,
    pub operation_id: String,
    /// The exact visible baseline, including absence. No silent substitution.
    pub expected_outcome_id: Option<RequestId>,
    pub note: String,
}

/// Return coordination only, without an instruction or any decision disclosure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HandbackQuietParams {
    pub lead_id: AgentId,
    pub director_id: AgentId,
    pub expected_revision: u64,
    /// Fresh client-generated ULID; never reuse for a different intent.
    pub operation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedOutcome {
    pub request_id: RequestId,
    pub agent_id: AgentId,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TransferDisposition {
    Applied,
    Refused { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReturnNoteStatus {
    Queued,
    Acknowledged,
    /// The owner explicitly retired an unattempted notice with a Take.
    Archived,
    /// Admission was attempted, but acceptance is not proved. No automatic retry.
    Unconfirmed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TransferReceipt {
    pub operation_id: String,
    /// Authority observed when this operation settled (not necessarily current).
    pub authority: ProjectAuthority,
    pub disposition: TransferDisposition,
    pub note_status: Option<ReturnNoteStatus>,
}
