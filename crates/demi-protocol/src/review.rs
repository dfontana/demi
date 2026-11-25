//! Durable feature-review API types (review.v1).
use crate::ids::{AgentId, FeatureId, ReviewItemId, Timestamp, WorkspaceId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub type RoundNo = u32;
pub type CommitId = String;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewSummary {
    pub feature_id: FeatureId,
    pub title: String,
    pub workspace_root: String,
    pub updated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_round: Option<ReviewRound>,
    pub pending_decisions: u32,
    pub open_blockers: u32,
    pub current_evidence: EvidenceCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_approval: Option<Approval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_session_id: Option<String>,
    /// Registry-verified managed lead identity, absent for standalone owner reviews.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<ReviewManagement>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewDetail {
    pub feature: ReviewSummary,
    pub rounds: Vec<ReviewRound>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_round: Option<ReviewRound>,
    pub decisions: Vec<ReviewItem>,
    pub blockers: Vec<ReviewItem>,
    pub evidence: Vec<Evidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Approval>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewRound {
    pub round: RoundNo,
    pub base: CommitId,
    pub tip: CommitId,
    pub summary: String,
    pub published_at: Timestamp,
    pub files_changed: u32,
    /// Immutable verification evidence recorded for a managed lead handoff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_evidence: Option<ManagedPublishEvidence>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewManagement {
    pub lead_id: AgentId,
    pub lead_name: String,
    pub workspace_id: WorkspaceId,
    pub workspace_name: String,
    pub workspace_root: String,
    pub pinned_base: CommitId,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManagedPublishEvidence {
    /// Point-in-time verification only; later descendants can still be dispatched.
    pub descendant_agents: u32,
    pub descendant_workspaces: u32,
    pub verified_at: Timestamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewLeadPublishResult {
    pub feature_id: FeatureId,
    pub managed: ReviewManagement,
    pub round: ReviewRound,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvidenceCounts {
    pub pass: u32,
    pub fail: u32,
    pub gap: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceOutcome {
    Pass,
    Fail,
    Gap,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewItem {
    pub item_id: ReviewItemId,
    pub text: String,
    pub opened_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_round: Option<RoundNo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<Resolution>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Resolution {
    pub text: String,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<RoundNo>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Evidence {
    pub item_id: ReviewItemId,
    pub round: RoundNo,
    pub tip: CommitId,
    pub label: String,
    pub outcome: EvidenceOutcome,
    pub detail: String,
    pub at: Timestamp,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalOutcome {
    Approve,
    Withdraw,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Approval {
    pub round: RoundNo,
    pub tip: CommitId,
    pub outcome: ApprovalOutcome,
    pub text: String,
    pub at: Timestamp,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewGetParams {
    pub feature_id: FeatureId,
    #[serde(default)]
    pub round: Option<RoundNo>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewCreateParams {
    pub repo_dir: String,
    pub title: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewPublishParams {
    pub feature_id: FeatureId,
    #[serde(default)]
    pub expected_round: Option<RoundNo>,
    pub base: CommitId,
    pub tip: CommitId,
    pub summary: String,
}
/// Scoped write used by the original project lead. The first round supplies a
/// title and no feature ID; later rounds use the returned exact feature ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewLeadPublishParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_id: Option<FeatureId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub expected_round: Option<RoundNo>,
    pub base: CommitId,
    pub tip: CommitId,
    pub summary: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ReviewRecord {
    DecisionOpen {
        text: String,
    },
    DecisionResolve {
        item_id: ReviewItemId,
        text: String,
    },
    BlockerOpen {
        text: String,
    },
    BlockerResolve {
        item_id: ReviewItemId,
        text: String,
    },
    Evidence {
        round: RoundNo,
        tip: CommitId,
        label: String,
        outcome: EvidenceOutcome,
        detail: String,
    },
    Approval {
        round: RoundNo,
        tip: CommitId,
        outcome: ApprovalOutcome,
        text: String,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewRecordParams {
    pub feature_id: FeatureId,
    pub entry: ReviewRecord,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewBindParams {
    pub feature_id: FeatureId,
    pub session_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tagged_record_fields_are_camel_case_and_unknown_writes_fail() {
        let item = ReviewItemId::from("item");
        let record = ReviewRecord::DecisionResolve {
            item_id: item,
            text: "done".into(),
        };
        let value = serde_json::to_value(record).unwrap();
        assert_eq!(value["kind"], "decision_resolve");
        assert_eq!(value["itemId"], "item");
        assert!(
            serde_json::from_value::<ReviewRecord>(
                serde_json::json!({"kind":"blocker_open","text":"x","extra":true})
            )
            .is_err()
        );
    }
}
