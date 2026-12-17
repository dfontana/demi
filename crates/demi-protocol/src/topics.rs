//! Owner Project Desk discussions and non-consuming progress checkpoints.
//!
//! Topics organize records from the same director session; they don't own a
//! writer, model context, or delivery route.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::agent::SessionRef;
use crate::daemon::Disposition;
use crate::ids::{AgentId, Cursor, DeliveryId, Timestamp, string_id};

pub const TOPICS_CAPABILITY: &str = "project.topics.v1";
pub const DIRECTOR_TOPICS_CAPABILITY: &str = "director.topics.v2";
pub const MAX_TOPICS_PER_PROJECT: usize = 128;
pub const MAX_TOPIC_TITLE_BYTES: usize = 160;
pub const MAX_AUTO_TOPIC_TITLE_COLUMNS: usize = 48;
pub const MAX_TOPIC_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_TOPIC_HISTORY: usize = 16;
pub const MAX_UPDATE_ACK_BATCH: usize = 128;

string_id!(
    /// Stable topic ULID, never reused for a new discussion.
    TopicId
);

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopicScope {
    pub director_id: AgentId,
    pub lead_id: AgentId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTopic {
    pub scope: TopicScope,
    pub id: TopicId,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopicCreateParams {
    pub scope: TopicScope,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopicHistoryParams {
    pub scope: TopicScope,
    pub topic_id: TopicId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopicSendParams {
    pub scope: TopicScope,
    /// Optional owner-draft fence, checked by the actor after prior mailbox commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_generation: Option<u32>,
    pub topic_id: TopicId,
    /// Fresh ULID for this submission. Inspect topic history on a lost reply;
    /// no ordinary send, restart or reconnect will replay this submission.
    pub operation_id: String,
    pub text: String,
}

/// A local journal annotation; not proof Pi consumed its command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TopicLink {
    pub scope: TopicScope,
    pub topic_id: TopicId,
    pub operation_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind",
    deny_unknown_fields
)]
pub enum TopicOrigin {
    Director,
    Project { lead_id: AgentId },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorTopic {
    pub director_id: AgentId,
    pub id: TopicId,
    pub title: String,
    pub origin: TopicOrigin,
    /// Mutable association for a director-origin topic only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_lead_id: Option<AgentId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectorTopicsParams {
    pub director_id: AgentId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorTopicsPage {
    pub topics: Vec<DirectorTopic>,
    /// Opaque version of the registered director session, not authority.
    pub session_guard: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectorTopicHistoryParams {
    pub director_id: AgentId,
    pub topic_id: TopicId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectorTopicStart {
    pub session_guard: String,
    pub origin: TopicOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectorTopicSendParams {
    pub director_id: AgentId,
    /// Optional owner-draft fence, checked by the actor after prior mailbox commands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_generation: Option<u32>,
    pub topic_id: TopicId,
    pub operation_id: String,
    pub text: String,
    /// A local blank topic becomes durable with its first reserved send.
    /// When supplied, even an existing topic must match the session and origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<DirectorTopicStart>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectorTopicRenameParams {
    pub director_id: AgentId,
    pub topic_id: TopicId,
    /// Exact title from the owner read that opened this edit.
    pub expected_title: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DirectorTopicLinkParams {
    pub director_id: AgentId,
    pub topic_id: TopicId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_id: Option<AgentId>,
    /// An exact precondition; omitted means there must be no current link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_lead_id: Option<AgentId>,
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
            scope: TopicScope {
                director_id: self.scope.director_id,
                lead_id: self.scope.lead_id?,
            },
            topic_id: self.topic_id,
            operation_id: self.operation_id,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum TopicSendState {
    Unconfirmed,
    Accepted { disposition: Disposition },
    Refused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TopicSource {
    pub session: SessionRef,
    pub launch: u32,
    /// Opening event position or terminal witness-record boundary (reply).
    /// The message ID identifies the normalized message within this launch.
    pub cursor: Cursor,
    pub message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TopicReply {
    pub source: TopicSource,
    pub settlement_id: DeliveryId,
    pub turn: u32,
    /// The exact terminal assistant text; never synthesized from a preview.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TopicExchange {
    pub operation_id: String,
    /// Exact original owner text, without Demi's addressing prefix.
    pub text: String,
    pub submitted_at: Timestamp,
    pub state: TopicSendState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening: Option<TopicSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<TopicReply>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TopicHistoryPage {
    /// Newest submissions first, including unconfirmed writes.
    pub exchanges: Vec<TopicExchange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_before: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectUpdatesParams {
    pub director_id: AgentId,
}

/// One latest successful lead settlement for a project newer than its cutoff.
/// This is only an index into canonical lead reply history, not a mail claim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUpdate {
    pub scope: TopicScope,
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
    /// Exact previously displayed cutoffs. The reply returns each resulting
    /// cutoff (possibly beyond the input if another client already advanced it).
    pub observed: Vec<ObservedUpdate>,
}
