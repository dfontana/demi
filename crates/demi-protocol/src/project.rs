//! Owner attention for immediate children of a root director. None of these
//! reads or marks claim a delivery or acknowledge a parent transcript item.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::delivery::AgentResult;
use crate::ids::{AgentId, DeliveryId};

pub const CAPABILITY: &str = "project.lead-replies.v1";
pub const HISTORY_CAPABILITY: &str = "project.lead-reply-history.v1";

/// A page and a mark request are independently bounded by this limit.
pub const MAX_LEAD_REPLY_BATCH: usize = 32;

/// `project.newLeadReplies` returns the IDs of live, immediate leads with at
/// least one tracked unseen reply; an unavailable root is refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewLeadRepliesParams {
    pub root_id: AgentId,
}

/// Page the audit history independently of the bounded chat state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LeadRepliesParams {
    pub root_id: AgentId,
    pub lead_id: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<DeliveryId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LeadReply {
    /// Identity of this canonical settlement, not a transcript cursor.
    pub id: DeliveryId,
    pub result: AgentResult,
}

/// One tracked completed reply in the lead's bounded history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LeadReplyHistoryItem {
    #[serde(flatten)]
    pub reply: LeadReply,
    pub seen: bool,
}

/// `project.leadReplyHistory` returns tracked replies newest first, including
/// both seen and unseen entries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LeadReplyHistoryPage {
    pub replies: Vec<LeadReplyHistoryItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_before: Option<DeliveryId>,
}

/// `project.seeLeadReplies` atomically and idempotently marks the listed IDs
/// that still qualify for a passive read. A stale lane or an ID outside it is
/// refused without marking anything. Ineligible receipts in the lane are no-ops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SeeLeadRepliesParams {
    pub root_id: AgentId,
    pub lead_id: AgentId,
    pub ids: Vec<DeliveryId>,
}
