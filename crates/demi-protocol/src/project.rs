//! Owner attention for immediate children of a root director. None of these
//! reads or marks claim a delivery or acknowledge a parent transcript item.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::delivery::AgentResult;
use crate::ids::{AgentId, DeliveryId, Timestamp};

pub const CAPABILITY: &str = "project.lead-replies.v1";
pub const HISTORY_CAPABILITY: &str = "project.lead-reply-history.v1";
pub const REPORTS_CAPABILITY: &str = "project.reports.v1";

/// Maximum UTF-8 byte length of a New project opening.
pub const MAX_PROJECT_TEXT_BYTES: usize = 64 * 1024;

/// An exact direct-lead lane for report reads and checkpoints.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectScope {
    pub director_id: AgentId,
    pub lead_id: AgentId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectUpdatesParams {
    pub director_id: AgentId,
}

/// One latest verified completed lead report for a project newer than its cutoff.
/// This is only an index into canonical lead reply history, not a mail claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUpdate {
    pub scope: ProjectScope,
    pub latest: DeliveryId,
    pub turn: u32,
    pub settled_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<DeliveryId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObservedUpdate {
    pub lead_id: AgentId,
    pub delivery_id: DeliveryId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AckUpdatesParams {
    pub director_id: AgentId,
    /// Exactly one displayed report. The acknowledgment reply returns the
    /// resulting cutoff, possibly newer if another client already advanced it.
    pub observed: Vec<ObservedUpdate>,
}

/// Exact settlement and current coordination reviewed in the owner's Inbox.
/// A change of handler invalidates a pending gesture, not the underlying report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HandoffTarget {
    pub authority: crate::authority::ProjectAuthority,
    pub delivery_id: DeliveryId,
    pub turn: u32,
}

/// A settled lead report, never an open harness interaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BlockedHandoff {
    pub target: HandoffTarget,
    pub body: String,
    pub truncated: bool,
    /// The original result was withheld from the director. Returning the
    /// branch to delegated handling does not change that audience.
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HandoffReplyParams {
    pub target: HandoffTarget,
    pub text: String,
}

/// The requesting headless bridge can only inspect its own current launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReportCheckParams {
    pub launch: u32,
}

/// Advisory pre-settlement check. Not a completion receipt or permission to
/// resume work. The writer rechecks the branch when it records the result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReportCheck {
    pub authority: crate::authority::ProjectAuthority,
    pub eligible: bool,
}

pub const LIGHTWEIGHT_PROJECTS_CAPABILITY: &str = "project.lightweight.v1";
pub const PROJECT_LAUNCH_OPTIONS_CAPABILITY: &str = "project.launch-options.v1";
pub const PROJECT_REPOSITORY_CAPABILITY: &str = "project.repository.v1";
pub const PROJECT_MCP_CAPABILITY: &str = "project.mcp.v1";

/// Given the first token *after* a leading slash, distinguish a literal
/// project path (`/tmp/fixture`) from a command, including `/skill:...`.
pub fn project_path_token(name: &str) -> bool {
    name.contains('/') && !name.starts_with("skill:")
}

/// A literal provider and model ID, not a Pi pattern or a CLI flag. Model
/// IDs may themselves contain slashes (for example on hosted routers).
/// This checks syntax only: only the actual writer can confirm selection.
pub fn valid_project_model(value: &str) -> bool {
    fn component(s: &str, extra: &[u8]) -> bool {
        s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
    }
    value.len() <= 256
        && value.split_once('/').is_some_and(|(provider, id)| {
            component(provider, b"-_.") && id.split('/').all(|part| component(part, b"-_.:@+"))
        })
}

/// Create a direct lead under the exact selected director. Opening a draft
/// does not create a lead. Only its explicit first submission reaches here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectCreateParams {
    pub director_id: AgentId,
    /// Fresh client-generated ULID. Never reuse it for a different intent.
    pub operation_id: String,
    pub text: String,
    /// Never paths. Only the resulting owner-held lead can receive these files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<crate::attachment::ProjectAttachments>,
    /// Explicit provider/id for the new writer only. Requires the
    /// launch-options capability. Absent keeps the daemon's normal default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Explicit launch thinking level. Absent keeps the normal default; the
    /// harness can clamp even an explicitly requested level to its model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// Absolute JJ checkout to bind as the new project's implementation
    /// source. This does not change the lead's cwd or provision a worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// An explicit first-run choice (including empty). Omission keeps ordinary
    /// defaults and does not opt this project into repository MCP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<ProjectMcpSelection>,
}

