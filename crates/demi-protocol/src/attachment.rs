//! Owner terminal imports. References are daemon-local capabilities, not paths.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{authority::AuthorityFence, ids::AgentId};

/// Begin and Send both require an explicit conversation generation. A mixed
/// pair of clients and daemons must not arm transfers they cannot complete.
pub const CAPABILITY: &str = "attachments.v2";
/// Requires both the base transfer capability and a current cache generation.
pub const PROJECT_CAPABILITY: &str = "attachments.project.v1";
pub const GENERATION_PREFIX: &str = "attachments.generation.";
pub const MAX_FILES: usize = 8;
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_BATCH_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_CHUNK_BYTES: usize = 48 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentDraft {
    pub id: AgentId,
    pub draft_id: String,
    pub cache_generation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<AuthorityFence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentFile {
    /// A display label only. It is never a source or destination path.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentBeginParams {
    pub draft: AttachmentDraft,
    /// Live headless launch and conversation observed at the start of the copy.
    pub writer_launch: u32,
    pub conversation_generation: u32,
    pub files: Vec<AttachmentFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectAttachmentBeginParams {
    /// The ID scopes the draft to a root director, not an existing recipient.
    /// There is no writer or project authority before Start.
    pub draft: AttachmentDraft,
    pub files: Vec<AttachmentFile>,
}

/// Ordered opaque references used only for the named New project draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectAttachments {
    pub draft: AttachmentDraft,
    pub attachments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentBatch {
    pub import_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentWriteParams {
    pub import_id: String,
    /// Zero-based index into the immutable batch file list.
    pub file: u8,
    /// Standard padded base64, at most MAX_CHUNK_BYTES after decoding.
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentRef {
    pub id: String,
    pub name: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentSendParams {
    pub draft: AttachmentDraft,
    /// This explicit Send targets one writer and conversation. Neither is
    /// part of the stable, unsent draft's cached file identity.
    pub writer_launch: u32,
    pub conversation_generation: u32,
    pub text: String,
    pub attachments: Vec<String>,
}
