//! Demi's extension fields, carried in ACP `_meta` under the [`KEY`] key.
//!
//! ACP reserves `_meta` for implementation extensions; other keys in the same
//! map are preserved untouched.

use crate::{
    acp::Meta,
    ids::{AgentId, RequestId, string_id},
    project::ProjectScope,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The `_meta` key that holds [`DemiMeta`].
pub const KEY: &str = "demi";

// Old journals use two strict annotation shapes. Replay still needs their
// exact opening witnesses; neither shape authorizes a send or a history read.
string_id!(
    /// ID carried by a historical discussion annotation.
    TopicId
);

/// A local journal annotation; not proof Pi consumed its command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopicLink {
    pub scope: ProjectScope,
    pub topic_id: TopicId,
    pub operation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopicScopeV2 {
    pub director_id: AgentId,
    /// The immutable project origin, never the current association.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_id: Option<AgentId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopicLinkV2 {
    pub scope: TopicScopeV2,
    pub topic_id: TopicId,
    pub operation_id: String,
}

impl From<TopicLink> for TopicLinkV2 {
    fn from(link: TopicLink) -> Self {
        Self {
            scope: TopicScopeV2 {
                director_id: link.scope.director_id,
                lead_id: Some(link.scope.lead_id),
            },
            topic_id: link.topic_id,
            operation_id: link.operation_id,
        }
    }
}

impl TopicLinkV2 {
    pub fn into_project(self) -> Option<TopicLink> {
        Some(TopicLink {
            scope: ProjectScope {
                director_id: self.scope.director_id,
                lead_id: self.scope.lead_id?,
            },
            topic_id: self.topic_id,
            operation_id: self.operation_id,
        })
    }
}

/// Who sent a user message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Human,
    Director,
    /// A Demi-managed worker agent.
    Agent,
    /// Demi itself, e.g. the resume message.
    Demi,
    /// A turn the harness started on its own (Claude background-task completion).
    Harness,
}

/// Tool categories ACP's `ToolKind` lacks; the ACP kind is `Other` for these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExtraToolKind {
    /// A harness-internal subagent (Pi `subagent`, Claude `Task`).
    Delegate,
    Todo,
    /// An MCP tool; the ACP title names the real server tool.
    Mcp,
    Question,
}

/// Display-only source of a normalized result batch, not proof its parent or
/// the owner has read it. For a direct lead result, `root_id` is the director
/// and `lead_id` the lead. For one exact nested child result, those existing
/// wire names denote the immediate parent worker and child respectively.
/// Absent unless the entire batch belongs to the verified lane.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectResultProvenance {
    pub root_id: AgentId,
    pub lead_id: AgentId,
}

/// Display-only link from a confirmed director reply to its project source.
/// `source_id` is the normalized user message ID (or the source tool call ID).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectReplyContext {
    pub project: ProjectResultProvenance,
    pub source_id: String,
}

/// Display-only evidence of a daemon coordination prompt in the director's
/// transcript. Neither the prompt nor this annotation is a read receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CoordinationNotice {
    pub director_id: AgentId,
    pub lead_id: AgentId,
    pub kind: CoordinationNoticeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CoordinationNoticeKind {
    AnsweredOnce,
    Handback,
}

/// Display-only identity of one execution. The adapter resolves exact live
/// parent IDs before assigning this token; raw IDs need not escape into
/// other rows, and repeated IDs across executions or launches cannot alias.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodemodeCall {
    pub launch: u32,
    pub execution: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum CodemodeRole {
    Parent(CodemodeCall),
    Child(CodemodeCall),
}

/// Fields ACP lacks. Every field is optional so that unknown or older
/// payloads still decode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DemiMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// Original owner draft excerpt for a witnessed attachment send. The
    /// prompt body includes local references for the recipient; this excerpt
    /// is the only part intended for automatic owner-prompt attribution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_prompt_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_result: Option<ProjectResultProvenance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_reply_to: Option<ProjectReplyContext>,
    /// Only on the exactly witnessed opening of a structured coordination prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordination_notice: Option<CoordinationNotice>,
    /// Witnessed opening of a historical topic prompt, not an authority or lane proof.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_origin: Option<TopicLink>,
    /// Witness for an immutable director origin. Project openings continue
    /// to use `topicOrigin` so historical readers see their original bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_origin_v2: Option<TopicLinkV2>,
    /// Text inputs that want a multi-line editor (Pi `editor` dialogs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multiline: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_kind: Option<ExtraToolKind>,
    /// One codemode execution or a direct tool call it started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codemode: Option<CodemodeRole>,
    /// The title may carry result metadata, so a renderer can avoid repeating it as a summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_title_has_metadata: Option<bool>,
    /// The harness auto-resolves this request after the timeout (Pi dialogs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// The offered choice that opens a separate free-text request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_answer_option: Option<String>,
    /// The request replaced by this step of a custom-answer flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues_request: Option<RequestId>,
}

impl DemiMeta {
    /// Normalize the witness without accepting mixed or misplaced origins.
    pub fn topic_link(&self) -> Option<TopicLinkV2> {
        match (&self.topic_origin, &self.topic_origin_v2) {
            (Some(link), None) => Some(link.clone().into()),
            (None, Some(link)) if link.scope.lead_id.is_none() => Some(link.clone()),
            _ => None,
        }
    }

    pub fn set_topic_link(&mut self, link: TopicLinkV2) {
        if link.scope.lead_id.is_some() {
            self.topic_origin = link.into_project();
            self.topic_origin_v2 = None;
        } else {
            self.topic_origin = None;
            self.topic_origin_v2 = Some(link);
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Reads the Demi fields from an ACP `_meta` map. A missing or malformed
    /// entry reads as empty rather than failing the whole record.
    pub fn read(meta: Option<&Meta>) -> Self {
        meta.and_then(|m| m.get(KEY))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    }

    /// Writes the Demi fields into an ACP `_meta` map, keeping other keys.
    /// Writing an empty value removes the key.
    pub fn write(&self, meta: &mut Option<Meta>) {
        if self.is_empty() {
            if let Some(m) = meta.as_mut() {
                m.remove(KEY);
                if m.is_empty() {
                    *meta = None;
                }
            }
            return;
        }
        let value = serde_json::to_value(self).expect("DemiMeta serializes");
        meta.get_or_insert_with(Meta::new)
            .insert(KEY.to_owned(), value);
    }
}
