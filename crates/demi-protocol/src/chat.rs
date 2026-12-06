//! Owner-only Quiet Chat presentation and read state.
//!
//! These receipts are independent of the delivery/claim pipeline. `read` and
//! `unread` distinguish an explicit choice from a block that has never been
//! touched; missing keys in both lists have no persisted presentation choice.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::{AgentId, DeliveryId};
use crate::project::LeadReplyHistoryItem;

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

/// Exact desired block state and, when uniquely linked, the lead receipt to
/// update in the same transaction. A missing receipt is inferred only when an
/// Assistant key maps to exactly one current lead settlement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetChatBlockSeenParams {
    pub id: AgentId,
    pub key: ChatBlockKey,
    pub seen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_receipt: Option<DeliveryId>,
}

/// Durable owner-only Quiet Chat state. A key in neither `read` nor `unread`
/// has never been explicitly touched by this API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatState {
    pub all_activity: bool,
    pub read: Vec<ChatBlockKey>,
    pub unread: Vec<ChatBlockKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<ChatLeadState>,
}

/// Exact lead settlement matches for requested Assistant/Settlement keys, plus
/// a bounded newest-first fallback page. The two lists may overlap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ChatLeadState {
    pub root_id: AgentId,
    pub replies: Vec<LeadReplyHistoryItem>,
    pub recent: Vec<LeadReplyHistoryItem>,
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
