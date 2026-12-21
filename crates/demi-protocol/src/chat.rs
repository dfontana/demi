//! Owner-only Quiet Chat presentation and read state.
//!
//! These receipts are independent of the delivery/claim pipeline. `read` and
//! `unread` distinguish an explicit choice from a block that has never been
//! touched; missing keys in both lists have no persisted presentation choice.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::{AgentId, DeliveryId};
use crate::project::LeadReplyHistoryItem;
use crate::topics::{TopicLink, TopicLinkV2};

/// Advertised by owner CLI/TUI connections that support durable Quiet Chat.
pub const CAPABILITY: &str = "chat.quiet.v1";

/// Maximum exact transcript keys sent in one state request.
pub const MAX_CHAT_KEYS: usize = 64;
/// Maximum UTF-8 byte length of one transcript key ID.
pub const MAX_CHAT_KEY_ID_BYTES: usize = 512;
/// Number of newest lead replies retained as a fallback when transcript
/// indexing cannot match an assistant source ID.
pub const MAX_CHAT_RECENT_LEAD_REPLIES: usize = 32;

/// The kind is part of a durable block key: identical IDs from different
/// transcript domains are never aliases.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ChatBlockKind {
    Assistant,
    User,
    ChildTool,
    Settlement,
}

/// Stable typed identity of one Quiet Chat message or collapsible block.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatBlockKey {
    pub kind: ChatBlockKind,
    pub id: String,
}

/// Exact-key state request for one selected agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatStateParams {
    pub id: AgentId,
    #[serde(default)]
    pub keys: Vec<ChatBlockKey>,
}

/// Exact desired preference update. `false` restores Quiet; it is also the
/// default for an agent with no stored preference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetChatPresentationParams {
    pub id: AgentId,
    pub all_activity: bool,
}

/// Exact desired block state and the expected current lead receipt. The write
/// is refused if the receipt differs, including a link added since the read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetChatBlockSeenParams {
    pub id: AgentId,
    pub key: ChatBlockKey,
    pub seen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_receipt: Option<DeliveryId>,
}

/// Durable owner-only Quiet Chat state, with one answer per deduped requested key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatState {
    pub all_activity: bool,
    pub blocks: Vec<ChatBlockState>,
    /// Authoritative topic witnesses for requested transcript keys only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topic_links: Vec<ChatTopicLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<ChatLeadState>,
}

/// One verified topic opening or paired settled reply in the director's chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatTopicLink {
    pub key: ChatBlockKey,
    pub link: TopicLink,
    pub title: String,
}

/// Owner state with authoritative topic links for both immutable origins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatStateV2 {
    pub all_activity: bool,
    pub blocks: Vec<ChatBlockState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topic_links: Vec<ChatTopicLinkV2>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<ChatLeadState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatTopicLinkV2 {
    pub key: ChatBlockKey,
    pub link: TopicLinkV2,
    pub title: String,
}

impl From<ChatTopicLink> for ChatTopicLinkV2 {
    fn from(link: ChatTopicLink) -> Self {
        Self {
            key: link.key,
            link: link.link.into(),
            title: link.title,
        }
    }
}

impl From<ChatState> for ChatStateV2 {
    fn from(state: ChatState) -> Self {
        Self {
            all_activity: state.all_activity,
            blocks: state.blocks,
            topic_links: state.topic_links.into_iter().map(Into::into).collect(),
            lead: state.lead,
        }
    }
}

/// State of one exact requested block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatBlockState {
    pub key: ChatBlockKey,
    /// None means no explicit fold choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seen: Option<bool>,
    /// None means this key has no current lead receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<ChatLeadLink>,
}

/// Current lead lane with a bounded recent display fallback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatLeadState {
    pub root_id: AgentId,
    /// Latest settled turn, including failed turns and those outside this lane.
    /// Zero means this agent has never settled a turn.
    pub through_turn: u32,
    /// Newest-first display fallback; never proof of a source or receipt.
    pub recent: Vec<LeadReplyHistoryItem>,
}

/// A current-lane receipt bound to the exact requested settlement or its
/// unique assistant source. Both keys can independently link the same receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatLeadLink {
    pub id: DeliveryId,
    pub turn: u32,
    /// Display hint for this exact receipt. Never infer it from transcript text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_outcome: Option<crate::agent::ReportOutcome>,
    /// Full text for validating a passive read against the painted assistant
    /// block. Omitted for settlement keys or any ineligible assistant receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passive_text: Option<String>,
}

impl ChatBlockKey {
    /// A normalized source identity, not a synthetic ID from an incomplete
    /// journal or one that is unsafe to use in transcript chrome.
    pub fn from_transcript(kind: ChatBlockKind, id: String) -> Option<Self> {
        let key = Self { kind, id };
        Self::valid_transcript_id(&key.id).then_some(key)
    }

    pub fn valid_transcript_id(id: &str) -> bool {
        !id.trim().is_empty()
            && id.len() <= MAX_CHAT_KEY_ID_BYTES
            && !id.starts_with("gap:")
            && !id.chars().any(char::is_control)
    }

    /// Check protocol limits before the key is used in SQL or persisted.
    pub fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            return Err("chat block ID must not be blank".into());
        }
        if self.id.len() > MAX_CHAT_KEY_ID_BYTES {
            return Err(format!(
                "chat block ID exceeds {MAX_CHAT_KEY_ID_BYTES} UTF-8 bytes"
            ));
        }
        Ok(())
    }
}
