//! Owner review receipts and explicit UDS publication requests.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::AgentId;

pub const ARTIFACT_REVISION_CAPABILITY: &str = "artifacts.revision.v1";
pub const ARTIFACT_UNPUBLISH_CAPABILITY: &str = "artifacts.unpublish.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactStatus {
    Off,
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactReceipt {
    pub creator: AgentId,
    pub key: String,
    pub title: String,
    pub entry: String,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Present only in ready catalog reads by the owner TUI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication: Option<ArtifactPublication>,
}

/// Not a review link or authorization: identifies one committed edition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactPublication {
    pub instance: String,
    pub edition: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactPublishParams {
    pub key: String,
    pub title: String,
    pub entry: String,
    pub files: Vec<String>,
    /// Private bridge invocation correlation, never proof by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactPublishResult {
    pub receipt: ArtifactReceipt,
    pub created: bool,
    /// True only for a retry of the exact current publication.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<AgentId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactListResult {
    pub status: ArtifactStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_url: Option<String>,
    pub receipts: Vec<ArtifactReceipt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRemoveParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<AgentId>,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactRemoveResult {
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactUnpublishParams {
    pub creator: AgentId,
    pub key: String,
    pub publication: ArtifactPublication,
    pub scope: AgentId,
    pub scope_kind: ArtifactUnpublishScope,
    /// Creator through the registered parentless root, inclusive.
    pub lineage: Vec<AgentId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactUnpublishScope {
    General,
    Subtree,
}

/// A direct owner request is pinned exactly like Unpublish; the request
/// text is never sufficient to identify a publication or grant a revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtifactRevisionParams {
    pub target: ArtifactUnpublishParams,
    pub request: String,
    /// Pin the writer conversation and the owner-visible project audience.
    pub conversation_generation: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<crate::authority::AuthorityFence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactRevisionResult {
    Accepted,
    Held,
    Unconfirmed,
    Stale,
    Unavailable,
}

/// A successful reply confirms removal or explicitly establishes no effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactUnpublishResult {
    Removed,
    Stale,
    ScopeChanged,
    Unavailable,
}