/// Offline inventory for an exact draft; the daemon verifies any checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectMcpCatalogParams {
    pub director_id: AgentId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

/// A server and its source identity, never the command or credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectMcpEntry {
    pub name: String,
    pub transport: crate::mcp::McpTransport,
    /// Absolute filename of the winning definition.
    pub source: String,
    /// Opaque checkout/store identity, only for repository entries. This
    /// witness does not change when the checkout's revision advances.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
    /// Lowercase SHA-256 of that file's original bytes.
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMcpCatalog {
    pub servers: Vec<ProjectMcpEntry>,
    pub global_sha256: Option<String>,
    /// Launch policy, not the director's current live servers.
    pub default: crate::agent::McpSel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectMcpSelection {
    /// Unique, ascending by name. Empty means explicitly off.
    pub servers: Vec<ProjectMcpEntry>,
    /// Bind the global inventory even for repository-only or empty choices.
    pub global_sha256: Option<String>,
}

/// Inspect local defaults for the exact draft recipient without opening a writer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectLaunchOptionsParams {
    pub director_id: AgentId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectLaunchOptions {
    /// What the daemon would pass absent an override at the time of this read.
    /// Missing means no daemon selection, not an inferred harness default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_thinking: Option<String>,
    /// Previously recorded or configured exact IDs, not an availability list.
    pub observed_models: Vec<String>,
    /// Launch syntax supported by the adapter, not this model's live scope.
    pub thinking_levels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectCreateStatusParams {
    pub director_id: AgentId,
    pub operation_id: String,
}

/// Durable creation evidence, not a launch or prompt-delivery receipt. The
/// lead might have since been renamed, reparented, handed back or removed.
/// A missing status lookup is not evidence that a concurrent call refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectCreated {
    pub director_id: AgentId,
    pub lead_id: AgentId,
    pub operation_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectRenameParams {
    pub director_id: AgentId,
    pub lead_id: AgentId,
    pub expected_name_revision: u64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRenamed {
    pub director_id: AgentId,
    pub lead_id: AgentId,
    pub name: String,
    pub name_revision: u64,
}

/// Take only the exact recoverable dormant batch advertised on this owner row.
/// Never clears a live harness queue or starts a launch. The same identity
/// reads its historical receipt without mutating anything. Missing status
/// does not prove recovery was refused or that a retry would be safe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectRecoverHeldParams {
    pub id: AgentId,
    pub authority: crate::authority::AuthorityFence,
    pub expected_held_recovery: String,
}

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

#[cfg(test)]
mod launch_options_tests {
    use super::*;
    use serde_json::{from_value, json, to_value};

    #[test]
    fn legacy_create_shape_is_unchanged_and_overrides_are_explicit() {
        let mut wire = json!({"directorId":"root", "operationId":"op", "text":"  exact\n"});
        let legacy: ProjectCreateParams = from_value(wire.clone()).unwrap();
        assert_eq!(
            (legacy.model.as_ref(), legacy.thinking.as_ref()),
            (None, None)
        );
        assert_eq!(legacy.repository, None);
        assert_eq!(to_value(legacy).unwrap(), wire);
        wire["model"] = json!("router/family/version:variant");
        wire["thinking"] = json!("off");
        wire["repository"] = json!("/my source");
        let explicit: ProjectCreateParams = from_value(wire.clone()).unwrap();
        assert_eq!(to_value(explicit).unwrap(), wire);
        wire["workspace"] = json!({"kind":"shared"});
        assert!(from_value::<ProjectCreateParams>(wire).is_err());
    }

    #[test]
    fn only_literal_model_ids_are_candidates() {
        for allowed in [
            "provider/model",
            "router/provider/family-v1:variant",
            "p/family@20250101",
        ] {
            assert!(valid_project_model(allowed), "{allowed:?}");
        }
        for invalid in [
            "",
            "bare",
            "/model",
            "provider/",
            "router/a//b",
            "--provider/model",
            "router/-model",
            "provider/model *",
            "provider/family*",
            "provider/model\n--tool",
            "provider/family\u{202e}",
        ] {
            assert!(!valid_project_model(invalid), "{invalid:?}");
        }
        assert!(!valid_project_model(&format!(
            "provider/{}",
            "a".repeat(256)
        )));
    }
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
