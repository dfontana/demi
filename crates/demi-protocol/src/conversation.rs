//! Explicit conversation boundaries within one director identity.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::AgentId;

pub const FRESH_CAPABILITY: &str = "director.fresh.v1";

/// No agent or path parameter: the director is the bridge caller
/// in Demi's local coordination protocol, not a model-selected target.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PriorSessionsParams {
    /// Exclusive boundary from the previous page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PriorSessions {
    /// Newest first. The daemon never reads the files to answer this request.
    pub paths: Vec<std::path::PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<u32>,
}

/// An owner confirmation binds to the current conversation, writer and
/// settled turn. The generation changes only on a committed rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub generation: u32,
    pub first_launch: u32,
    pub launch: u32,
    pub turn: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FreshParams {
    pub id: AgentId,
    pub name: String,
    pub expected: Conversation,
    pub operation_id: String,
}

/// The boundary has committed. A startup problem after that point cannot
/// restore the previous session; it is reported separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FreshResult {
    pub generation: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_notice: Option<String>,
}
